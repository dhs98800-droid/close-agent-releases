//! Tool registry - the smallest set of tools, extensible at runtime

use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use parking_lot::RwLock;

/// Tool identifier
pub type ToolId = String;

/// Arguments passed to a tool (JSON object)
pub type ToolArgs = Value;

/// Tool result payload
pub type ToolOutput = String;

/// A tool call request
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: ToolArgs,
}

/// Result of a tool execution
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub success: bool,
    pub output: ToolOutput,
    pub duration_ms: u64,
}

/// Tool definition
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: ToolId,
    pub description: String,
    pub parameters: Value, // JSON Schema
}

/// A tool implementation (sync, run inside spawn_blocking)
pub trait Tool: Send + Sync + 'static {
    fn spec(&self) -> ToolSpec;
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput>;
    /// Run with incremental output. Tools that stream (commands, builds) may
    /// call `on_progress` line-by-line so the UI can show live progress; the
    /// default just runs once and ignores the callback.
    fn run_with_progress(
        &self,
        args: ToolArgs,
        _on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) -> anyhow::Result<ToolOutput> {
        self.run(args)
    }
    /// True when this tool's own successful output is a JSON STATUS envelope
    /// authored by Close (`{"ok": false, "error": ...}`), so a top-level
    /// `ok:false` / `error` genuinely means the call FAILED.
    ///
    /// Tools that return DATA — query results, command stdout, fetched bodies,
    /// MCP/dynamic payloads — must leave this false: legitimate JSON data can
    /// contain `"ok": false` or `"error"` and is not a tool failure.
    fn reports_status_json(&self) -> bool {
        false
    }
    /// Whether this tool changes nothing in the workspace or outside world.
    /// The default consults the registry's historical read-only table; new
    /// tools override this explicitly.
    fn read_only(&self) -> bool {
        crate::tool_pipeline::default_read_only(&self.spec().name)
    }
    /// Whether a call with THESE arguments is safe to overlap with sibling
    /// calls (reference ToolDefinition.isConcurrencySafe). Fail-closed: the default
    /// is true only for the registry's known read-only tools (browser is
    /// argument-sensitive).
    fn concurrency_safe(&self, args: &Value) -> bool {
        crate::tool_pipeline::default_concurrency_safe(&self.spec().name, args)
    }
    /// Whether a call mutates state and therefore needs a journal snapshot.
    fn side_effecting(&self) -> bool {
        crate::tool_pipeline::default_side_effecting(&self.spec().name)
    }

    /// v3.2 (agent loop parity): pipeline concurrency-safety declaration.
    ///
    /// Only an exact [`ConcurrencyClass::Parallel`] lets a call enter the
    /// rolling parallel pool; everything else is exclusive (fail-closed) and
    /// forms a barrier. The default delegates to `concurrency_safe` (the
    /// single pipeline contract), so every built-in keeps its behavior and a
    /// tool can override the declaration per call (argument-dependent tools).
    /// A tool whose declaration is unknown/undeclared is exclusive.
    fn concurrency_class(&self, args: &ToolArgs) -> crate::tool_scheduler::ConcurrencyClass {
        if self.concurrency_safe(args) {
            crate::tool_scheduler::ConcurrencyClass::Parallel
        } else {
            crate::tool_scheduler::ConcurrencyClass::Exclusive
        }
    }
}

/// Default concurrency declaration for a tool name: the historical read-only
/// table, except argument-dependent `browser` (only read actions are safe).
/// Delegates to the pipeline's `default_concurrency_safe` so the legacy
/// name-only table and the guard pipeline give one answer.
pub fn default_concurrency_class(name: &str, args: &ToolArgs) -> crate::tool_scheduler::ConcurrencyClass {
    use crate::tool_scheduler::ConcurrencyClass;
    if crate::tool_pipeline::default_concurrency_safe(name, args) {
        ConcurrencyClass::Parallel
    } else {
        ConcurrencyClass::Exclusive
    }
}

