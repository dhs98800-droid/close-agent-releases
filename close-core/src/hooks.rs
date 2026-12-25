//! Hooks: user-authored commands that observe or veto agent steps.
//!
//! Files: <config root>/hooks.json (user) and <workspace>/.close/hooks.json
//! (project, merged after the user file).
//!
//! Shape: {"hooks":[{"event":"pre_tool_use","matcher":"write_file|edit_file",
//! "command":"scripts/guard.sh","timeout_secs":5,"on_error":"block"}]}
//!
//! Contract:
//! - payload JSON goes to the hook stdin;
//! - exit 0 allows, exit 2 BLOCKS a pre_tool_use call, any other non-zero is an
//!   error and on_error decides block (default) or warn;
//! - stdout is captured: post_tool_use appends it to the tool result, prompt
//!   events inject it as context;
//! - every hook has a timeout and a hung hook is killed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    SessionStart,
    SessionEnd,
    PromptSubmit,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "pre_tool_use",
            Self::PostToolUse => "post_tool_use",
            Self::SessionStart => "session_start",
            Self::SessionEnd => "session_end",
            Self::PromptSubmit => "prompt_submit",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "pre_tool_use" | "pretooluse" => Some(Self::PreToolUse),
            "post_tool_use" | "posttooluse" => Some(Self::PostToolUse),
            "session_start" | "sessionstart" => Some(Self::SessionStart),
            "session_end" | "sessionend" => Some(Self::SessionEnd),
            "prompt_submit" | "promptsubmit" | "user_prompt_submit" => Some(Self::PromptSubmit),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct HookDef {
    pub event: String,
    #[serde(default)]
    pub matcher: String,
    pub command: String,
    #[serde(default)]
    pub timeout_secs: u64,
    #[serde(default)]
    pub on_error: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct HooksFile {
    #[serde(default)]
    hooks: Vec<HookDef>,
}

#[derive(Debug, Clone, Default)]
pub struct HookOutcome {
    pub blocked: bool,
    pub message: String,
    pub output: String,
    pub ran: usize,
    pub errors: Vec<String>,
}

impl HookOutcome {
    pub fn is_empty(&self) -> bool {
        self.ran == 0
    }
}

pub struct HookEngine {
    hooks: Vec<HookDef>,
    workspace: PathBuf,
    /// settings-json / hooks-json compatible command hooks loaded from their files.
    compat: Vec<crate::hooks_compat::CompatHook>,
}

impl HookEngine {
    pub fn load(workspace: &Path) -> Self {
        let mut hooks = Vec::new();
        let user = crate::paths::config_root().join("hooks.json");
        let project = workspace.join(".close").join("hooks.json");
        for file in [user, project] {
            // v3.0.6 (P1): a hooks file that EXISTS but cannot be read used to
            // be indistinguishable from one that is not there -- the veto simply
            // stopped existing, with nothing in the log. A missing file is still
            // silent (that is the normal case); anything else is reported.
            match std::fs::read_to_string(&file) {
                Ok(raw) => match Self::parse(&raw) {
                    Ok(mut list) => hooks.append(&mut list),
                    Err(e) => {
                        tracing::warn!(path = %file.display(), error = %e, "ignoring invalid hooks.json")
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(path = %file.display(), error = %e, "hooks.json exists but could not be read: its hooks are NOT active")
                }
            }
        }
        // v1.3.0: hooks bundled by an installed plugin manifest. They are
        // appended after the user/project files so a local file can still be
        // tuned without editing the plugin.
        for m in crate::plugin_manifest::installed() {
            hooks.extend(m.hooks.clone());
        }
        let compat = crate::hooks_compat::load_compat_hooks(workspace);
        Self { hooks, workspace: workspace.to_path_buf(), compat }
    }

    /// Parse a hooks.json document.
    ///
    /// v3.0.6 (P1): ONE unusable entry used to discard the WHOLE file, so a
    /// single typo in the third hook silently disabled the veto in the first —
    /// the guard was in the file, listed in the docs, and never ran again.
    /// Entries are now read one by one: a broken entry is reported and skipped,
    /// the rest still apply. If NOTHING survives, the whole document is an error
    /// (with every reason), so the caller still says the hooks are dead instead
    /// of pretending they loaded.
    pub fn parse(raw: &str) -> Result<Vec<HookDef>, String> {
        let (hooks, skipped) = Self::parse_entries(raw)?;
        if hooks.is_empty() && !skipped.is_empty() {
            return Err(skipped.join("; "));
        }
        if !skipped.is_empty() {
            tracing::warn!(
                skipped = skipped.len(),
                reasons = %skipped.join("; "),
                "hooks: unreadable entries were skipped, the remaining hooks still apply"
            );
        }
        Ok(hooks)
    }

    /// The per-entry half of [`Self::parse`]: the hooks that are usable, and one
    /// sentence per entry that is not.
    pub fn parse_entries(raw: &str) -> Result<(Vec<HookDef>, Vec<String>), String> {
        let value: serde_json::Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
        // P2-48: a hooks.json with a misspelled/missing top-level "hooks" key
        // (or a root that is not an object at all) used to parse as "zero
        // hooks" with no message — the whole pre_tool_use veto silently vanished
        // while the app reported nothing. It is a malformed document and must
        // be named as one so HookEngine::load logs it. An explicit empty array
        // ({"hooks": []}) stays a valid "no hooks" document.
        let Some(list) = value.get("hooks") else {
            return Err(if value.is_object() {
                "hooks.json has no top-level \"hooks\" array; no hook in this file is active (expected {\"hooks\": [...]})".to_string()
            } else {
                "hooks.json must be a JSON object with a top-level \"hooks\" array; no hook in this file is active".to_string()
            });
        };
        let Some(items) = list.as_array() else {
            return Err("\"hooks\" must be an array".to_string());
        };
        let mut hooks = Vec::new();
        let mut skipped = Vec::new();
        for (index, item) in items.iter().enumerate() {
            // A wrong TYPE in one entry is as local as a wrong event name: read
            // each entry on its own so a string where a number belongs cannot
            // take the file down.
            let h: HookDef = match serde_json::from_value(item.clone()) {
                Ok(h) => h,
                Err(e) => {
                    skipped.push(format!("hook #{index} is not readable: {e}"));
                    continue;
                }
            };
            if HookEvent::parse(&h.event).is_none() {
                skipped.push(format!("unknown hook event {:?} in hook #{index}", h.event));
                continue;
            }
            if h.command.trim().is_empty() {
                skipped.push(format!("a hook has an empty command (hook #{index})"));
                continue;
            }
            hooks.push(h);
        }
        Ok((hooks, skipped))
    }

    pub fn len(&self) -> usize {
        self.hooks.len() + self.compat.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty() && self.compat.is_empty()
    }

    /// The compatible (settings-json / hooks-json) hooks this engine loaded.
    pub fn compat_hooks(&self) -> &[crate::hooks_compat::CompatHook] {
        &self.compat
    }

    pub fn run(&self, event: HookEvent, tool: &str, payload: &serde_json::Value) -> HookOutcome {
        let mut out = HookOutcome::default();
        for h in &self.hooks {
            let Some(ev) = HookEvent::parse(&h.event) else { continue };
            if ev != event {
                continue;
            }
            if matches!(event, HookEvent::PreToolUse | HookEvent::PostToolUse)
                && !matcher_hits(&h.matcher, tool)
            {
                continue;
            }
            out.ran += 1;
            match self.exec(h, payload) {
                Ok(run) => {
                    if !run.stdout.trim().is_empty() {
                        if !out.output.is_empty() {
                            out.output.push('\n');
                        }
                        out.output.push_str(run.stdout.trim());
                    }
                    if run.code == Some(2) && event == HookEvent::PreToolUse {
                        out.blocked = true;
                        out.message = if run.stderr.trim().is_empty() {
                            format!("a pre_tool_use hook vetoed {tool}")
                        } else {
                            run.stderr.trim().to_string()
                        };
                    } else if run.code != Some(0) {
                        let why = format!(
                            "hook for {} exited {}: {}",
                            event.as_str(),
                            run.code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()),
                            run.stderr.trim()
                        );
                        out.errors.push(why.clone());
                        if !h.on_error.trim().eq_ignore_ascii_case("warn") {
                            if event == HookEvent::PreToolUse {
                                out.blocked = true;
                                out.message = why;
                            }
                        }
                    }
                }
                Err(e) => {
                    let why = format!("hook for {} failed: {e}", event.as_str());
                    out.errors.push(why.clone());
                    if !h.on_error.trim().eq_ignore_ascii_case("warn") {
                        if event == HookEvent::PreToolUse {
                            out.blocked = true;
                            out.message = why;
                        }
                    }
                }
            }
            if out.blocked {
                break;
            }
        }
        if !self.compat.is_empty() && !out.blocked {
            let (event_name, subject) = match event {
                HookEvent::SessionStart => ("SessionStart", ""),
                HookEvent::PromptSubmit => ("UserPromptSubmit", ""),
                HookEvent::PreToolUse => ("PreToolUse", tool),
                HookEvent::PostToolUse => ("PostToolUse", tool),
                HookEvent::SessionEnd => ("Stop", ""),
            };
            let get_str = |key: &str| -> String {
                payload.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
            };
            let ctx = crate::hooks_compat::PayloadContext {
                session_id: get_str("session_id"),
                cwd: if get_str("cwd").is_empty() {
                    self.workspace.display().to_string()
                } else {
                    get_str("cwd")
                },
                project_dir: self.workspace.display().to_string(),
                model: get_str("model"),
                turn_id: get_str("task_id"),
                prompt: payload
                    .get("task")
                    .or_else(|| payload.get("prompt"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                source: if get_str("source").is_empty() { "user".into() } else { get_str("source") },
                tool_name: if tool.is_empty() { get_str("tool") } else { tool.to_string() },
                tool_input: payload
                    .get("args")
                    .or_else(|| payload.get("tool_input"))
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({})),
                tool_use_id: get_str("call_id"),
                tool_response: get_str("result"),
                agent_id: get_str("agent_id"),
            };
            let merged = crate::hooks_compat::run_point(&self.compat, event_name, subject, &ctx, &self.workspace, None);
            out.ran += merged.ran;
            out.errors.extend(merged.errors.iter().cloned());
            for line in &merged.additional_context {
                if !out.output.is_empty() {
                    out.output.push('\n');
                }
                out.output.push_str(line);
            }
            if merged.is_deny() {
                out.blocked = true;
                out.message = merged.reason.unwrap_or_else(|| format!("blocked by {event_name} hook"));
            }
        }
        out
    }

    fn exec(&self, h: &HookDef, payload: &serde_json::Value) -> Result<HookRun, String> {
        let timeout = hook_timeout(h.timeout_secs);
        // v1.3.4: the shell is per-platform. A hard-coded `sh` made every hook
        // fail on Windows (no sh on PATH), and the neutrality audit flagged it.
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(&h.command);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.arg("-c").arg(&h.command);
            c
        };
        // v3.0 R8-H4: a hook is user-configured code; it must not inherit the
        // provider key.
        crate::util::scrub_secret_env(&mut cmd);
        // P2-49: put the hook shell in its own process group so a timeout can
        // kill the WHOLE tree. Killing only the direct `sh` left every
        // grandchild (`sleep 60`, a watcher, a test runner) running and holding
        // the inherited stdout/stderr pipes open.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .current_dir(&self.workspace)
            .env("CLOSE_HOOK_EVENT", h.event.as_str())
            .env("CLOSE_WORKSPACE", self.workspace.display().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not start: {e}"))?;
        // v3.0.6 (P1): three "works in a terminal, hangs in the engine" defects
        // lived here, all of them in the plumbing rather than the policy.
        //
        // 1. The payload was written to stdin SYNCHRONOUSLY, BEFORE the clock
        //    started. A hook that never reads stdin (most of them: they read the
        //    environment or a file) stopped at the pipe buffer, and because the
        //    deadline had not begun, it blocked FOREVER -- no timeout, no kill.
        // 2. stdout/stderr were only read after the child exited, so a hook that
        //    printed more than a pipe buffer blocked on its own output and was
        //    then killed and reported as "timed out", with the output lost.
        // 3. See hook_timeout: an unset timeout was clamped to one second.
        //
        // Now the writer is its own thread, both pipes are drained by reader
        // threads, and the watchdog below still owns the deadline.
        let started = Instant::now();
        let bytes = payload.to_string().into_bytes();
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                // A hook may exit without reading a byte; the resulting EPIPE is
                // not an error. Dropping stdin closes the pipe, which is exactly
                // the EOF a hook that reads to the end is waiting for.
                let _ = stdin.write_all(&bytes);
            });
        }
        let (out_tx, out_rx) = std::sync::mpsc::channel();
        let (err_tx, err_rx) = std::sync::mpsc::channel();
        match child.stdout.take() {
            Some(pipe) => {
                std::thread::spawn(move || {
                    let _ = out_tx.send(read_pipe(pipe));
                });
            }
            None => {
                let _ = out_tx.send(Vec::new());
            }
        }
        match child.stderr.take() {
            Some(pipe) => {
                std::thread::spawn(move || {
                    let _ = err_tx.send(read_pipe(pipe));
                });
            }
            None => {
                let _ = err_tx.send(Vec::new());
            }
        }
        let mut timed_out = false;
        let mut status: Option<std::process::ExitStatus> = None;
        loop {
            match child.try_wait() {
                Ok(Some(s)) => {
                    status = Some(s);
                    break;
                }
                Ok(None) => {
                    if started.elapsed() > timeout {
                        kill_hook_tree(&mut child);
                        timed_out = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(e) => {
                    // P2-49: a failed wait used to return without killing the
                    // child, leaving the hook (and its tree) alive.
                    kill_hook_tree(&mut child);
                    return Err(format!("wait failed: {e}"));
                }
            }
        }
        // The pipes reach EOF when the child (and anything that inherited them)
        // exits. The receive is bounded anyway: a leaked grandchild holding a
        // pipe must not hang the turn, which is the whole point of a timeout.
        let stdout = out_rx
            .recv_timeout(Duration::from_millis(1_000))
            .unwrap_or_default();
        let stderr = err_rx
            .recv_timeout(Duration::from_millis(1_000))
            .unwrap_or_default();
        if timed_out {
            let said = String::from_utf8_lossy(&stderr);
            let said = said.trim();
            return Err(if said.is_empty() {
                format!("timed out after {}s", timeout.as_secs())
            } else {
                format!("timed out after {}s: {said}", timeout.as_secs())
            });
        }
        Ok(HookRun {
            code: status.and_then(|s| s.code()),
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
        })
    }
}

struct HookRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// How long a hook may run.
pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 10;
/// The longest a hook may ask for.
pub const MAX_HOOK_TIMEOUT_SECS: u64 = 120;

/// The timeout a hook actually gets.
///
/// v3.0.6 (P1): the expression used to be `timeout_secs.clamp(1, 120)` applied
/// unconditionally, so an UNSET timeout (0, the normal case -- the docs make it
/// optional) silently became ONE second. Any hook with real work in it was then
/// killed mid-run and reported as a failure: a veto that silently stopped
/// vetoing, and a post_tool_use hook that lost its output.
///
/// Unset now means DEFAULT_HOOK_TIMEOUT_SECS. An explicit value is honoured
/// inside [1, MAX]: a user who writes 1 really does want one second, and one who
/// writes 600 gets the documented ceiling instead of a hung turn.
fn hook_timeout(secs: u64) -> Duration {
    let secs = if secs == 0 {
        DEFAULT_HOOK_TIMEOUT_SECS
    } else {
        secs.clamp(1, MAX_HOOK_TIMEOUT_SECS)
    };
    Duration::from_secs(secs)
}

/// Kill a hook's whole process tree and reap the direct child.
///
/// Unix: the hook shell was started with `process_group(0)`, so its pid is the
/// process-group id; signalling `-pid` reaches every descendant. Windows: the
/// hook is `cmd /C`, whose children are killed by `taskkill /T /F`.
fn kill_hook_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SIGKILL is 9 on every Unix close-code uses.
        let pgid = child.id() as i32;
        if pgid > 0 {
            unsafe {
                kill(-pgid, 9);
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Read a child pipe to EOF, however much is there.
///
/// v3.0.6 (P1): this runs on its own thread so the child never blocks on a full
/// pipe, and so the watchdog above stays the only deadline.
fn read_pipe(mut pipe: impl std::io::Read) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
    buf
}

fn matcher_hits(matcher: &str, tool: &str) -> bool {
    let m = matcher.trim();
    if m.is_empty() || m == "*" {
        return true;
    }
    m.split([',', '|'])
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .any(|p| match p.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => tool == p,
        })
}


impl HookEngine {
    /// Build an engine from explicit definitions (tests, and the extension
    /// loader which composes hooks from a manifest).
    pub fn from_defs(workspace: impl Into<PathBuf>, defs: Vec<HookDef>) -> Self {
        Self { hooks: defs, workspace: workspace.into(), compat: Vec::new() }
    }

    /// Attach compatible hooks explicitly (tests, plugin manifests).
    pub fn with_compat_hooks(mut self, compat: Vec<crate::hooks_compat::CompatHook>) -> Self {
        self.compat = compat;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defs(json: &str) -> Vec<HookDef> {
        HookEngine::parse(json).expect("valid hooks")
    }

    fn ws(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "close_hooks_{tag}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn unknown_events_are_rejected_not_silently_ignored() {
        let e = HookEngine::parse(r#"{"hooks":[{"event":"before_tool","command":"true"}]}"#);
        assert!(e.unwrap_err().contains("unknown hook event"));
        let e = HookEngine::parse(r#"{"hooks":[{"event":"pre_tool_use","command":"  "}]}"#);
        assert!(e.unwrap_err().contains("empty command"));
    }

    #[test]
    fn matcher_selects_tools_and_supports_prefixes() {
        assert!(matcher_hits("", "write_file"));
        assert!(matcher_hits("*", "anything"));
        assert!(matcher_hits("write_file|edit_file", "edit_file"));
        assert!(!matcher_hits("write_file", "read_file"));
        assert!(matcher_hits("git_*", "git_status"));
        assert!(!matcher_hits("git_*", "read_file"));
    }

    #[cfg(unix)]
    #[test]
    fn exit_2_vetoes_a_pre_tool_call_and_explains_why() {
        let d = ws("block");
        let e = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"pre_tool_use","matcher":"write_file","command":"echo no writes here >&2; exit 2"}]}"#),
        );
        let out = e.run(HookEvent::PreToolUse, "write_file", &serde_json::json!({"path":"a"}));
        assert!(out.blocked);
        assert!(out.message.contains("no writes here"), "{}", out.message);

        // a different tool is not matched at all
        let out = e.run(HookEvent::PreToolUse, "read_file", &serde_json::json!({}));
        assert!(!out.blocked && out.ran == 0);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn other_failures_follow_on_error() {
        let d = ws("warn");
        let warn = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"pre_tool_use","command":"exit 7","on_error":"warn"}]}"#),
        );
        let out = warn.run(HookEvent::PreToolUse, "x", &serde_json::json!({}));
        assert!(!out.blocked, "on_error=warn must not block");
        assert_eq!(out.errors.len(), 1);

        let block = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"pre_tool_use","command":"exit 7"}]}"#),
        );
        assert!(block.run(HookEvent::PreToolUse, "x", &serde_json::json!({})).blocked);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn stdout_is_captured_for_context() {
        let d = ws("ctx");
        let e = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"prompt_submit","command":"echo project-uses-tabs"}]}"#),
        );
        let out = e.run(HookEvent::PromptSubmit, "", &serde_json::json!({"task":"x"}));
        assert!(!out.blocked);
        assert_eq!(out.output, "project-uses-tabs");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_hung_hook_is_killed_at_its_timeout() {
        let d = ws("timeout");
        let e = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"pre_tool_use","command":"sleep 5","timeout_secs":1,"on_error":"warn"}]}"#),
        );
        let started = std::time::Instant::now();
        let out = e.run(HookEvent::PreToolUse, "x", &serde_json::json!({}));
        assert!(started.elapsed().as_secs() < 4, "the hook must be killed, not awaited");
        assert!(!out.blocked);
        assert!(out.errors[0].contains("timed out"), "{:?}", out.errors);
        std::fs::remove_dir_all(&d).ok();
    }    // ---- v3.0.6 P1: the four pipe/timeout/parse defects --------------------

    /// A hook that never reads stdin must not block the engine. The payload is
    /// deliberately far larger than a pipe buffer.
    #[test]
    fn a_hook_that_ignores_stdin_does_not_block_on_the_write() {
        let d = ws("stdin");
        let e = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"prompt_submit","command":"true","timeout_secs":5}]}"#),
        );
        let payload = serde_json::json!({ "task": "x".repeat(1_000_000) });
        let started = std::time::Instant::now();
        let out = e.run(HookEvent::PromptSubmit, "", &payload);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "the payload write must not hold the engine: {:?}",
            started.elapsed()
        );
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.ran, 1);
        std::fs::remove_dir_all(&d).ok();
    }

    /// A hook that prints more than a pipe buffer must not be killed as
    /// "timed out", and its output must arrive.
    #[cfg(unix)]
    #[test]
    fn a_chatty_hook_is_drained_not_killed() {
        let d = ws("drain");
        let e = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"prompt_submit","command":"i=0; while [ $i -lt 6000 ]; do echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa; i=$((i+1)); done","timeout_secs":30}]}"#),
        );
        let out = e.run(HookEvent::PromptSubmit, "", &serde_json::json!({}));
        assert!(
            out.errors.is_empty(),
            "a hook that prints a lot must not be reported as broken: {:?}",
            out.errors
        );
        assert!(
            out.output.len() > 200_000,
            "the whole output must be captured, got {} bytes",
            out.output.len()
        );
        std::fs::remove_dir_all(&d).ok();
    }

    /// An unset timeout is the documented default, not one second.
    #[test]
    fn an_unset_timeout_is_the_documented_default() {
        assert_eq!(
            hook_timeout(0),
            Duration::from_secs(DEFAULT_HOOK_TIMEOUT_SECS),
            "unset must mean the default, never one second"
        );
        assert_eq!(hook_timeout(1), Duration::from_secs(1), "an explicit 1 is honoured");
        assert_eq!(
            hook_timeout(600),
            Duration::from_secs(MAX_HOOK_TIMEOUT_SECS),
            "an over-large value is capped at the documented ceiling"
        );
    }

    /// A hook that takes 1.2s with NO timeout_secs must finish: before the fix it
    /// was killed at 1s.
    #[cfg(unix)]
    #[test]
    fn a_default_hook_may_run_longer_than_one_second() {
        let d = ws("default-timeout");
        let e = HookEngine::from_defs(
            d.clone(),
            defs(r#"{"hooks":[{"event":"prompt_submit","command":"sleep 1.2; echo done"}]}"#),
        );
        let out = e.run(HookEvent::PromptSubmit, "", &serde_json::json!({}));
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.output, "done");
        std::fs::remove_dir_all(&d).ok();
    }

    /// One broken entry must not disable the veto in the others.
    #[test]
    fn one_bad_entry_does_not_disable_the_rest() {
        let raw = r#"{"hooks":[
            {"event":"pre_tool_use","command":"exit 2"},
            {"event":"before_tool","command":"exit 2"},
            {"event":"pre_tool_use","command":"  "},
            {"event":"post_tool_use","command":"echo after"}
        ]}"#;
        let hooks = HookEngine::parse(raw).expect("the good entries must survive");
        assert_eq!(hooks.len(), 2, "two entries are usable: {hooks:?}");
        assert_eq!(hooks[0].event, "pre_tool_use");
        assert_eq!(hooks[1].event, "post_tool_use");

        // A wrong TYPE in one entry is equally local.
        let typed = r#"{"hooks":[
            {"event":"pre_tool_use","command":"exit 2"},
            {"event":"pre_tool_use","command":"true","timeout_secs":"soon"}
        ]}"#;
        let hooks = HookEngine::parse(typed).expect("a type error is one entry");
        assert_eq!(hooks.len(), 1);
    }

    /// ...and the surviving veto still vetoes: the fix is about parsing, not
    /// about weakening the guard.
    #[cfg(unix)]
    #[test]
    fn the_surviving_veto_still_blocks() {
        let d = ws("survivor");
        let hooks = HookEngine::parse(
            r#"{"hooks":[
                {"event":"before_tool","command":"exit 2"},
                {"event":"pre_tool_use","matcher":"write_file","command":"echo still guarded >&2; exit 2"}
            ]}"#,
        )
        .expect("parse");
        let e = HookEngine::from_defs(d.clone(), hooks);
        let out = e.run(HookEvent::PreToolUse, "write_file", &serde_json::json!({}));
        assert!(out.blocked, "the readable veto must still fire");
        assert!(out.message.contains("still guarded"), "{}", out.message);
        std::fs::remove_dir_all(&d).ok();
    }
}


