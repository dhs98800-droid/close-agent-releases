//! `run_shell` — generic shell command execution (generic shell execution).
//!
//! Lets the agent run ANY project command (npm test, go test, tsc --noEmit,
//! pytest, make, ...), not just python/cargo. Per the coding-agent engineering
//! doc (stage 2): "run_shell / capture_stdout_stderr / timeout / working_dir".
//!
//! Safety: bounded timeout (kills the process tree), cancellable via the
//! process registry, output streamed live + truncated on large size, working
//! dir defaults to the agent's cwd.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

// ---------------------------------------------------------------- capture ---
//
// v4.0.0 (N6): workflow shell chaining needs the RAW stdout of a shell step,
// not the model-facing envelope. The envelope is plain text that can contain
// any line from the command itself ("stderr:", "[journal] …", "[sandbox…"),
// so parsing it back is ambiguous. Internal callers (RuntimeWorkflowHost) pass
// a private `_workflow_stdout_capture` token; the tool records the exact
// (already truncated) stdout string under that token before formatting the
// envelope, and the caller takes it without ever parsing the text.

thread_local! {
    static CAPTURE_TOKEN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn stdout_captures() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static CAPTURES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, String>>,
    > = std::sync::OnceLock::new();
    CAPTURES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn record_stdout_capture(stdout: &str) {
    let token = CAPTURE_TOKEN.with(|slot| slot.borrow().clone());
    if let Some(token) = token {
        if let Ok(mut map) = stdout_captures().lock() {
            map.insert(token, stdout.to_string());
        }
    }
}

/// Take the raw stdout captured for an internal workflow shell step. Returns
/// None when the command failed before producing output or the token is unknown.
pub fn take_captured_stdout(token: &str) -> Option<String> {
    stdout_captures()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(token))
}

struct CaptureGuard;
impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURE_TOKEN.with(|slot| *slot.borrow_mut() = None);
    }
}

pub struct RunShellTool;