/// Registry of available tools
///
/// Two views of the same registry:
/// * [`specs`](Self::specs) — the surface the MODEL is shown (one entry point
///   per capability, see [`crate::tools::MODEL_EXPOSED_TOOLS`]);
/// * [`specs_all`](Self::specs_all) — every registered tool, hidden ones
///   included (audits, docs, self-evolve bookkeeping).
///
/// Hiding is name-scoped to the built-ins registered by
/// [`crate::tools::register_builtins`], so a plugin / MCP tool that happens to
/// reuse an old built-in name keeps its own place on the surface.
#[derive(Default)]
pub struct ToolRegistry {
    tools: RwLock<HashMap<ToolId, Arc<dyn Tool>>>,
    /// Names registered by `register_builtins` — the only names the exposure
    /// list is allowed to hide.
    builtins: RwLock<std::collections::HashSet<ToolId>>,
    /// v3.2 guarded execution pipeline: allow / deny / ask rules evaluated in
    /// the registry so every scheduler (Agent batch, PTC programs) shares one
    /// answer.
    guards: RwLock<crate::tool_pipeline::ToolGuards>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool
    pub fn register(&self, tool: impl Tool) {
        let spec = tool.spec();
        tracing::debug!(tool = %spec.name, "Tool registered");
        self.tools.write().insert(spec.name.clone(), Arc::new(tool));
    }

    /// Unregister a tool
    pub fn unregister(&self, name: &str) -> bool {
        tracing::debug!(tool = %name, "Tool unregistered");
        self.tools.write().remove(name).is_some()
    }

    /// Look up a tool spec
    pub fn spec(&self, name: &str) -> Option<ToolSpec> {
        self.tools.read().get(name).map(|t| t.spec())
    }

    /// Whether a tool exists
    pub fn has(&self, name: &str) -> bool {
        self.tools.read().contains_key(name)
    }

