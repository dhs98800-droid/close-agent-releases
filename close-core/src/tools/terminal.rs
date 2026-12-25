//! Six persistent terminal tools, mirroring reference packages/experimental/tool-terminal.
//!
//! Schemas and rendered text follow docs/tool-catalog.md (terminal_open,
//! terminal_send, terminal_read, terminal_signal, terminal_close,
//! terminal_list). Owner identity comes from the tool execution context.

use crate::terminal::{self, TerminalSignal, WaitReason};
use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};
use serde_json::Value;

fn current_owner() -> String {
    crate::tool_ctx::current_owner()
}

fn current_cwd() -> std::path::PathBuf {
    crate::tool_ctx::current_cwd()
}

fn required_str<'a>(args: &'a Value, key: &str, tool: &str) -> anyhow::Result<&'a str> {
    match args.get(key).and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => Ok(s),
        Some(_) => Err(anyhow::anyhow!(
            "{tool}: '{key}' must be a non-empty string"
        )),
        None => Err(anyhow::anyhow!("{tool}: missing required parameter '{key}'")),
    }
}

fn render_status(status: &terminal::TerminalStatus) -> String {
    match status {
        terminal::TerminalStatus::Running => "running".to_string(),
        terminal::TerminalStatus::Exited { exit_code, signal } => format!(
            "exited code={} signal={}",
            exit_code.map(|c| c.to_string()).unwrap_or_else(|| "null".to_string()),
            signal.clone().unwrap_or_else(|| "null".to_string())
        ),
    }
}

/// terminal_open
pub struct TerminalOpenTool;

impl Tool for TerminalOpenTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "terminal_open".into(),
            description: "Create a persistent, owner-isolated terminal session. It survives tool calls; use type \"shell\" for shell or REPL state.".into(),
            parameters: object_schema(
                vec!["type"],
                serde_json::json!({
                    "type": str_param("Registered terminal backend type, usually \"shell\"."),
                    "name": str_param("Optional owner-local display name such as \"main\" or \"gdb\"."),
                    "cwd": str_param("Initial working directory, relative to the Session current directory when not absolute.")
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let type_ = required_str(&args, "type", "terminal_open")?;
        let name = args.get("name").and_then(|v| v.as_str()).map(|s| s.to_string());
        let base_cwd = current_cwd();
        let cwd = match args.get("cwd").and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let p = std::path::Path::new(raw);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base_cwd.join(p)
                }
            }
            None => base_cwd,
        };
        let owner = current_owner();
        let spawned = terminal::manager()
            .spawn(&owner, type_, name.as_deref(), &cwd)
            .map_err(|e| anyhow::anyhow!("terminal_open: [{code}] {e}", code = e.code()))?;
        let label = match &spawned.snapshot.name {
            Some(n) => format!("{} ({n})", spawned.snapshot.session_id),
            None => spawned.snapshot.session_id.clone(),
        };
        let motd = if spawned.motd.trim().is_empty() {
            "(no startup output)".to_string()
        } else {
            spawned.motd.clone()
        };
        Ok(format!("started terminal session {label} [type: {}]\n{motd}", spawned.snapshot.type_))
    }
}

/// terminal_send
pub struct TerminalSendTool;