impl Tool for RunShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_shell".into(),
            description: "Run a shell command and capture stdout/stderr. \
                It runs in a working directory; commands include npm/pytest/go/tsc/make/git/python \
                and others; the timeout \
                defaults to [tools] default_tool_timeout_secs (120s) and may be raised up to \
                [tools] max_tool_timeout_secs (3600s); on timeout the process tree is killed and \
                the CALL fails (the turn continues). Optional stdin, per-command env vars, and \
                live streaming. Use this to run tests, linters, type-checkers and builds that are \
                not python/cargo."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["command"],
                serde_json::json!({
                    "command": { "type": "string", "description": "Shell command to run (e.g. \"npm test\" or \"python -m pytest -q\")" },
                    "dir": { "type": "string", "description": "Working directory (default: current)" },
                    "timeout": { "type": "integer", "description": "Timeout seconds (default from [tools] default_tool_timeout_secs, capped by [tools] max_tool_timeout_secs)" },
                    "stdin": { "type": "string", "description": "Optional text piped to the command's stdin" },
                    "env": { "type": "object", "description": "Optional environment variables for this command, e.g. {\"NODE_ENV\":\"test\"}" },
                    "sandbox_permissions": { "type": "string", "enum": ["workspace-write", "danger-full-access"], "description": "The narrowest wider sandbox mode for a one-shot retry of the exact command the sandbox just denied; the retry asks the user for approval. Valid only together with justification." },
                    "justification": { "type": "string", "description": "One-sentence reason shown to the user when sandbox_permissions asks for a one-shot escalation." }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        self.run_with_progress(args, &noop)
    }

    fn run_with_progress(
        &self,
        args: ToolArgs,
        on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) -> anyhow::Result<ToolOutput> {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if command.is_empty() {
            return Err(anyhow::anyhow!("run_shell: 'command' must be non-empty"));
        }
        // v1.0.130: resolve against the agent workspace, never the app cwd.
        let dir = crate::sandbox::resolve_tool_dir(
            args.get("dir").and_then(|v| v.as_str()).unwrap_or(""),
        );
        crate::sandbox::ensure_tool_dir(&dir)?;
        if !dir.is_dir() {
            return Err(anyhow::anyhow!(
                "run_shell: working directory does not exist: {}",
                dir.display()
            ));
        }
        let dir = dir.to_string_lossy().to_string();
        // v3.0 R10-B: the per-call ceiling lives in ONE place (see
        // crate::tool_timeout). A call that names nothing gets the configured
        // default instead of a hard-coded 60, and nothing may exceed the cap.
        let timeout = crate::tool_timeout::resolve_or_default(
            args.get("timeout").and_then(|v| v.as_u64()),
        );
        let stdin = args.get("stdin").and_then(|v| v.as_str()).map(|s| s.to_string());
        // v1.0.123: the background-job runner asks for a LIVE stdin pipe so
        // `bg_append` can steer a running `proc` job. Private flag — never
        // advertised in the schema.
        let pipe_stdin = args.get("_bg_pipe_stdin").and_then(|v| v.as_bool()).unwrap_or(false)
            && stdin.is_none();
        // v4.0.0 (N6): private capture token for workflow template chaining.
        let capture_token = args
            .get("_workflow_stdout_capture")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let env: Vec<(String, String)> = args
            .get("env")
            .and_then(|v| v.as_object())
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        // v3.2: per-call sandbox escalation (reference escalation.ts). The argument
        // pairing is validated first; a strictly wider mode parks the call on
        // the approval card and, only on allowed-once, applies to THIS call.
        let mut policy = crate::sandbox::Policy::current();
        let sp = args.get("sandbox_permissions").and_then(|v| v.as_str());
        let just = args.get("justification").and_then(|v| v.as_str());
        crate::sandbox_escalation::validate_escalation_args(sp, just)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if let Some(target) = sp {
            let request = crate::sandbox_escalation::EscalationRequest {
                requested_mode: target.to_string(),
                justification: just.unwrap_or("").to_string(),
                effective_mode: policy.mode(),
                subject: "command".to_string(),
                host: None,
            };
            match crate::sandbox_escalation::approve_escalation(&request, Some(ask_sandbox_escalation)) {
                Ok(granted) => {
                    if granted != policy.mode() {
                        crate::audit::emit(
                            "sandbox/escalation",
                            serde_json::json!({
                                "tool": "run_shell",
                                "from": crate::sandbox::canonical_mode_name(policy.mode()),
                                "to": crate::sandbox::canonical_mode_name(granted),
                                "outcome": "allowed-once",
                            }),
                        );
                        policy = policy.with_mode(granted);
                    }
                }
                Err(e) => {
                    crate::audit::emit(
                        "sandbox/escalation",
                        serde_json::json!({
                            "tool": "run_shell",
                            "from": crate::sandbox::canonical_mode_name(policy.mode()),
                            "requested": target,
                            "outcome": "denied",
                            "code": e.code(),
                        }),
                    );
                    return Err(anyhow::anyhow!("{e}"));
                }
            }
        }

        CAPTURE_TOKEN.with(|slot| *slot.borrow_mut() = capture_token);
        let _capture_guard = CaptureGuard;
        run_shell_command_full(&command, &dir, timeout as u32, stdin.as_deref(), pipe_stdin, &env, &policy, on_progress)
    }
}

/// Ask the user for one sandbox escalation through the in-place approval card.
/// Headless/no-router environments fail closed (Decision::Unavailable).
fn ask_sandbox_escalation(
    reason: &str,
    request: &crate::sandbox_escalation::EscalationRequest,
) -> crate::sandbox_escalation::EscalationOutcome {
    use crate::sandbox_escalation::EscalationOutcome;
    let target = crate::sandbox::SandboxMode::parse(&request.requested_mode);
    let full_reason = crate::sandbox_escalation::escalation_reason(request, target);
    let secs = crate::approval::timeout_secs(0);
    let now = crate::approval::now_secs();
    let id = crate::approval::new_id();
    // The approval card belongs to the RUNNING tool call. Carry its real
    // call id, full arguments and cwd so the GUI binds the card to the
    // persisted tool row (and later to the finished result) instead of drawing
    // a second card with only the escalation fields — that mismatch was the
    // "parameters unavailable / the call did not run" bug after approving.
    let ctx = crate::sandbox_policy::current_call_context();
    let session_id = ctx
        .as_ref()
        .and_then(|c| c.session_id.clone())
        .unwrap_or_default();
    let tool_call_id = ctx
        .as_ref()
        .and_then(|c| c.call_id.clone())
        .unwrap_or_default();
    let cwd = ctx
        .as_ref()
        .and_then(|c| c.cwd.clone())
        .unwrap_or_default();
    let actual_args: Option<serde_json::Value> = ctx
        .as_ref()
        .and_then(|c| c.args_json.as_deref())
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let fallback_args = serde_json::json!({
        "sandbox_permissions": request.requested_mode,
        "justification": request.justification,
    });
    // Keep the card payload valid JSON: a byte-cut JSON string cannot be
    // parsed by the UI and renders as "parameters unavailable".
    let args_json = match &actual_args {
        Some(value) => crate::approval::bounded_args_json(&value.to_string()),
        None => fallback_args.to_string(),
    };
    let preview = match &actual_args {
        Some(value) => crate::confirm::preview_for("run_shell", value, &cwd),
        None => crate::confirm::ConfirmPreview::default(),
    };
    let task_id = crate::journal::current_task();
    crate::permissions::audit_approval_asked(
        &id,
        &session_id,
        &task_id,
        "run_shell",
        &tool_call_id,
        &full_reason,
        crate::permissions::ApprovalPolicy::Ask,
    );
    let view = crate::approval::ApprovalView {
        approval_id: id.clone(),
        task_id,
        session_id,
        tool_call_id,
        tool: "run_shell".to_string(),
        args_json,
        args_summary: reason.chars().take(160).collect(),
        preview,
        risk_class: Some("sandbox_escalation".to_string()),
        expires_at: now.saturating_add(secs),
        expires_at_iso: crate::approval::iso8601(now.saturating_add(secs)),
    };
    let decision = crate::approval::request(view, std::time::Duration::from_secs(secs), None);
    crate::permissions::audit_approval_decided(&id, decision);
    EscalationOutcome::from_decision(decision)
}