    /// Clone a handle to a registered tool by name. The registry lock is
    /// released before returning, so the caller can run the tool without
    /// holding the lock (used by self_evolve, which registers new tools into
    /// the same registry while it executes).
    pub fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.read().get(name).cloned()
    }

    /// v3.2 (agent loop parity): scheduling class for one call (fail-closed).
    ///
    /// Derived from the guard-aware [`Self::execution_mode`]: a call enters the
    /// rolling parallel pool only when the pipeline declares it Parallel AND no
    /// guard rule denies or asks it. Everything else is Exclusive.
    pub fn concurrency_class(
        &self,
        name: &str,
        args: &ToolArgs,
    ) -> crate::tool_scheduler::ConcurrencyClass {
        match self.execution_mode(name, args) {
            crate::tool_pipeline::ExecutionMode::Parallel => {
                crate::tool_scheduler::ConcurrencyClass::Parallel
            }
            crate::tool_pipeline::ExecutionMode::Exclusive => {
                crate::tool_scheduler::ConcurrencyClass::Exclusive
            }
        }
    }

    /// Number of registered tools
    pub fn len(&self) -> usize {
        self.tools.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.read().is_empty()
    }

    /// Replace the guard rule table (config / tests).
    pub fn set_guards(&self, guards: crate::tool_pipeline::ToolGuards) {
        *self.guards.write() = guards;
    }

    /// The current guard rule table.
    pub fn guards(&self) -> crate::tool_pipeline::ToolGuards {
        self.guards.read().clone()
    }

    /// Merge config-sourced tool allow/deny/ask lists into the table.
    pub fn merge_guard_config(&self, allow: &[String], deny: &[String], ask: &[String]) {
        let mut g = self.guards.write();
        let mut merged = g.clone();
        merged.merge_config(allow, deny, ask);
        *g = merged;
    }

    /// Scheduling mode for one call (reference executionMode): Parallel only when
    /// the definition declares concurrency safety for these arguments and no
    /// guard asks or denies the call. Everything else is exclusive.
    pub fn execution_mode(&self, name: &str, args: &Value) -> crate::tool_pipeline::ExecutionMode {
        match self.guard_decision(name, args) {
            Some(crate::tool_pipeline::GuardDecision::Deny { .. })
            | Some(crate::tool_pipeline::GuardDecision::Ask { .. }) => {
                return crate::tool_pipeline::ExecutionMode::Exclusive
            }
            _ => {}
        }
        let guard = self.tools.read();
        let Some(tool) = guard.get(name) else {
            return crate::tool_pipeline::ExecutionMode::Exclusive;
        };
        // The per-call declaration (concurrency_class) is the single source:
        // its default consults concurrency_safe, and a tool may override it.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tool.concurrency_class(args)
        })) {
            Ok(crate::tool_scheduler::ConcurrencyClass::Parallel) => {
                crate::tool_pipeline::ExecutionMode::Parallel
            }
            _ => crate::tool_pipeline::ExecutionMode::Exclusive,
        }
    }

    /// Metadata for one registered tool (none when unknown).
    pub fn tool_meta(&self, name: &str) -> Option<crate::tool_pipeline::ToolMeta> {
        let guard = self.tools.read();
        let tool = guard.get(name)?;
        Some(crate::tool_pipeline::ToolMeta {
            read_only: tool.read_only(),
            side_effecting: tool.side_effecting(),
            concurrency_safe: tool.concurrency_safe(&Value::Null),
        })
    }

    /// The guard decision for one call, if any rule matches.
    pub fn guard_decision(
        &self,
        name: &str,
        args: &Value,
    ) -> Option<crate::tool_pipeline::GuardDecision> {
        let effective = if self.is_builtin(name) && !crate::tools::is_model_exposed(name) {
            crate::tools::alias_target(name).unwrap_or(name)
        } else {
            name
        };
        let guards = self.guards.read();
        if guards.is_empty() {
            return None;
        }
        guards
            .decide(name, args)
            .or_else(|| {
                if effective != name {
                    guards.decide(effective, args)
                } else {
                    None
                }
            })
    }

    /// Validate arguments against the registered tool's JSON schema.
    /// Returns violations naming the offending path; empty means valid.
    pub fn validate_call(&self, name: &str, args: &Value) -> Vec<String> {
        let guard = self.tools.read();
        let Some(tool) = guard.get(name) else {
            return vec![format!("unknown tool \"{name}\"")];
        };
        let spec = tool.spec();
        crate::tool_pipeline::validate_args(&spec.parameters, args, "arguments")
    }

    /// Mark `name` as a built-in, i.e. a name the exposure list may hide.
    /// Called once per entry of `BUILTIN_TOOL_NAMES` by `register_builtins`.
    pub fn mark_builtin(&self, name: &str) {
        self.builtins.write().insert(name.to_string());
    }

    /// Whether `name` was registered as a built-in (and may therefore be
    /// withheld from the model's surface).
    pub fn is_builtin(&self, name: &str) -> bool {
        self.builtins.read().contains(name)
    }

    /// The specs the MODEL is shown (for prompt building / the wire).
    ///
    /// A built-in that is not in `MODEL_EXPOSED_TOOLS` is filtered out here and
    /// nowhere else: its implementation stays registered, so `execute` still
    /// runs it when a historic name reaches it through `TOOL_ALIASES`, and
    /// `specs_all` still lists it for audits.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut v = self.specs_all();
        // v5.3.1: the MCP pool is disclosed by BUDGET, not by a fixed rule. A
        // pool that fits the threshold is inlined into the model surface; a
        // pool that does not is withheld and stays reachable through
        // tool_search / mcp_invoke. The plan is recomputed here, so a server
        // that connects or disconnects changes the surface without a restart.
        let mcp_plan = crate::tools::mcp_disclosure::plan_now(&v);
        let builtins = self.builtins.read();
        v.retain(|s| {
            if !builtins.contains(&s.name) {
                return true;
            }
            if crate::tools::mcp_disclosure::is_mcp_name(&s.name) {
                return mcp_plan.is_inline(&s.name);
            }
            crate::tools::is_model_exposed(&s.name) && !crate::tool_surface::hidden_now(&s.name)
        });
        v
    }

    /// Every registered tool spec, hidden built-ins included.
    pub fn specs_all(&self) -> Vec<ToolSpec> {
        // v1.0.97: SORTED by name, not HashMap order.
        //
        // The registry is a `HashMap`, whose iteration order is randomised per
        // process. That order decided the `tools` array on the wire, which is
        // part of the *cached prefix*. Two launches of the same build therefore
        // sent different byte sequences and DeepSeek's prefix cache could never
        // hit — the user paid full price for ~9k tokens on every first turn.
        // Sorting also makes the prompt byte-identical across restarts, so
        // prompt diffs and budget tests are reproducible.
        let mut v: Vec<ToolSpec> = self.tools.read().values().map(|t| t.spec()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// Execute a tool by name (blocking; call via spawn_blocking from async code)
    pub fn execute(&self, name: &str, args: ToolArgs, call_id: &str) -> anyhow::Result<ToolResult> {
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        self.execute_with_progress(name, args, call_id, &noop)
    }

    /// Execute a tool with an incremental-output callback. `on_progress` is
    /// invoked as the tool produces output (e.g. command stdout lines) so the
    /// UI can stream live progress before the tool completes.
    pub fn execute_with_progress(
        &self,
        name: &str,
        args: ToolArgs,
        call_id: &str,
        on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) -> anyhow::Result<ToolResult> {
        let (tool, effective, args) = self.resolve_for_execution(name, args)?;
        // v3.2 guarded pipeline: a registry-level deny refuses the call before
        // the body runs, with the same error-channel prefix every failure uses
        // so the row and the failure evidence classify it correctly.
        if let Some(crate::tool_pipeline::GuardDecision::Deny { reason, code }) =
            self.guard_decision(name, &args)
        {
            return Ok(denied_guard_result(name, call_id, &code, &reason));
        }
        Ok(run_prepared_tool(tool, name, &effective, args, call_id, on_progress))
    }

    /// Resolve alias re-routing and legacy parameter bridging for one call,
    /// returning the tool handle, the effective tool name and the rewritten
    /// arguments. Used by both the borrowing and the Arc-executing paths.
    fn resolve_for_execution(
        &self,
        name: &str,
        args: ToolArgs,
    ) -> anyhow::Result<(std::sync::Arc<dyn Tool>, String, ToolArgs)> {
        // A HIDDEN BUILT-IN called by its historic name is re-routed to the
        // exposed entry point that replaced it (`edit_file` -> `apply_patch`).
        // One warn per call, never an "unknown tool": the capability exists.
        // The result keeps the REQUESTED name so the caller's transcript, UI
        // card and approval record still match the call it made.
        //
        // The re-route is name-scoped to built-ins on purpose: a registry that
        // merely registers a tool UNDER an old name (plugins, MCP servers and
        // the agent's own fixtures do this) keeps its own implementation.
        let effective = if self.is_builtin(name) && !crate::tools::is_model_exposed(name) {
            crate::tools::alias_target(name).unwrap_or(name)
        } else {
            name
        };
        let (tool, effective, args) = {
            let reg = self.tools.read();
            match (reg.get(effective).cloned(), reg.get(name).cloned()) {
                (Some(t), _) => (t, effective, args),
                // The replacement is not registered here (partial registry):
                // the hidden tool's own body is still the right answer.
                (None, Some(t)) => (t, name, args),
                (None, None) => {
                    return Err(anyhow::anyhow!(
                        "Tool not found: {}. Call `tool_help` with no arguments to list the visible tools, or with `query` to search by capability.",
                        name
                    ))
                }
            }
        };

        // v3.0.6: a re-routed NAME also re-routes its PARAMETERS.
        let args = if effective != name {
            let remapped = crate::tools::remap_alias_args(name, effective, args.clone());
            if remapped.get("patch").is_none() {
                if let Some(patch) = crate::tools::legacy_edit_as_patch(&remapped) {
                    let mut map = remapped.as_object().cloned().unwrap_or_default();
                    map.insert("patch".to_string(), serde_json::Value::String(patch));
                    serde_json::Value::Object(map)
                } else {
                    remapped
                }
            } else {
                remapped
            }
        } else {
            args
        };
        Ok((tool, effective.to_string(), args))
    }
}

/// A guard-denied ToolResult with the standard error-channel prefix.
fn denied_guard_result(name: &str, call_id: &str, code: &str, reason: &str) -> ToolResult {
    ToolResult {
        call_id: call_id.to_string(),
        name: name.to_string(),
        success: false,
        output: format!("{TOOL_ERROR_PREFIX}[guard {code}] {reason}"),
        duration_ms: 0,
    }
}

/// Run an already-resolved tool body off any Tokio runtime thread and finalize
/// its output exactly once (see the v1.0.96 / P1-36 notes this function keeps).
fn run_prepared_tool(
    tool: std::sync::Arc<dyn Tool>,
    requested_name: &str,
    effective: &str,
    args: ToolArgs,
    call_id: &str,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> ToolResult {
    let start = std::time::Instant::now();
    // v1.0.96: run the tool body off any Tokio runtime thread.
    // Several tools use `reqwest::blocking`; dropping its private runtime inside
    // an async context panics. One guard here covers GUI, MCP, sub-agents, CLI.
    // v4.5.0: keep a copy of the arguments for wrong-tool guidance after a
    // failed call. Cheap (a small JSON object) and only read on the error path.
    let guidance_args = args.clone();
    let result = crate::util::off_runtime(|| tool.run_with_progress(args, on_progress));
    let duration_ms = start.elapsed().as_millis() as u64;
    let mut output = result.unwrap_or_else(|e| format!("{}{e}", TOOL_ERROR_PREFIX));
    if output.starts_with(TOOL_ERROR_PREFIX) {
        let err_text = output.trim_start_matches(TOOL_ERROR_PREFIX).to_string();
        if let Some(hint) = crate::tool_guidance::guidance_for(effective, &guidance_args, &err_text) {
            if !output.contains("[guidance]") {
                output.push_str("\n[guidance] ");
                output.push_str(&hint);
            }
        }
    }
    let status_json = tool.reports_status_json();
    let success = !tool_output_reports_failure_for(effective, &output, status_json);
    ToolResult {
        call_id: call_id.to_string(),
        name: requested_name.to_string(),
        success,
        output: finalize_tool_output_for(effective, output, status_json),
        duration_ms,
    }
}

/// Execute a tool through the registry while briefly holding the registry
/// lock, so the tool body may re-enter the registry (run_code's PTC bridge)
/// without deadlocking on a recursive read while a writer waits.
pub fn execute_via_arc(
    reg: &std::sync::Arc<parking_lot::RwLock<ToolRegistry>>,
    name: &str,
    args: ToolArgs,
    call_id: &str,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolResult> {
    let (tool, effective, args, denied) = {
        let guard = reg.read();
        let (tool, effective, args) = guard.resolve_for_execution(name, args)?;
        let denied = match guard.guard_decision(name, &args) {
            Some(crate::tool_pipeline::GuardDecision::Deny { reason, code }) => Some((reason, code)),
            _ => None,
        };
        (tool, effective, args, denied)
    };
    if let Some((reason, code)) = denied {
        return Ok(denied_guard_result(name, call_id, &code, &reason));
    }
    Ok(run_prepared_tool(tool, name, &effective, args, call_id, on_progress))
}

/// The prefix `execute_with_progress` stamps on a tool's `Err`.
///
/// `finalize_tool_output` reads it back to decide that a body is a FAILURE, so
/// the two must be defined in one place: if the prefix and the detection drift,
/// a failure silently keeps its tool's ordinary window and can lose the one
/// line that says what went wrong.
pub const TOOL_ERROR_PREFIX: &str = "Error: ";

/// v3.1.1 (P1-36): the ONE failure predicate.
///
/// The registry sets `ToolResult::success = !tool_output_is_error(&output)`
/// and `finalize_tool_output` reads the same predicate back, so the success
/// flag, the truncation channel and the agent's failure evidence share a
/// single definition. Tools report real failures by returning `Err` (which is
/// formatted with the prefix) rather than `Ok("failed...")`.
pub fn tool_output_is_error(text: &str) -> bool {
    text.starts_with(TOOL_ERROR_PREFIX)
}

/// The ONE place a tool's text is prepared for the model.
///
/// `ToolRegistry::execute_with_progress` calls this on every result, so the
/// truncation budget for a tool comes from `output_truncate::for_tool` instead
/// of from a private `truncate_output` in each tool. Two properties are
/// deliberate:
///
/// * a body at or under its budget is returned unchanged, byte for byte — not
///   re-wrapped, not re-worded — so no tool's established output format moves;
/// * a FAILED call uses the error channel (tail-only) rather than the tool's
///   own window, so the diagnosis printed last is never the part that is cut.
///
/// The cut itself, its marker and the media/placeholder exceptions live in
/// [`crate::output_truncate::finalize_result`]; this is only the adapter that
/// knows how a failure is recognised.
pub fn finalize_tool_output(tool: &str, text: String) -> String {
    // Compatibility entry (used by callers that only know the tool name):
    // keeps the historical status-JSON sniffing on.
    finalize_tool_output_for(tool, text, true)
}

/// Like [`finalize_tool_output`], but the status-JSON sniff is applied only
/// when the calling tool declares that its output is a status envelope.
pub fn finalize_tool_output_for(tool: &str, text: String, status_json: bool) -> String {
    let failed = tool_output_reports_failure_for(tool, &text, status_json);
    crate::output_truncate::finalize_result(tool, text, failed)
}

/// The failure predicate for one tool's output (P1-36).
///
/// A call failed when its text is on the error channel ("Error: …"). A JSON
/// body is examined ONLY for tools whose output contract is a status envelope
/// (`reports_status_json()`): raw JSON data returned by json_query, shell
/// stdout, fetched pages, MCP or dynamic tools may legitimately contain
/// `"ok": false` or `"error"` and is DATA, not a failed call.
pub fn tool_output_reports_failure(text: &str, status_json: bool) -> bool {
    if text.starts_with(TOOL_ERROR_PREFIX) {
        return true;
    }
    status_json && json_status_reports_failure(text)
}

fn json_status_reports_failure(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            if let Some(ok) = v.get("ok").and_then(|x| x.as_bool()) {
                if !ok {
                    return true;
                }
            } else if v.get("error").is_some_and(|e| {
                !e.is_null() && e.as_str().map(|s| !s.trim().is_empty()).unwrap_or(true)
            }) {
                return true;
            }
        }
    }
    false
}

/// The tool-aware failure predicate (v3.1.1).
///
/// Everything [`output_reports_failure`] treats as an error, PLUS the shapes
/// that only an exec tool can produce:
///
/// * `run_shell` / `python_exec` / `cargo_exec` report a non-zero process exit
///   as an ordinary Ok string (`exit_code=N\n…`). That is a failed call, not a
///   successful one -- the row must say failed (and carry the exit code), not
///   "ran" with output counts;
/// * a cancelled exec prints `cancelled\nstdout:…` — also not a success;
/// * `smart_test` reporting "Test run FAILED…" did fail the test run.
///
/// It is deliberately tool-scoped: a successful `read_file` of a log whose body
/// happens to contain `exit_code=1` is not a failed call.
pub fn output_reports_failure_for(tool: &str, text: &str) -> bool {
    tool_output_reports_failure_for(tool, text, true)
}

/// One predicate for both the tool-aware failure shapes and the status-JSON
/// contract: error-channel prefix, exec exit code / cancellation / smart_test
/// failure, plus (only for tools that declare a status envelope) a failed JSON
/// status object.
pub fn tool_output_reports_failure_for(tool: &str, text: &str, status_json: bool) -> bool {
    if tool_output_reports_failure(text, status_json) {
        return true;
    }
    let t = tool.to_lowercase();
    if matches!(
        t.as_str(),
        "run_shell" | "python_exec" | "cargo_exec" | "bash" | "shell" | "run_command" | "exec_command"
    ) {
        if let Some(code) = crate::agent::parse_exit_code(text) {
            if code != 0 {
                return true;
            }
        }
        let first = text.lines().next().unwrap_or("").trim();
        if first == "cancelled" {
            return true;
        }
    }
    if t == "smart_test" && text.trim_start().starts_with("Test run FAILED") {
        return true;
    }
    false
}

/// Historical predicate: error-channel prefix OR JSON status object. Kept for
/// callers without a `Tool` value; the registry uses the tool-aware path.
pub fn output_reports_failure(text: &str) -> bool {
    tool_output_reports_failure(text, true)
}

/// Helper: a simple tool from a closure
pub struct FnTool {
    spec: ToolSpec,
    f: Box<dyn Fn(ToolArgs) -> anyhow::Result<ToolOutput> + Send + Sync>,
    status_json: bool,
}

impl FnTool {
    pub fn new(spec: ToolSpec, f: impl Fn(ToolArgs) -> anyhow::Result<ToolOutput> + Send + Sync + 'static) -> Self {
        Self { spec, f: Box::new(f), status_json: false }
    }
    /// Declare that this closure returns a JSON status envelope (`ok`/`error`),
    /// so `ok:false` counts as a failed call.
    pub fn declares_status_json(mut self) -> Self {
        self.status_json = true;
        self
    }
}

impl Tool for FnTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        (self.f)(args)
    }
    fn reports_status_json(&self) -> bool {
        self.status_json
    }
}

