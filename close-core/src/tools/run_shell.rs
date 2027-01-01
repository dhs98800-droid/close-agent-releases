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

/// The POSIX shell used for model-issued commands.
///
/// Linux's /bin/sh is dash, which has no brace expansion, \[\[ ]], arrays or
/// process substitution. A model that writes `mkdir -p a/{b,c}` (bash/zsh
/// syntax it uses everywhere) got a literal directory named `{b,c}` on Linux
/// while the same command worked on macOS. Prefer bash when it exists, fall
/// back to sh: platform-neutral runtime detection, no compile-time OS branch
/// beyond unix `exists()`.
pub(crate) fn posix_shell() -> &'static str {
    #[cfg(unix)]
    {
        if std::path::Path::new("/bin/bash").exists()
            || std::path::Path::new("/usr/bin/bash").exists()
            || std::path::Path::new("/usr/local/bin/bash").exists()
        {
            return "bash";
        }
    }
    "sh"
}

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
            description: "Run a shell command in a working directory and return exit code and output. Use for builds, tests, scripts, and git. Not for reading or editing files (use file tools). Returns exit code, stdout, and stderr; a timeout kills the process tree and fails the call."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["command"],
                serde_json::json!({
                    "command": { "type": "string", "description": "Shell command to run (e.g. \"npm test\" or \"python -m pytest -q\")" },
                    "dir": { "type": "string", "description": "Working directory (default: current)" },
                    "timeout": { "type": "integer", "description": "Timeout seconds (default from config, capped by max_tool_timeout_secs)." },
                    "stdin": { "type": "string", "description": "Optional text piped to the command's stdin" },
                    "env": { "type": "object", "description": "Optional environment variables for this command, e.g. {\"NODE_ENV\":\"test\"}" },
                    "sandbox_permissions": { "type": "string", "enum": ["workspace-write", "danger-full-access"], "description": "One-shot wider sandbox to retry a sandbox-denied command; requires justification." },
                    "justification": { "type": "string", "description": "One-sentence reason for the user approval prompt." }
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
        risk_explanation: crate::safety::risk_explanation("sandbox_escalation").to_string(),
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

/// Per-channel output limit of unified_exec. Much larger than the tool-level
/// 2000-line / 50KB truncation: the former is a hard "do not eat all memory"
/// bound, the latter is the display truncation policy (see [truncate_output]).
/// Headroom also keeps incremental progress pushes from hitting a reordered
/// buffer on normal commands.
const UNIFIED_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Dispatch point: unix uses [crate::unified_exec] (handle-based execution, timeout
/// carried by [crate::unified_exec::ExecRequest::timeout_ms]); non-unix has no
/// process_group / kill(-pgid) semantics and falls back to the previous
/// implementation (paired guards on the same-named function below).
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
    // Background jobs need to hand the live stdin pipe to process_registry for
    // bg_append writes, while unified_exec takes the stdin pipe into its own writer
    // thread at start. This private path keeps the old implementation; external
    // behavior is unchanged and normal tool calls are unaffected.
    if pipe_stdin {
        return run_shell_command_legacy(command, dir, timeout_secs, stdin_text, pipe_stdin, env, policy, on_progress);
    }
    run_shell_unified(command, dir, timeout_secs, stdin_text, env, policy, on_progress)
}

/// Non-unix: fall back to the original implementation (the other half of the platform branch).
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

/// Unix main path: one call goes through the unified executor.
///
/// Three key differences from the old implementation:
/// 1. Timeout is decided by `ExecRequest::timeout_ms` ([crate::unified_exec::poll]
///    returns [crate::unified_exec::Poll::TimedOut]); at the deadline
///    [crate::unified_exec::kill] kills the whole process group and returns
///    **explicit timeout text** rather than a generic error.
/// 2. Output lands in the bounded unified_exec buffers first, then goes through
///    [truncate_output] for tool-level truncation -- both limits hold, so output
///    never grows without bound.
/// 3. Sandbox policy still applies at construction: [crate::sandbox::command]
///    bakes allowlist / script screening / env cleanup into the Command, then
///    [crate::unified_exec::start_prepared] spawns and pumps the output.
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

    let builder = match crate::sandbox::command(policy, posix_shell(), &["-c".to_string(), command.to_string()]) {
        Ok(c) => c,
        Err(e) => {
            // Same as the old path: policy can refuse before any process starts,
            // the reason must be readable and carry a "do not retry" hint.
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
        // 0 seconds meant "time out on the first poll" in the old implementation;
        // here a 1-second floor applies, because timeout_ms = 0 in unified_exec
        // means "no timeout" (which would never time out).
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
                // Timeout is a normal tool-level result, not an error: give the
                // model explicit timeout text plus a raise hint, word-for-word as before.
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

/// Progress cursor: unified_exec buffers are readable at any time; push only the
/// newly appeared delta to on_progress, keeping the chunked streaming behavior.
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
            // After truncation the text is "head + marker + tail", the prefix is
            // no longer stable and delta semantics break; stop pushing, and the
            // final result is still provided in full by assemble_result.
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

/// Assemble the exit code and both output streams into the tool result text
/// (shared by the old implementation and the unified executor; format unchanged).
///
/// Output goes through [truncate_output] first (2000 lines / 50KB); when too
/// large it is written to a temp file whose path is named in the result, the
/// same truncation policy as before.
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

/// The pre-change implementation, kept for two uses: the only path on non-unix
/// platforms, and unix background jobs that hand the live stdin pipe to
/// process_registry (`_bg_pipe_stdin`).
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

    // Windows: cmd /C <command>; POSIX: bash -c when bash is installed
    // (brace expansion, [[ ]], arrays), otherwise sh -c.
    let (shell, flag): (&str, &str) = if cfg!(windows) {
        ("cmd.exe", "/C")
    } else {
        (posix_shell(), "-c")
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

    // -- unified executor wiring (unix: run_shell -> unified_exec ----------
    //
    // These cases all go run_shell_command -> run_shell_command_full -> the
    // handle-based unified_exec path (pipe_stdin = false). cfg(unix) is here
    // because script syntax and the unified executor only make sense on unix;
    // the non-unix legacy implementation is covered by the unguarded cases above.

    #[cfg(unix)]
    fn run_via_unified(cmd: &str, timeout_secs: u32) -> anyhow::Result<ToolOutput> {
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        run_shell_command(cmd, ".", timeout_secs, &noop)
    }

    /// Successful command: exit code and output text format are word-for-word as before.
    #[cfg(unix)]
    #[test]
    fn unified_path_matches_previous_output_format() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("echo hello_unified", 30).unwrap();
        assert_eq!(out, "exit_code=0\nstdout:\nhello_unified", "got: {out}");
    }

    /// Non-zero exit: stdout is still captured and the exit code is reported faithfully.
    #[cfg(unix)]
    #[test]
    fn unified_path_keeps_stdout_on_nonzero_exit() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("echo before_fail; exit 7", 30).unwrap();
        assert!(out.contains("exit_code=7"), "got: {out}");
        assert!(out.contains("before_fail"), "got: {out}");
    }

    /// Timeout: decided by ExecRequest::timeout_ms, returns explicit timeout text
    /// (not a generic error) and really stops on time (process group killed).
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

    /// Large output: still goes through truncate_output (2000 lines / 50KB) and never grows unbounded.
    #[cfg(unix)]
    #[test]
    fn unified_path_truncates_large_output() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("seq 1 5000", 30).unwrap();
        assert!(out.contains("exit_code=0"), "got: {out}");
        assert!(out.contains("... (truncated"), "got: {out}");
        assert!(out.contains("stdout_truncated_to:"), "got: {out}");
        // The summary keeps the first 200 lines; the last line must not appear in the result body.
        assert!(!out.contains("\n5000\n"), "got: {out}");
    }

    /// Unicode: multibyte characters are never split across read buffer boundaries.
    #[cfg(unix)]
    #[test]
    fn unified_path_preserves_unicode_output() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let out = run_via_unified("echo 'hello \u{4e2d}\u{6587} \u{1f389}'", 30).unwrap();
        assert!(out.contains("\u{4e2d}\u{6587}"), "got: {out}");
        assert!(out.contains("🎉"), "got: {out}");
        assert!(out.contains("exit_code=0"), "got: {out}");
    }

    /// Missing command: the basename is allowed but the path does not exist, so it
    /// passes screening and the shell execs it -- exit 127 plus readable stderr,
    /// never a panic or empty output.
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

    /// Program not in the policy allowlist: either a readable refusal or, in danger
    /// mode, exit 127; both are readable errors, never a panic or hang.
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
        std::env::set_var("TMPDIR", &blocker);
        let big = "x\n".repeat(3000);
        let (summary, path) = truncate_output(&big);
        match prev {
            Some(v) => std::env::set_var("TMPDIR", v),
            None => std::env::remove_var("TMPDIR"),
        }
        assert!(path.is_none(), "a failed write must not hand back a path: {path:?}");
        assert!(
            summary.contains("could NOT be saved"),
            "the failure must be stated: {summary}"
        );
    }
}