#[cfg(test)]
mod p2b_p2_tests {
    use super::*;
    use std::process::Stdio;

    fn hook_ws(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "close_hooks_p2_{tag}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// P2-48: a hooks.json missing (or misspelling) the top-level "hooks" key,
    /// or whose root is not an object, silently parsed as zero hooks - the
    /// whole veto vanished with no warning. It is a malformed document.
    #[test]
    fn p2_48_missing_hooks_key_is_a_named_error() {
        for bad in ["{}", "[]", "[1, 2]", r#"{"hook": []}"#] {
            let err = HookEngine::parse(bad).expect_err("a document without a hooks array must be rejected");
            assert!(err.contains("hooks"), "the error must name the missing hooks array ({bad}): {err}");
        }
        // An explicit empty array is still a valid "no hooks" document.
        assert_eq!(HookEngine::parse(r#"{"hooks": []}"#).expect("valid empty").len(), 0);
    }

    /// P2-49: on timeout only the direct sh child was killed; its grandchildren
    /// (the hook shell backgrounds work) survived. The hook now runs in its own
    /// process group and the whole group is killed.
    #[cfg(unix)]
    #[test]
    fn p2_49_timeout_kills_the_hooks_grandchildren() {
        let d = hook_ws("tree");
        let pid_file = d.join("child.pid");
        let cmd = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let json = serde_json::json!({
            "hooks": [{ "event": "prompt_submit", "command": cmd, "timeout_secs": 1 }]
        })
        .to_string();
        let defs = HookEngine::parse(&json).expect("parse hook");
        let engine = HookEngine::from_defs(d.clone(), defs);
        let out = engine.run(HookEvent::PromptSubmit, "", &serde_json::json!({}));
        assert!(
            out.errors.iter().any(|m| m.contains("timed out")),
            "the hook must time out: {:?}",
            out.errors
        );
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("the hook wrote its child pid")
            .trim()
            .parse()
            .expect("pid");
        // Give the kernel a moment to apply the SIGKILL before probing.
        let mut alive = true;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(25));
            alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                break;
            }
        }
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(&d);
        assert!(!alive, "the hook grandchild (sleep {pid}) survived the timeout");
    }
}