#[cfg(test)]
fn run_shell_command(
    command: &str,
    dir: &str,
    timeout_secs: u32,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    let policy = crate::sandbox::Policy::current();
    run_shell_command_full(command, dir, timeout_secs, None, false, &[], &policy, on_progress)
}

/// v1.0.68: join a drain thread with a deadline. A grandchild that inherited
/// stdout keeps the pipe open, so a plain `join()` blocks forever even after
/// the process tree was killed — the tool call then never returned and the
/// session hung. Partial output is dropped in that (rare) case.
fn join_bounded(
    handle: Option<std::thread::JoinHandle<String>>,
    dur: std::time::Duration,
) -> String {
    let Some(handle) = handle else {
        return String::new();
    };
    let deadline = std::time::Instant::now() + dur;
    while !handle.is_finished() {
        if std::time::Instant::now() >= deadline {
            return String::new();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    handle.join().unwrap_or_default()
}

/// unified_exec 每通道的输出上限。比工具层的 2000 行 / 50KB 截断大得多：
/// 前者是"别把内存吃光"的硬边界，后者才是对模型展示的截断策略（见
/// [truncate_output]）。留出余量也让增量进度推送在正常命令上不会碰到缓冲重排。
const UNIFIED_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// 分流点：unix 走 [crate::unified_exec]（句柄化执行，超时由
/// [crate::unified_exec::ExecRequest::timeout_ms] 承担）；非 unix 没有
/// process_group / kill(-pgid) 语义，退回改动前的实现（成对守卫见下方同名函数）。
#[cfg(unix)]
fn run_shell_command_full(
    command: &str,
    dir: &str,
    timeout_secs: u32,
    stdin_text: Option<&str>,
    pipe_stdin: bool,
    env: &[(String, String)],
    policy: &crate::sandbox::Policy,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    // 后台任务需要把"活着的" stdin 管道交给 process_registry 供 bg_append 写入，
    // 而 unified_exec 在 start 时就把 stdin 管道收进自己的写线程了。这条私有路径
    // 保持旧实现，对外行为不变；普通工具调用不受影响。
    if pipe_stdin {
        return run_shell_command_legacy(command, dir, timeout_secs, stdin_text, pipe_stdin, env, policy, on_progress);
    }
    run_shell_unified(command, dir, timeout_secs, stdin_text, env, policy, on_progress)
}

/// 非 unix：退回原来的实现（平台分支的另一半）。
#[cfg(not(unix))]
fn run_shell_command_full(
    command: &str,
    dir: &str,
    timeout_secs: u32,
    stdin_text: Option<&str>,
    pipe_stdin: bool,
    env: &[(String, String)],
    policy: &crate::sandbox::Policy,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    run_shell_command_legacy(command, dir, timeout_secs, stdin_text, pipe_stdin, env, policy, on_progress)
}

/// unix 主路径：一次调用走统一执行器。
///
/// 与旧实现的三处关键差异：
/// 1. 超时由 `ExecRequest::timeout_ms` 判定（[crate::unified_exec::poll] 返回
///    [crate::unified_exec::Poll::TimedOut]），到点后 [crate::unified_exec::kill]
///    杀整个进程组，并返回**明确的超时文本**而不是通用错误。
/// 2. 输出先落在 unified_exec 的有界缓冲里，再交给 [truncate_output] 做工具层
///    截断 —— 两条上限都在，输出不会无限增长。
/// 3. 沙箱策略仍在构造期生效：先让 [crate::sandbox::command] 把允许列表 / 脚本
///    筛查 / 环境清洗烙进 Command，再交给
///    [crate::unified_exec::start_prepared] 去 spawn 与搬运输出。
#[cfg(unix)]
fn run_shell_unified(
    command: &str,
    dir: &str,
    timeout_secs: u32,
    stdin_text: Option<&str>,
    env: &[(String, String)],
    policy: &crate::sandbox::Policy,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    use crate::unified_exec::{self, ExecRequest, Poll};

    let builder = match crate::sandbox::command(policy, "sh", &["-c".to_string(), command.to_string()]) {
        Ok(c) => c,
        Err(e) => {
            // 与旧路径一致：策略可以在任何进程启动前就拒绝，拒绝理由要可读，
            // 并带上"不要重试"的提示。
            let mut msg = format!("{e}");
            if let Some(note) = crate::sandbox::hint(&msg) {
                msg.push_str(&format!("\n\n{note}"));
            }
            return Err(anyhow::anyhow!(msg));
        }
    };
    let pre_image = crate::sandbox::pre_spawn_snapshot(policy);

    let req = ExecRequest {
        cwd: Some(std::path::PathBuf::from(dir)),
        env: env.to_vec(),
        stdin: stdin_text.map(|s| s.to_string()),
        // 0 秒在旧实现里是"首次轮询立即超时"；这里按 1 秒下限处理，避免
        // timeout_ms = 0 在 unified_exec 里表示"不设超时"（那会变成永不超时）。
        timeout_ms: u64::from(timeout_secs.max(1)) * 1000,
        max_output_bytes: UNIFIED_MAX_OUTPUT_BYTES,
        ..ExecRequest::default()
    };
    let mut handle = unified_exec::start_prepared(builder, req)
        .map_err(|e| anyhow::anyhow!("run_shell: failed to start: {e}"))?;
    let pid = handle.pid();
    let call_id = uuid::Uuid::new_v4().to_string();
    crate::process_registry::register_process(pid, &call_id);

    let mut stream = StreamCursor::default();
    let exit = loop {
        match unified_exec::poll(&mut handle) {
            Ok(Poll::Running) => {
                stream.pump(&handle, on_progress);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(Poll::Exited { code }) => break code.unwrap_or(-1),
            Ok(Poll::TimedOut) => {
                // 超时是工具层的正常结果，不是错误：给模型明确的超时文本 +
                // 可调大的提示，和旧实现逐字一致。
                let _ = unified_exec::kill(&mut handle);
                crate::process_registry::unregister_process(pid);
                stream.pump(&handle, on_progress);
                let stdout = truncate_output(&handle.stdout().text).0;
                let stderr = truncate_output(&handle.stderr().text).0;
                // v3.0 R10-B: a timeout is a FAILED tool call, not a
                // successful one with a sad note. The turn carries on.
                return Err(anyhow::anyhow!(crate::tool_timeout::timed_out_message(
                    u64::from(timeout_secs),
                    crate::tool_timeout::current().ceiling_secs.max(u64::from(timeout_secs)),
                    &stdout,
                    &stderr
                )));
            }
            Err(e) => {
                let _ = unified_exec::kill(&mut handle);
                crate::process_registry::unregister_process(pid);
                return Err(anyhow::anyhow!("run_shell: failed to query process status: {e}"));
            }
        }
        if crate::process_registry::is_cancel_requested_here() {
            let _ = unified_exec::kill(&mut handle);
            crate::process_registry::unregister_process(pid);
            stream.pump(&handle, on_progress);
            let stdout = truncate_output(&handle.stdout().text).0;
            let stderr = truncate_output(&handle.stderr().text).0;
            record_stdout_capture(&stdout);
            return Ok(format!("cancelled\nstdout:\n{stdout}\nstderr:\n{stderr}"));
        }
    };
    crate::process_registry::unregister_process(pid);
    stream.pump(&handle, on_progress);

    let stdout = handle.stdout().text;
    let stderr = handle.stderr().text;
    Ok(assemble_result(exit, &stdout, &stderr, &pre_image))
}

/// 进度流游标：unified_exec 的缓冲随时可读，这里只把"新出现的增量"推给
/// on_progress，保持旧实现逐块流式回调的对外行为。
#[cfg(unix)]
#[derive(Default)]
struct StreamCursor {
    stdout: usize,
    stderr: usize,
}

#[cfg(unix)]
impl StreamCursor {
    fn pump(
        &mut self,
        handle: &crate::unified_exec::ExecHandle,
        on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) {
        for (sent, seen) in [
            (&mut self.stdout, handle.stdout()),
            (&mut self.stderr, handle.stderr()),
        ] {
            // 截断后文本是"头 + 省略标记 + 尾"，前缀不再稳定，增量语义失效；
            // 此时停止推送，最终结果仍由 assemble_result 完整给出。
            if seen.is_truncated() || seen.text.len() <= *sent {
                continue;
            }
            if !seen.text.is_char_boundary(*sent) {
                continue;
            }
            on_progress(&seen.text[*sent..]);
            *sent = seen.text.len();
        }
    }
}

/// 把退出码与两路输出拼成工具结果文本（旧实现与统一执行器共用，保证格式不变）。
///
/// 输出先过 [truncate_output]（2000 行 / 50KB），过大时落临时文件并在结果里
/// 写明路径，截断策略与改造前完全一致。
fn assemble_result(
    exit: i32,
    stdout: &str,
    stderr: &str,
    pre_image: &crate::sandbox::SpawnGuard,
) -> String {
    let (stdout_summary, stdout_extra) = truncate_output(stdout);
    let (stderr_summary, stderr_extra) = truncate_output(stderr);
    record_stdout_capture(&stdout_summary);

    let mut result = format!("exit_code={exit}\n");
    if !stdout_summary.is_empty() {
        result.push_str(&format!("stdout:\n{stdout_summary}\n"));
    }
    if !stderr_summary.is_empty() {
        result.push_str(&format!("stderr:\n{stderr_summary}\n"));
    }
    if let Some(path) = stdout_extra {
        result.push_str(&format!("stdout_truncated_to: {path}\n"));
    }
    if let Some(path) = stderr_extra {
        result.push_str(&format!("stderr_truncated_to: {path}\n"));
    }
    // v1.0.117 (M4): name the rule when the refusal came from the sandbox.
    let attributed = crate::sandbox::attribute_last(Some(exit), stderr);
    let refused = exit != 0
        || matches!(
            attributed,
            Some(crate::sandbox_provider::RunAttribution::Denied { .. })
                | Some(crate::sandbox_provider::RunAttribution::RunnerFailure { .. })
        );
    if refused {
        if let Some(report) = crate::sandbox::last_execution_report() {
            result.push_str(&format!("\n{}\n", report.line()));
        }
        match &attributed {
            Some(crate::sandbox_provider::RunAttribution::RunnerFailure { detail }) => {
                result.push_str(&format!(
                    "\n[sandbox] runner-failure: the sandbox runner failed before the command ran: {detail}\n"
                ));
            }
            Some(crate::sandbox_provider::RunAttribution::Denied { signature, detail }) => {
                let mode_now = crate::sandbox::Policy::current().mode();
                result.push_str(&format!(
                    "\n{} ({detail}; signature: {signature})\n",
                    crate::sandbox_escalation::sandbox_denial_marker(mode_now)
                ));
            }
            _ => {}
        }
    }
    if crate::sandbox::policy_enforced() {
        if let Some(note) = crate::sandbox::hint(&result) {
            result.push_str(&format!("\n{note}\n"));
        }
    }
    if let Some(note) = pre_image.note() {
        result.push_str(&format!("\n{note}\n"));
    }
    result.trim_end().to_string()
}

/// 改动前的实现，保留两处用途：非 unix 平台的唯一路径，以及 unix 上需要把
/// live stdin 管道交给 process_registry 的后台任务（`_bg_pipe_stdin`）。
fn run_shell_command_legacy(
    command: &str,
    dir: &str,
    timeout_secs: u32,
    stdin_text: Option<&str>,
    pipe_stdin: bool,
    env: &[(String, String)],
    policy: &crate::sandbox::Policy,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    use std::process::Stdio;

    // Windows: cmd /C <command>; POSIX: sh -c <command>.
    let (shell, flag): (&str, &str) = if cfg!(windows) {
        ("cmd.exe", "/C")
    } else {
        ("sh", "-c")
    };
    // v1.0.117 (M4): the ONLY way this tool starts a process. `sandbox::command`
    // applies the policy before it starts (allowlist + shell screen + kernel
    // confinement); a missing sandbox backend is an error, never a silent
    // unsandboxed run.
    let mut cmd = match crate::sandbox::command(policy, shell, &[flag.to_string(), command.to_string()]) {
        Ok(c) => c,
        Err(e) => {
            // v1.1.4: the policy can refuse before anything starts. Keep the
            // refusal readable and carry the "do not retry" hint, so a refused
            // command is not silently retried by the model.
            let mut msg = format!("{e}");
            if let Some(note) = crate::sandbox::hint(&msg) {
                msg.push_str(&format!("\n\n{note}"));
            }
            return Err(anyhow::anyhow!(msg));
        }
    };
    // v1.1.4: command() pre-imaged the workspace once for this task. Report it
    // when the snapshot could not cover everything, so an unrecoverable tree is
    // visible in the result instead of being discovered during an undo.
    let pre_image = crate::sandbox::pre_spawn_snapshot(policy);
    cmd.current_dir(dir)
        .stdin(if stdin_text.is_some() || pipe_stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    crate::util::hide_console(&mut cmd);
    // v1.0.68: give the child its own process group so the POSIX branch of
    // `kill_process_tree` (`kill -9 -<pid>`) actually reaches grandchildren.
    // Without this the group id never equalled the child pid and the group kill
    // failed with "No such process", leaking npm/cargo/pytest subprocess trees
    // (and risking a kill of an unrelated recycled pid).
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Err(anyhow::anyhow!("run_shell: failed to start: {e}")),
    };
    let pid = child.id();
    if let Some(text) = stdin_text {
        if let Some(mut pipe) = child.stdin.take() {
            let data = text.as_bytes().to_vec();
            // Write on a helper thread: a command that ignores stdin must not
            // block the parent while its stdout pipe fills.
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = pipe.write_all(&data);
            });
        }
    } else if pipe_stdin {
        // v1.0.123: hand the live pipe to the process registry under the
        // CURRENT task (the bg job's `bgjob:<id>`), where `bg_append` writes.
        // Dropped by `close_stdin_for_task` / when the process exits.
        if let Some(pipe) = child.stdin.take() {
            crate::process_registry::register_stdin(pipe);
        }
    }
    let call_id = uuid::Uuid::new_v4().to_string();
    crate::process_registry::register_process(pid, &call_id);

    // Drain stdout/stderr on threads (streaming + prevents pipe-buffer deadlock).
    use std::io::{BufRead, BufReader};
    fn drain<S: std::io::Read + Send + 'static>(
        s: S,
        cb: std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            const CAPTURE_CAP: usize = 2 * 1024 * 1024;
            let reader = BufReader::new(s);
            let mut collected = String::new();
            let mut truncation_marked = false;
            for bytes in reader.split(b'\n').flatten() {
                let text = crate::util::decode_text(&bytes);
                if !text.is_empty() {
                    cb(&(text.clone() + "\n"));
                }
                if collected.len() < CAPTURE_CAP {
                    collected.push_str(&text);
                    collected.push('\n');
                } else if !truncation_marked {
                    // P2-57: the legacy capture (Windows' only path, and the
                    // `_bg_pipe_stdin` path everywhere) used to stop collecting
                    // at 2 MiB in silence. A trailing error line then looked
                    // absent instead of missing. Say the cut happened.
                    truncation_marked = true;
                    collected.push_str(&format!(
                        "\n[output truncated at {CAPTURE_CAP} bytes during capture; later output was NOT collected]\n"
                    ));
                }
            }
            collected
        })
    }
    let stdout_h = child.stdout.take().map(|s| drain(s, on_progress.clone()));
    let stderr_h = child.stderr.take().map(|s| drain(s, on_progress.clone()));

    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if crate::process_registry::is_cancel_requested_here() {
                    crate::process_registry::kill_process_tree(pid);
                    let _ = child.wait();
                    crate::process_registry::unregister_process(pid);
                    let out = join_bounded(stdout_h, std::time::Duration::from_secs(2));
                    let err = join_bounded(stderr_h, std::time::Duration::from_secs(2));
                    record_stdout_capture(&out);
                    return Ok(format!("cancelled\nstdout:\n{out}\nstderr:\n{err}"));
                }
                if start.elapsed() >= std::time::Duration::from_secs(timeout_secs as u64) {
                    crate::process_registry::kill_process_tree(pid);
                    let _ = child.wait();
                    crate::process_registry::unregister_process(pid);
                    let out = join_bounded(stdout_h, std::time::Duration::from_secs(2));
                    let err = join_bounded(stderr_h, std::time::Duration::from_secs(2));
                    return Err(anyhow::anyhow!(crate::tool_timeout::timed_out_message(
                        u64::from(timeout_secs),
                        crate::tool_timeout::current().ceiling_secs.max(u64::from(timeout_secs)),
                        &out,
                        &err
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                // v1.0.62 (CA-010): a status-query failure is a real error, not
                // a normal exit. Clean up the child/pipes before returning it.
                crate::process_registry::kill_process_tree(pid);
                let _ = child.wait();
                crate::process_registry::unregister_process(pid);
                let _ = join_bounded(stdout_h, std::time::Duration::from_secs(2));
                let _ = join_bounded(stderr_h, std::time::Duration::from_secs(2));
                return Err(anyhow::anyhow!(
                    "run_shell: failed to query process status: {e}"
                ));
            }
        }
    };
    crate::process_registry::unregister_process(pid);

    let stdout = join_bounded(stdout_h, std::time::Duration::from_secs(5));
    let stderr = join_bounded(stderr_h, std::time::Duration::from_secs(5));
    let exit = status.code().unwrap_or(-1);

    Ok(assemble_result(exit, &stdout, &stderr, &pre_image))
}

