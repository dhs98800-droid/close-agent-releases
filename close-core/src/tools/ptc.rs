//! run_code — programmatic tool calling (PTC), the Close counterpart of
//! reference packages/core/tool-registry-ptc.
//!
//! A program is JavaScript (TypeScript type annotations are stripped) executed
//! in an isolated boa_engine context: it has no filesystem, network, process,
//! eval or Function access. The ONLY way it touches the machine is through the
//! tools object, whose calls are bridged back through the same guarded tool
//! pipeline a model-direct call uses (Plan mode, Close-data block, guard rules,
//! intercept/approval, registry execution contract).
//!
//! Supported program surface:
//!   * await tools.<name>(args)   — synchronous native bridge returning the
//!     tool output string (await on a plain value resolves immediately);
//!   * tools.parallel([[name,args], ...]) — runs concurrency-safe tools in
//!     parallel (up to maxParallelSubCalls) and exclusive tools in order;
//!   * inspect(...values) / console.log(...) — display lines in the result.
//!
//! Limits mirror reference Config: maxSubCallsPerMinute (default 1024) derives the
//! total call allowance from the resolved timeout (default 120s, capped 600s);
//! maxParallelSubCalls defaults to 10. A program that exceeds its allowance is
//! terminated before the excess tool call is dispatched.

use boa_engine::builtins::promise::PromiseState;
use boa_engine::js_string;
use boa_engine::{Context, JsNativeError, JsResult, JsValue, NativeFunction, Source};
use parking_lot::RwLock;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const DEFAULT_CALLS_PER_MINUTE: usize = 1024;
const DEFAULT_MAX_PARALLEL: usize = 10;

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

struct PtcState {
    bridge: crate::tool_ctx::NestedToolCaller,
    registry: Option<Arc<RwLock<crate::tool::ToolRegistry>>>,
    deadline: Instant,
    timeout_ms: u64,
    limit: usize,
    calls_per_minute: usize,
    max_parallel: usize,
    calls: Mutex<usize>,
    outer_call_id: String,
}

struct Active {
    state: Arc<PtcState>,
    inspected: Arc<Mutex<Vec<String>>>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

static SUB_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

fn with_active() -> Option<(Arc<PtcState>, Arc<Mutex<Vec<String>>>)> {
    ACTIVE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|a| (a.state.clone(), a.inspected.clone()))
    })
}

fn js_err(message: impl Into<String>) -> boa_engine::JsError {
    JsNativeError::typ().with_message(message.into()).into()
}

fn js_value_to_json(value: &JsValue, ctx: &mut Context) -> Value {
    match value.to_json(ctx) {
        Ok(Some(v)) => v,
        _ => Value::Null,
    }
}

fn call_name_and_args(args: &[JsValue], ctx: &mut Context, native: &str) -> Result<(String, Value), String> {
    let Some(first) = args.first() else {
        return Err(format!("{native}: missing tool name"));
    };
    let Some(name) = first.as_string() else {
        return Err(format!("{native}: tool name must be a string"));
    };
    let name = name
        .to_std_string()
        .map_err(|e| format!("{native}: invalid tool name: {e}"))?;
    if name.trim().is_empty() {
        return Err(format!("{native}: tool name must be non-empty"));
    }
    let raw = match args.get(1) {
        Some(v) if !v.is_undefined() && !v.is_null() => js_value_to_json(v, ctx),
        _ => json!({}),
    };
    Ok((name, raw))
}