/// A tool's JSON Schema for integer params
pub fn int_param(desc: &str) -> Value {
    serde_json::json!({ "type": "integer", "description": desc })
}

/// A tool's JSON Schema for string params
pub fn str_param(desc: &str) -> Value {
    serde_json::json!({ "type": "string", "description": desc })
}

/// Convenience: build an object schema from properties
pub fn object_schema(required: Vec<&str>, properties: Value) -> Value {
    serde_json::json!({
        "type": "object",
        "required": required,
        "properties": properties
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo_tool() -> FnTool {
        FnTool::new(
            ToolSpec {
                name: "echo".into(),
                description: "Echo text back".into(),
                parameters: object_schema(vec!["text"], serde_json::json!({ "text": str_param("Text to echo") })),
            },
            |args| {
                let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                Ok(text.to_string())
            },
        )
    }

    fn add_tool() -> FnTool {
        FnTool::new(
            ToolSpec {
                name: "add".into(),
                description: "Add two integers".into(),
                parameters: object_schema(vec!["a", "b"], serde_json::json!({
                    "a": int_param("First number"), "b": int_param("Second number")
                })),
            },
            |args| {
                let a = args.get("a").and_then(|v| v.as_i64()).unwrap_or(0);
                let b = args.get("b").and_then(|v| v.as_i64()).unwrap_or(0);
                Ok((a + b).to_string())
            },
        )
    }

    #[test]
    fn register_and_lookup() {
        let reg = ToolRegistry::new();
        reg.register(echo_tool());
        reg.register(add_tool());
        assert_eq!(reg.len(), 2);
        assert!(reg.has("echo"));
        assert!(reg.has("add"));
        assert!(!reg.has("nope"));
        assert_eq!(reg.spec("echo").unwrap().name, "echo");
    }

    #[test]
    fn unregister_removes() {
        let reg = ToolRegistry::new();
        reg.register(echo_tool());
        assert!(reg.unregister("echo"));
        assert!(!reg.has("echo"));
        assert!(!reg.unregister("echo"));
    }

    #[test]
    fn execute_tool() {
        let reg = ToolRegistry::new();
        reg.register(add_tool());
        let res = reg.execute("add", serde_json::json!({"a": 2, "b": 3}), "call-1").unwrap();
        assert!(res.success);
        assert_eq!(res.output, "5");
        assert_eq!(res.call_id, "call-1");
    }

    #[test]
    fn execute_missing_tool_errors() {
        let reg = ToolRegistry::new();
        let res = reg.execute("missing", serde_json::json!({}), "c1");
        assert!(res.is_err());
    }

    #[test]
    fn execute_failing_tool_reports_error_not_panic() {
        let reg = ToolRegistry::new();
        reg.register(FnTool::new(
            ToolSpec { name: "boom".into(), description: "fails".into(), parameters: serde_json::json!({}) },
            |_| anyhow::bail!("boom"),
        ));
        let res = reg.execute("boom", serde_json::json!({}), "c1").unwrap();
        assert!(!res.success);
        assert!(res.output.contains("boom"));
    }

    #[test]
    fn specs_list_all() {
        let reg = ToolRegistry::new();
        reg.register(echo_tool());
        reg.register(add_tool());
        let specs = reg.specs();
        assert_eq!(specs.len(), 2);
    }

    #[test]
    fn finalize_tool_output_cuts_by_the_tools_policy() {
        // grep_files is a head-only tool: the ranked hits are at the front, so a
        // cut must keep the head and add exactly one marker.
        let body = "src/main.rs:1: hit\n".repeat(4_000);
        let out = finalize_tool_output("grep_files", body.clone());
        assert!(out.len() < body.len());
        assert!(out.starts_with("src/main.rs:1: hit\n"));
        assert!(out.ends_with("bytes omitted …]\n"), "the cut must be marked: {:?}", &out[out.len().saturating_sub(40)..]);
    }

    #[test]
    fn finalize_tool_output_routes_a_failed_call_to_the_error_channel() {
        // A failing body is recognised by the registry's own error prefix and
        // truncated tail-only, so the diagnosis at the END survives.
        let mut body = String::from("Error: command failed\n");
        body.push_str(&"note: retrying\n".repeat(2_000));
        body.push_str("fatal: the last line is the diagnosis\n");
        let out = finalize_tool_output("cargo_exec", body.clone());
        assert!(
            out.ends_with("fatal: the last line is the diagnosis\n"),
            "tail must survive, got: {:?}",
            &out[out.len().saturating_sub(60)..]
        );
        assert!(!out.contains("Error: command failed"), "the head is what may be cut");
        assert!(out.len() < body.len());
    }

    #[test]
    fn execute_finalises_a_large_result_at_the_registry() {
        // The end-to-end point: a tool that returns a huge body leaves the
        // registry already cut, and an ordinary body leaves byte-identical.
        let reg = ToolRegistry::new();
        reg.register(FnTool::new(
            ToolSpec { name: "read_file".into(), description: "verbose".into(), parameters: serde_json::json!({}) },
            |_| Ok("row\n".repeat(50_000)),
        ));
        let res = reg.execute("read_file", serde_json::json!({}), "c1").unwrap();
        assert!(res.success);
        assert!(res.output.len() < 70 * 1024, "kept {} bytes", res.output.len());
        assert!(res.output.starts_with("row\n"));
        assert!(res.output.contains("bytes omitted"));

        let reg2 = ToolRegistry::new();
        reg2.register(echo_tool());
        let small = reg2.execute("echo", serde_json::json!({ "text": "unchanged\n" }), "c2").unwrap();
        assert_eq!(small.output, "unchanged\n", "an under-budget body must not be reformatted");
    }

    #[test]
    fn an_ok_tool_body_that_reports_an_error_is_a_failed_call() {
        let reg = ToolRegistry::new();
        reg.register(FnTool::new(
            ToolSpec {
                name: "refuser".into(),
                description: "returns a failure as Ok".into(),
                parameters: serde_json::json!({}),
            },
            |_| Ok(format!("{}refused by policy", TOOL_ERROR_PREFIX)),
        ));
        let res = reg.execute("refuser", serde_json::json!({}), "c1").unwrap();
        assert!(
            !res.success,
            "an Ok body in the error channel must not be recorded as success"
        );
        assert!(res.output.starts_with(TOOL_ERROR_PREFIX), "{}", res.output);
    }
}