impl Tool for TerminalSendTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "terminal_send".into(),
            description: "Send text to a persistent terminal and wait for its response. By default submits Enter and waits for a prompt, idle, timeout, or exit; background mode returns a job id for job_output/job_kill.".into(),
            parameters: object_schema(
                vec!["sessionId", "text"],
                serde_json::json!({
                    "sessionId": str_param("Terminal session id returned by terminal_open or terminal_list."),
                    "text": str_param("UTF-8 text to write to the terminal."),
                    "submit": { "type": "boolean", "description": "Submit Enter after text (default true). Set false for control characters or incomplete REPL input." },
                    "run_in_background": { "type": "boolean", "description": "Return a job id immediately; collect with job_output or stop with job_kill." }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session_id = required_str(&args, "sessionId", "terminal_send")?;
        let text = args
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("terminal_send: missing required parameter 'text'"))?;
        let submit = args.get("submit").and_then(|v| v.as_bool()).unwrap_or(true);
        let background = args
            .get("run_in_background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let owner = current_owner();
        if background {
            let job_id = terminal::start_background_send(&owner, session_id, text, submit)
                .map_err(|e| anyhow::anyhow!("terminal_send: [{code}] {e}", code = e.code()))?;
            return Ok(format!("started background job {job_id}"));
        }
        let res = terminal::manager()
            .send(&owner, session_id, text, submit)
            .map_err(|e| anyhow::anyhow!("terminal_send: [{code}] {e}", code = e.code()))?;
        let output = if res.viewport.is_empty() {
            "(no new output)".to_string()
        } else {
            res.viewport.clone()
        };
        let status = render_status(&res.session_status);
        let mut out = format!(
            "{output}\n[wait: {}]\n[session: {status}]",
            res.wait_reason.as_str()
        );
        if res.truncated {
            out.push_str("\n[output truncated]");
        }
        Ok(out)
    }
}

/// terminal_read
pub struct TerminalReadTool;

impl Tool for TerminalReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "terminal_read".into(),
            description: "Read retained output from a persistent terminal. Returns a bounded page without sending input.".into(),
            parameters: object_schema(
                vec!["sessionId"],
                serde_json::json!({
                    "sessionId": str_param("Terminal session id."),
                    "offset": { "type": "integer", "description": "Newest-relative line offset (default 0)." },
                    "count": { "type": "integer", "description": "Requested line count (default 500; backend caps apply)." }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session_id = required_str(&args, "sessionId", "terminal_read")?;
        let offset = args.get("offset").and_then(|v| v.as_u64()).map(|n| n as usize);
        let count = args.get("count").and_then(|v| v.as_u64()).map(|n| n as usize);
        let owner = current_owner();
        let res = terminal::manager()
            .read(&owner, session_id, offset, count)
            .map_err(|e| anyhow::anyhow!("terminal_read: [{code}] {e}", code = e.code()))?;
        let body = if res.text.is_empty() {
            "(no retained output)"
        } else {
            &res.text
        };
        let mut out = format!(
            "{body}\n[lines: {}-{} of {}]",
            res.line_begin, res.line_end, res.total_lines
        );
        if res.truncated {
            out.push_str("\n[output truncated]");
        }
        Ok(out)
    }
}

/// terminal_signal
pub struct TerminalSignalTool;

impl Tool for TerminalSignalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "terminal_signal".into(),
            description: "Send an allowed signal (SIGINT, SIGTERM, SIGTSTP, SIGHUP) to a terminal's foreground group. SIGKILL is rejected; use terminal_close.".into(),
            parameters: object_schema(
                vec!["sessionId", "signal"],
                serde_json::json!({
                    "sessionId": str_param("Terminal session id."),
                    "signal": {
                        "type": "string",
                        "enum": ["SIGINT", "SIGTERM", "SIGKILL", "SIGTSTP", "SIGHUP"],
                        "description": "Signal to deliver. Shell-targeted SIGKILL is rejected; use terminal_close."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session_id = required_str(&args, "sessionId", "terminal_signal")?;
        let signal_raw = required_str(&args, "signal", "terminal_signal")?;
        let sig = TerminalSignal::parse(signal_raw).ok_or_else(|| {
            anyhow::anyhow!(
                "terminal_signal: unknown signal '{signal_raw}'; use SIGINT, SIGTERM, SIGKILL, SIGTSTP or SIGHUP"
            )
        })?;
        let owner = current_owner();
        let pgid = terminal::manager()
            .signal(&owner, session_id, sig)
            .map_err(|e| anyhow::anyhow!("terminal_signal: [{code}] {e}", code = e.code()))?;
        Ok(format!(
            "delivered {} to foreground process group {pgid}",
            sig.as_str()
        ))
    }
}

/// terminal_close
pub struct TerminalCloseTool;

impl Tool for TerminalCloseTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "terminal_close".into(),
            description: "Stop and close one persistent terminal. Waits until its process tree is gone.".into(),
            parameters: object_schema(
                vec!["sessionId"],
                serde_json::json!({ "sessionId": str_param("Terminal session id.") }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session_id = required_str(&args, "sessionId", "terminal_close")?;
        let owner = current_owner();
        let closed = terminal::manager()
            .close(&owner, session_id)
            .map_err(|e| anyhow::anyhow!("terminal_close: [{code}] {e}", code = e.code()))?;
        if closed {
            Ok(format!("closed terminal session {session_id}"))
        } else {
            Ok(format!("terminal session {session_id} was already closing"))
        }
    }
}

/// terminal_list
pub struct TerminalListTool;

impl Tool for TerminalListTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "terminal_list".into(),
            description: "List persistent terminal sessions owned by the current agent.".into(),
            parameters: object_schema(Vec::<&str>::new(), serde_json::json!({})),
        }
    }

    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let owner = current_owner();
        let sessions = terminal::manager().list(&owner);
        if sessions.is_empty() {
            return Ok("(no terminal sessions)".to_string());
        }
        let lines: Vec<String> = sessions
            .iter()
            .map(|s| {
                let name = s
                    .name
                    .as_ref()
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default();
                let pid = s
                    .pid
                    .map(|p| format!(" pid={p}"))
                    .unwrap_or_default();
                let control = s
                    .control
                    .as_ref()
                    .map(|c| format!(" control={c}"))
                    .unwrap_or_default();
                format!(
                    "{}{} [{}] {}{}{}",
                    s.session_id,
                    name,
                    s.type_,
                    render_status(&s.status),
                    pid,
                    control
                )
            })
            .collect();
        Ok(lines.join("\n"))
    }
}

/// Convenience for tests: the wait reason string used in output markers.
pub fn wait_reason_str(reason: WaitReason) -> &'static str {
    reason.as_str()
}