/// Truncate output > 2000 lines or > 50KB to a temp file; return (summary, saved_path).
fn truncate_output(output: &str) -> (String, Option<String>) {
    let lines = output.lines().count();
    let bytes = output.len();
    if lines <= 2000 && bytes <= 50 * 1024 {
        return (output.to_string(), None);
    }
    let path = std::env::temp_dir().join(format!("close_shell_out_{}.txt", uuid::Uuid::new_v4()));
    let summary: String = output.lines().take(200).collect::<Vec<_>>().join("\n");
    // P2-58: only hand back the path when the write actually succeeded — a
    // failed write used to be swallowed by `let _ =` and the reply still
    // named a file that does not exist.
    match std::fs::write(&path, output) {
        Ok(()) => (
            format!("{summary}\n... (truncated {lines} lines, {bytes} bytes)"),
            Some(path.to_string_lossy().into_owned()),
        ),
        Err(e) => (
            format!(
                "{summary}\n... (truncated {lines} lines, {bytes} bytes; full output could NOT be saved to {}: {e})",
                path.display()
            ),
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_command() {
        let r = RunShellTool.run(serde_json::json!({}));
        assert!(r.err().map(|e| e.to_string()).unwrap_or_default().contains("command"));
    }

    #[test]
    fn runs_echo_and_returns_exit_code() {
        // The cancel flag is process-global; a parallel cancel test must not
        // make this command exit as "cancelled".
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        let cmd = "echo hello_from_shell";
        let out = run_shell_command(cmd, ".", 30, &noop).unwrap();
        assert!(out.contains("hello_from_shell"), "got: {out}");
        assert!(out.contains("exit_code=0"), "got: {out}");
    }

    #[test]
    fn captures_nonzero_exit() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        let cmd = if cfg!(windows) { "exit /b 3" } else { "exit 3" };
        let out = run_shell_command(cmd, ".", 30, &noop).unwrap();
        assert!(out.contains("exit_code=3"), "got: {out}");
    }

    // -- 统一执行器接线（unix：run_shell → unified_exec ---------------------
    //
    // 这些用例都通过 run_shell_command → run_shell_command_full 走到
    // unified_exec 的句柄化路径（pipe_stdin = false）。加了 cfg(unix) 是因为
    // 脚本语法与统一执行器本身都只在 unix 上有意义；非 unix 的旧实现由上面
    // 未加守卫的用例覆盖。

    #[cfg(unix)]
    fn run_via_unified(cmd: &str, timeout_secs: u32) -> anyhow::Result<ToolOutput> {
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        run_shell_command(cmd, ".", timeout_secs, &noop)
    }

    /// 成功命令：退出码与输出文本格式与改造前逐字一致。
    #[cfg(unix)]
    #[test]
    fn unified_path_matches_previous_output_format() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("echo hello_unified", 30).unwrap();
        assert_eq!(out, "exit_code=0\nstdout:\nhello_unified", "got: {out}");
    }

    /// 非零退出码：仍然拿到 stdout，退出码如实上报。
    #[cfg(unix)]
    #[test]
    fn unified_path_keeps_stdout_on_nonzero_exit() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("echo before_fail; exit 7", 30).unwrap();
        assert!(out.contains("exit_code=7"), "got: {out}");
        assert!(out.contains("before_fail"), "got: {out}");
    }

    /// 超时：由 ExecRequest::timeout_ms 判定，返回明确超时文本（不是通用错误），
    /// 且真的按超时时间收手（进程组被杀，调用方不被拖住）。
    #[cfg(unix)]
    #[test]
    fn unified_path_times_out_with_explicit_text() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let started = std::time::Instant::now();
        // v3.0 R10-B: the timeout is an Err (a failed tool call), and the text
        // is unchanged so job runners and the model's retry prompt still see it.
        let err = run_via_unified("sleep 5", 1).unwrap_err().to_string();
        let out = err.as_str();
        assert!(out.contains("Tool timeout after 1s."), "got: {out}");
        assert!(out.contains("{timeout:true"), "got: {out}");
        assert!(out.contains("The command was killed"), "got: {out}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "timeout did not take effect: {:?}",
            started.elapsed()
        );
    }

    /// 大输出：仍然走 truncate_output（2000 行 / 50KB），不会因为换执行器而无限增长。
    #[cfg(unix)]
    #[test]
    fn unified_path_truncates_large_output() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("seq 1 5000", 30).unwrap();
        assert!(out.contains("exit_code=0"), "got: {out}");
        assert!(out.contains("... (truncated"), "got: {out}");
        assert!(out.contains("stdout_truncated_to:"), "got: {out}");
        // 摘要只留前 200 行，最后一行不该出现在结果正文里。
        assert!(!out.contains("\n5000\n"), "got: {out}");
    }

    /// Unicode：多字节字符跨读缓冲边界也不会被切碎。
    #[cfg(unix)]
    #[test]
    fn unified_path_preserves_unicode_output() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("echo 'hello 中文 🎉'", 30).unwrap();
        assert!(out.contains("中文"), "got: {out}");
        assert!(out.contains("🎉"), "got: {out}");
        assert!(out.contains("exit_code=0"), "got: {out}");
    }

    /// 命令不存在：basename 在允许列表内、但路径不存在，于是过得了筛查、由 shell
    /// 真正去 exec —— 退出码 127 + 可读的 stderr，而不是 panic 或空输出。
    #[cfg(unix)]
    #[test]
    fn unified_path_reports_missing_binary_readably() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("/nonexistent/sh", 30).unwrap();
        assert!(out.contains("exit_code=127"), "got: {out}");
        assert!(
            out.contains("No such file") || out.contains("not found"),
            "expected readable diagnostic, got: {out}"
        );
    }

    /// 程序不在策略允许列表：要么给出可读拒绝，要么在 danger 模式下给 127，
    /// 两种都是可读错误，绝不 panic / 挂住。
    #[cfg(unix)]
    #[test]
    fn unified_path_refuses_unknown_program_readably() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        match run_via_unified("close_missing_program_xyz", 30) {
            Ok(text) => assert!(text.contains("exit_code=127"), "got: {text}"),
            Err(e) => {
                let msg = e.to_string();
                assert!(msg.contains("close_missing_program_xyz"), "got: {msg}");
            }
        }
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-57: the legacy capture path (Windows' only path, and `_bg_pipe_stdin`
    /// on unix) stopped collecting at 2 MiB silently. The captured text must
    /// carry an explicit truncation marker so a missing tail cannot look whole.
    #[cfg(unix)]
    #[test]
    fn p2_57_legacy_capture_marks_its_truncation() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        let policy = crate::sandbox::Policy::current();
        let out = run_shell_command_full(
            "seq 1 400000",
            ".",
            30,
            None,
            true,
            &[],
            &policy,
            &noop,
        )
        .expect("seq runs");
        let path = out
            .lines()
            .find_map(|l| l.strip_prefix("stdout_truncated_to: "))
            .expect("overflow file path")
            .to_string();
        let full = std::fs::read_to_string(&path).expect("overflow file exists");
        let _ = std::fs::remove_file(&path);
        assert!(
            full.contains("output truncated at") && full.contains("NOT collected"),
            "legacy capture must say its 2 MiB cut happened; tail was {:?}",
            &full[full.len().saturating_sub(160)..]
        );
    }

    /// P2-58: a failed temp-file write was swallowed and the reply still named
    /// a `stdout_truncated_to` path that does not exist.
    #[test]
    fn p2_58_truncate_output_does_not_return_a_path_it_failed_to_write() {
        let _g = crate::test_support::lock_env();
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not_a_dir");
        std::fs::write(&blocker, b"x").unwrap();
        let prev = std::env::var_os("TMPDIR");
        // std::env::temp_dir() reads TMP, then TEMP, on Windows.
        let prev_tmp = std::env::var_os("TMP");
        std::env::set_var("TMPDIR", &blocker);
        std::env::set_var("TMP", &blocker);
        let big = "x\n".repeat(3000);
        let (summary, path) = truncate_output(&big);
        match prev {
            Some(v) => std::env::set_var("TMPDIR", v),
            None => std::env::remove_var("TMPDIR"),
        }
        match prev_tmp {
            Some(v) => std::env::set_var("TMP", v),
            None => std::env::remove_var("TMP"),
        }
        assert!(path.is_none(), "a failed write must not hand back a path: {path:?}");
        assert!(
            summary.contains("could NOT be saved"),
            "the failure must be stated: {summary}"
        );
    }
}