/// Call one bridged tool through the nested guarded pipeline with budget
/// accounting. Returns the output string on success or an error message.
fn invoke_bridge(state: &PtcState, name: &str, args: Value) -> Result<String, String> {
    if Instant::now() > state.deadline {
        return Err(format!(
            "run_code timed out after {} ms before calling {name}",
            state.timeout_ms
        ));
    }
    let n = {
        let mut calls = state.calls.lock().unwrap_or_else(|e| e.into_inner());
        *calls += 1;
        *calls
    };
    if n > state.limit {
        return Err(format!(
            "tools.{name} exceeded its limit of {} tool calls ({} per minute of its timeout); call {} was not dispatched. The run_code program may contain an infinite loop; check loop termination or split the work into smaller run_code calls.",
            state.limit, state.calls_per_minute, n
        ));
    }
    if name == "run_code" {
        return Err("run_code cannot be called from inside a run_code program".to_string());
    }
    let call_id = format!(
        "{}:sub:{}",
        state.outer_call_id,
        SUB_CALL_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    // Contract validation against the registered schema (the nested pipeline
    // performs the same check; doing it here names the offending path early).
    if let Some(reg) = &state.registry {
        let violations = reg.read().validate_call(name, &args);
        if !violations.is_empty() {
            return Err(format!("invalid arguments for {name}: {}", violations.join("; ")));
        }
    }
    match (state.bridge)(name, args, &call_id) {
        Ok((true, output)) => Ok(output),
        Ok((false, output)) => Err(output),
        Err(e) => Err(format!("Error: {e}")),
    }
}

fn exec_mode(state: &PtcState, name: &str, args: &Value) -> crate::tool_pipeline::ExecutionMode {
    match &state.registry {
        Some(reg) => reg.read().execution_mode(name, args),
        None => crate::tool_pipeline::ExecutionMode::Exclusive,
    }
}

fn native_tool_call(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some((state, _inspected)) = with_active() else {
        return Err(js_err("run_code bridge is not active"));
    };
    let (name, raw) = call_name_and_args(args, ctx, "tool").map_err(js_err)?;
    let args_value = if raw.is_object() { raw } else { json!({}) };
    match invoke_bridge(&state, &name, args_value) {
        Ok(output) => Ok(JsValue::from(js_string!(output.as_str()))),
        Err(message) => Err(js_err(message)),
    }
}

fn native_inspect(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some((_state, inspected)) = with_active() else {
        return Ok(JsValue::undefined());
    };
    let mut lines = inspected.lock().unwrap_or_else(|e| e.into_inner());
    for arg in args {
        let rendered = if let Some(s) = arg.as_string() {
            s.to_std_string_escaped()
        } else {
            match arg.to_json(ctx) {
                Ok(Some(v)) => serde_json::to_string(&v).unwrap_or_else(|_| v.to_string()),
                _ => arg.display().to_string(),
            }
        };
        lines.push(rendered);
    }
    Ok(JsValue::undefined())
}

fn parse_parallel_entries(value: &Value, native: &str) -> Result<Vec<(String, Value)>, String> {
    let Some(arr) = value.as_array() else {
        return Err(format!("{native}: expected an array of [name, args] pairs"));
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, entry) in arr.iter().enumerate() {
        if let Some(pair) = entry.as_array() {
            let Some(name) = pair.first().and_then(|v| v.as_str()) else {
                return Err(format!("{native}: entry {idx} must start with a tool name string"));
            };
            let args = pair.get(1).cloned().unwrap_or_else(|| json!({}));
            out.push((name.to_string(), if args.is_object() { args } else { json!({}) }));
        } else if let Some(obj) = entry.as_object() {
            let Some(name) = obj.get("name").and_then(|v| v.as_str()) else {
                return Err(format!("{native}: entry {idx} is missing its name"));
            };
            let args = obj.get("args").cloned().unwrap_or_else(|| json!({}));
            out.push((name.to_string(), if args.is_object() { args } else { json!({}) }));
        } else {
            return Err(format!("{native}: entry {idx} must be [name, args] or {{name, args}}"));
        }
    }
    Ok(out)
}

fn native_parallel(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some((state, _inspected)) = with_active() else {
        return Err(js_err("run_code bridge is not active"));
    };
    let raw = args
        .first()
        .map(|v| js_value_to_json(v, ctx))
        .unwrap_or(Value::Null);
    let entries = parse_parallel_entries(&raw, "tools.parallel").map_err(js_err)?;
    if entries.is_empty() {
        return Ok(JsValue::from(boa_engine::object::builtins::JsArray::new(ctx)));
    }
    let modes: Vec<_> = entries
        .iter()
        .map(|(name, args)| exec_mode(&state, name, args))
        .collect();
    let n = entries.len();
    let slots: Mutex<Vec<Option<Result<String, String>>>> =
        Mutex::new((0..n).map(|_| None).collect());
    let max_parallel = state.max_parallel.max(1);
    let mut i = 0;
    while i < n {
        if modes[i] == crate::tool_pipeline::ExecutionMode::Parallel {
            let mut j = i;
            while j < n
                && modes[j] == crate::tool_pipeline::ExecutionMode::Parallel
                && j - i < max_parallel
            {
                j += 1;
            }
            std::thread::scope(|scope| {
                for k in i..j {
                    let state = state.clone();
                    let slots = &slots;
                    let entries = &entries;
                    scope.spawn(move || {
                        let (name, args) = &entries[k];
                        let r = invoke_bridge(&state, name, args.clone());
                        slots.lock().unwrap_or_else(|e| e.into_inner())[k] = Some(r);
                    });
                }
            });
            i = j;
        } else {
            let (name, args) = &entries[i];
            let r = invoke_bridge(&state, name, args.clone());
            slots.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
            i += 1;
        }
    }
    let results = slots.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut outputs: Vec<JsValue> = Vec::with_capacity(n);
    let mut failures: Vec<String> = Vec::new();
    for (idx, r) in results.into_iter().enumerate() {
        match r {
            Some(Ok(out)) => outputs.push(JsValue::from(js_string!(out.as_str()))),
            Some(Err(msg)) => {
                failures.push(format!("[{}] {}", entries[idx].0, msg));
                outputs.push(JsValue::from(js_string!("")));
            }
            None => outputs.push(JsValue::from(js_string!(""))),
        }
    }
    if !failures.is_empty() {
        return Err(js_err(format!(
            "tools.parallel failed: {}",
            failures.join("; ")
        )));
    }
    let array = boa_engine::object::builtins::JsArray::from_iter(outputs, ctx);
    Ok(array.into())
}

/// Strip the erasable TypeScript syntax reference accepts (interface and type
/// declarations, variable/parameter annotations, as-casts). The transform is
/// conservative: it never rewrites object literals or strings.
pub fn strip_typescript(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    // 1. Remove interface blocks and type aliases at line starts.
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut at_line_start = true;
    while i < chars.len() {
        if at_line_start {
            // Skip indentation
            let mut j = i;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            let rest: String = chars[j..chars.len().min(j + 24)].iter().collect();
            if rest.starts_with("interface ") || rest.starts_with("export interface ") {
                // Skip to matching closing brace (top-level).
                let mut depth = 0i32;
                let mut seen = false;
                while j < chars.len() {
                    if chars[j] == '{' {
                        depth += 1;
                        seen = true;
                    } else if chars[j] == '}' {
                        depth -= 1;
                        if seen && depth <= 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
            if rest.starts_with("type ") && rest.contains('=') {
                while j < chars.len() && chars[j] != ';' {
                    if chars[j] == '\n' {
                        break;
                    }
                    j += 1;
                }
                if j < chars.len() && chars[j] == ';' {
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        let c = chars[i];
        out.push(c);
        at_line_start = c == '\n';
        i += 1;
    }
    // 2. Remove "as Type" casts (identifier, optional [] or generic args).
    let mut cleaned = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(pos) = rest.find(" as ") {
        cleaned.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        let ident_len = after
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
            .map(|c| c.len_utf8())
            .sum::<usize>();
        if ident_len > 0
            && after[..ident_len]
                .chars()
                .next()
                .map(|c| c.is_alphabetic() || c == '_' || c == '$')
                .unwrap_or(false)
        {
            let mut skip = ident_len;
            let tail = &after[skip..];
            if tail.starts_with("[]") {
                skip += 2;
            }
            rest = &after[skip..];
        } else {
            cleaned.push_str(" as ");
            rest = after;
        }
    }
    cleaned.push_str(rest);
    // 3. Strip ": Type" in let/const/var declarations (safe subset).
    let mut final_src = String::with_capacity(cleaned.len());
    for line in cleaned.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_decl = trimmed.starts_with("let ")
            || trimmed.starts_with("const ")
            || trimmed.starts_with("var ");
        if is_decl {
            if let Some(eq) = line.find('=') {
                let head = &line[..eq];
                if let Some(colon) = head.find(':') {
                    let before = &head[..colon];
                    if !before.trim_end().ends_with('{') && !before.contains('"') && !before.contains('\'') {
                        final_src.push_str(before);
                        final_src.push(' ');
                        final_src.push_str(&line[eq..]);
                        continue;
                    }
                }
            }
        }
        final_src.push_str(line);
    }
    final_src
}

const JS_BOOTSTRAP: &str = r#"
globalThis.eval = function () { throw new Error("eval is unavailable in run_code"); };
globalThis.Function = function () { throw new Error("Function constructor is unavailable in run_code"); };
globalThis.inspect = function () {
  __closeInspect.apply(null, Array.prototype.slice.call(arguments));
};
globalThis.console = {
  log: function () { __closeInspect.apply(null, Array.prototype.slice.call(arguments)); },
  error: function () { __closeInspect.apply(null, Array.prototype.slice.call(arguments)); },
  warn: function () { __closeInspect.apply(null, Array.prototype.slice.call(arguments)); }
};
globalThis.tools = new Proxy({ parallel: function (list) { return __closeParallel(list); } }, {
  get: function (target, prop) {
    if (prop === "parallel") return target.parallel;
    if (typeof prop !== "string") return undefined;
    if (prop === "then" || prop === "inspect" || prop === "toJSON" || prop === "constructor") return undefined;
    return function (args) { return __closeToolCall(prop, args === undefined ? {} : args); };
  }
});
"#;

/// The run_code tool.
pub struct RunCodeTool;

impl Tool for RunCodeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_code".into(),
            description: "Execute tools from a sandboxed JavaScript program. Call await tools.<name>(args), inspect(...values) to show output, tools.parallel([[name,args],...]) for concurrent safe calls. TypeScript annotations are accepted; only tools reach the machine (no fs/net/eval). Returns displayed output and the program result.".into(),
            parameters: object_schema(
                vec!["code", "description"],
                serde_json::json!({
                    "code": str_param("The JavaScript/TypeScript program to execute. Top-level await is supported; call tools as await tools.name(args)."),
                    "description": str_param("Clear, concise description of what this program does in active voice, 5-10 words (shown in the UI)."),
                    "timeoutMs": { "type": "number", "description": "Positive elapsed-time budget in milliseconds, default 120000; capped at 600000." }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let code = args
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("run_code: missing required parameter 'code'"))?;
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("run_code: missing required parameter 'description'"))?;
        let _ = description.trim();
        let ctx = crate::tool_ctx::current_or_default();
        let Some(bridge) = ctx.nested.clone() else {
            anyhow::bail!(
                "run_code requires an agent tool bridge: call it from an Agent turn (direct registry execution has no guarded pipeline to bridge into)"
            );
        };
        let timeout_ms = args
            .get("timeoutMs")
            .and_then(|v| v.as_f64())
            .filter(|v| *v > 0.0)
            .map(|v| (v as u64).min(MAX_TIMEOUT_MS))
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        let calls_per_minute = env_usize("CLOSE_PTC_SUBCALLS_PER_MINUTE", DEFAULT_CALLS_PER_MINUTE);
        let max_parallel = env_usize("CLOSE_PTC_MAX_PARALLEL", DEFAULT_MAX_PARALLEL);
        let minutes = (timeout_ms as f64) / 60_000.0;
        let limit = if minutes <= 1.0 {
            calls_per_minute
        } else {
            (minutes * calls_per_minute as f64).ceil() as usize
        }
        .max(1);
        let state = Arc::new(PtcState {
            bridge,
            registry: ctx.registry.clone(),
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
            timeout_ms,
            limit,
            calls_per_minute,
            max_parallel,
            calls: Mutex::new(0),
            outer_call_id: if ctx.call_id.is_empty() {
                format!("rc-{}", SUB_CALL_SEQ.fetch_add(1, Ordering::Relaxed))
            } else {
                ctx.call_id.clone()
            },
        });
        let inspected = Arc::new(Mutex::new(Vec::new()));
        ACTIVE.with(|slot| {
            *slot.borrow_mut() = Some(Active {
                state: Arc::clone(&state),
                inspected: Arc::clone(&inspected),
            });
        });
        let _guard = ActiveGuard;
        let stripped = strip_typescript(code);
        let program = format!("(async () => {{\n{stripped}\n}})()");
        let mut context = Context::default();
        {
            let limits = context.runtime_limits_mut();
            limits.set_loop_iteration_limit(20_000_000);
            limits.set_recursion_limit(256);
            limits.set_stack_size_limit(4 * 1024);
        }
        let call_fn = NativeFunction::from_copy_closure(native_tool_call);
        let inspect_fn = NativeFunction::from_copy_closure(native_inspect);
        let parallel_fn = NativeFunction::from_copy_closure(native_parallel);
        context
            .register_global_callable(js_string!("__closeToolCall"), 2, call_fn)
            .map_err(|e| anyhow::anyhow!("run_code bootstrap failed: {e}"))?;
        context
            .register_global_callable(js_string!("__closeInspect"), 1, inspect_fn)
            .map_err(|e| anyhow::anyhow!("run_code bootstrap failed: {e}"))?;
        context
            .register_global_callable(js_string!("__closeParallel"), 1, parallel_fn)
            .map_err(|e| anyhow::anyhow!("run_code bootstrap failed: {e}"))?;
        context
            .eval(Source::from_bytes(JS_BOOTSTRAP))
            .map_err(|e| anyhow::anyhow!("run_code bootstrap failed: {e}"))?;
        let value = context
            .eval(Source::from_bytes(&program))
            .map_err(|e| anyhow::anyhow!("run_code program failed: {e}"))?;
        let Some(promise) = value.as_promise() else {
            let mut lines = inspected.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let rendered = render_final_value(&value, &mut context);
            if !rendered.is_empty() {
                lines.push(rendered);
            }
            return Ok(if lines.is_empty() {
                "(program completed with no output)".to_string()
            } else {
                lines.join("\n")
            });
        };
        let started = Instant::now();
        let mut iterations = 0usize;
        let final_state = loop {
            let state = promise.state();
            if !matches!(state, PromiseState::Pending) {
                break state;
            }
            if started.elapsed() > Duration::from_millis(timeout_ms) {
                anyhow::bail!(
                    "run_code timed out after {} ms. The program was stopped; call-side effects already completed are not rolled back.",
                    timeout_ms
                );
            }
            context
                .run_jobs()
                .map_err(|e| anyhow::anyhow!("run_code job error: {e}"))?;
            let state = promise.state();
            if !matches!(state, PromiseState::Pending) {
                break state;
            }
            iterations += 1;
            if iterations > 10_000 {
                anyhow::bail!("run_code program did not settle: pending promise with no progress");
            }
        };
        let mut lines = inspected.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match final_state {
            PromiseState::Fulfilled(v) => {
                if !v.is_undefined() && !v.is_null() {
                    let rendered = render_final_value(&v, &mut context);
                    if !rendered.is_empty() {
                        lines.push(rendered);
                    }
                }
                Ok(if lines.is_empty() {
                    "(program completed with no output)".to_string()
                } else {
                    lines.join("\n")
                })
            }
            PromiseState::Rejected(reason) => {
                let rendered = render_final_value(&reason, &mut context);
                let detail = if lines.is_empty() {
                    String::new()
                } else {
                    format!("\n{}", lines.join("\n"))
                };
                Err(anyhow::anyhow!("run_code failed: {rendered}{detail}"))
            }
            PromiseState::Pending => anyhow::bail!("run_code program remained pending"),
        }
    }
}

fn render_final_value(value: &JsValue, context: &mut Context) -> String {
    if value.is_undefined() {
        return String::new();
    }
    if let Some(s) = value.as_string() {
        return s.to_std_string_escaped();
    }
    match value.to_json(context) {
        Ok(Some(serde_json::Value::String(s))) => s,
        Ok(Some(v)) => serde_json::to_string(&v).unwrap_or_else(|_| v.to_string()),
        _ => value.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{FnTool, ToolRegistry};
    use std::sync::Arc;

    struct FastTool {
        delay: Duration,
    }
    impl Tool for FastTool {
        fn read_only(&self) -> bool {
            true
        }
        fn concurrency_safe(&self, _args: &Value) -> bool {
            true
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "fast_tool".into(),
                description: "Fast concurrency-safe test tool.".into(),
                parameters: object_schema(vec![], json!({"type": "string", "description": "unused"})),
            }
        }
        fn run(&self, _args: ToolArgs) -> anyhow::Result<String> {
            std::thread::sleep(self.delay);
            Ok("ok".to_string())
        }
    }

    fn registry() -> Arc<RwLock<ToolRegistry>> {
        let reg = ToolRegistry::new();
        reg.register(FnTool::new(
            ToolSpec {
                name: "echo".into(),
                description: "Echo text.".into(),
                parameters: object_schema(
                    vec!["text"],
                    json!({ "text": str_param("text to echo") }),
                ),
            },
            |args: ToolArgs| {
                let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if text == "fail" {
                    anyhow::bail!("echo failed on purpose");
                }
                Ok(format!("echo:{text}"))
            },
        ));
        reg.register(FastTool { delay: Duration::from_millis(120) });
        Arc::new(RwLock::new(reg))
    }

    fn run_program(code: &str, timeout_ms: Option<u64>) -> anyhow::Result<String> {
        let reg = registry();
        let reg_bridge = reg.clone();
        let bridge: crate::tool_ctx::NestedToolCaller = Arc::new(
            move |name: &str, args: Value, call_id: &str| {
                let noop: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
                let res = crate::tool::execute_via_arc(&reg_bridge, name, args, call_id, &noop)?;
                Ok((res.success, res.output))
            },
        );
        let ctx = crate::tool_ctx::ToolExecCtx {
            owner_id: "ptc-test".into(),
            session_id: "ptc-session".into(),
            call_id: "outer-1".into(),
            nested: Some(bridge),
            registry: Some(reg),
            ..Default::default()
        };
        let mut args = json!({ "code": code, "description": "test program" });
        if let Some(t) = timeout_ms {
            args["timeoutMs"] = json!(t);
        }
        crate::tool_ctx::with_ctx(ctx, || RunCodeTool.run(args))
    }

    #[test]
    fn a_program_awaits_tools_and_inspects_output() {
        let out = run_program(
            "const a = await tools.echo({ text: 'hi' });\nconst b = await tools.echo({ text: a + '!' });\ninspect(b);",
            None,
        )
        .expect("program runs");
        assert!(out.contains("echo:echo:hi!"), "got: {out}");
    }

    #[test]
    fn a_returned_value_is_rendered_and_typescript_is_stripped() {
        let out = run_program(
            "interface Row { a: number }\nconst x: number = 2;\nconst y = x as number;\ninspect(y + 1);",
            None,
        )
        .expect("program runs");
        assert!(out.trim() == "3", "got: {out}");
    }

    #[test]
    fn a_tool_error_can_be_caught_and_is_reported_when_uncaught() {
        let caught = run_program(
            "try { await tools.echo({ text: 'fail' }); } catch (e) { inspect('caught'); }",
            None,
        )
        .expect("caught program succeeds");
        assert!(caught.contains("caught"), "{caught}");
        let err = run_program("await tools.echo({ text: 'fail' });", None).expect_err("must fail");
        assert!(format!("{err}").contains("echo failed on purpose"), "{err}");
    }

    #[test]
    fn schema_validation_rejects_missing_arguments_before_dispatch() {
        let err = run_program("await tools.echo({});", None).expect_err("must fail");
        let msg = format!("{err}");
        assert!(msg.contains("missing required parameter") && msg.contains("text"), "{msg}");
    }

    #[test]
    fn eval_and_function_are_unavailable() {
        let out = run_program(
            "let blocked = 0; try { eval('1+1'); } catch (e) { blocked++; } try { new Function('return 1')(); } catch (e) { blocked++; } inspect(blocked);",
            None,
        )
        .expect("program runs");
        assert!(out.trim() == "2", "got: {out}");
    }

    #[test]
    fn concurrency_safe_calls_overlap_in_parallel() {
        let started = Instant::now();
        let out = run_program(
            "const r = await tools.parallel([['fast_tool', {}], ['fast_tool', {}], ['fast_tool', {}]]);\ninspect(r.join(','));",
            None,
        )
        .expect("parallel program runs");
        let elapsed = started.elapsed();
        assert!(out.contains("ok,ok,ok"), "{out}");
        assert!(
            elapsed < Duration::from_millis(320),
            "three 120ms safe calls must overlap (elapsed {elapsed:?})"
        );
    }

    #[test]
    fn call_allowance_terminates_a_runaway_program() {
        let err = run_program(
            "for (let i = 0; i < 1100; i++) { await tools.echo({ text: 'x' }); }",
            Some(60_000),
        )
        .expect_err("runaway program must fail");
        let msg = format!("{err}");
        assert!(msg.contains("exceeded its limit"), "{msg}");
    }

    #[test]
    fn an_infinite_loop_is_stopped_by_runtime_limits() {
        let err = run_program("while (true) {}", Some(2000)).expect_err("must fail");
        let msg = format!("{err}");
        assert!(
            msg.contains("loop") || msg.contains("iteration") || msg.contains("run_code failed"),
            "{msg}"
        );
    }

    #[test]
    fn strip_typescript_removes_annotations_without_touching_objects() {
        let stripped = strip_typescript(
            "interface X { a: number }\nconst a: number = 1;\nconst o = { a: 2 };\nconst b = a as number;",
        );
        assert!(!stripped.contains("interface"), "{stripped}");
        assert!(stripped.contains("const a = 1") || stripped.contains("const a  = 1"), "{stripped}");
        assert!(stripped.contains("{ a: 2 }"), "object literal must stay: {stripped}");
        assert!(!stripped.contains(" as number"), "{stripped}");
    }
}
