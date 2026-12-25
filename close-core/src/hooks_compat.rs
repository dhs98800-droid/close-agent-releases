//! Settings-JSON and hooks-JSON compatible hook bridges.
//!
//! The settings-json dialect supports SessionStart,
//! UserPromptSubmit, PreToolUse, PostToolUse, Stop, SubagentStart/Stop with
//! command hooks, project/plugin substitution, HOOK_PROJECT_DIR, trailing
//! newline stdin and matcher validation. The hooks-json dialect supports five
//! events, async hooks skipped, timeout/timeoutSec, no substitution, no trailing
//! newline, plain stdout context on SessionStart/UserPromptSubmit. Exit 2 and
//! JSON decision deny/block; most-restrictive merge; deny short-circuits.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

/// Default per-hook timeout in ms (compatible hooks default: 600000).
pub const DEFAULT_COMPAT_TIMEOUT_MS: u64 = 600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    SettingsJson,
    HooksJson,
}

impl Dialect {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SettingsJson => "settings-json",
            Self::HooksJson => "hooks-json",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatHook {
    pub dialect: Dialect,
    pub event: String,
    pub matcher: Option<String>,
    pub command: String,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedHook {
    pub event: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct SubstitutionVars {
    pub plugin_root: Option<String>,
    pub project_dir: Option<String>,
}

pub const SETTINGS_EVENTS: [&str; 7] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "SubagentStart",
    "SubagentStop",
];

pub const HOOKS_EVENTS: [&str; 5] = [
    "PreToolUse",
    "PostToolUse",
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
];

fn as_object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn substitute_command(command: &str, vars: &SubstitutionVars) -> String {
    let mut out = command.to_string();
    if let Some(root) = &vars.plugin_root {
        out = out.replace(concat!("$", "{HOOK_PLUGIN_ROOT}"), root);
    }
    if let Some(dir) = &vars.project_dir {
        out = out.replace(concat!("$", "{HOOK_PROJECT_DIR}"), dir);
    }
    out
}

pub fn matcher_diagnostic(matcher: Option<&str>, dialect: &str) -> Option<String> {
    let m = matcher?;
    if m.is_empty() {
        return None;
    }
    match regex::Regex::new(m) {
        Ok(_) => None,
        Err(e) => Some(format!("invalid {dialect} matcher regex {m:?}: {e}")),
    }
}

pub fn parse_settings_json_config(
    raw: &Value,
    vars: &SubstitutionVars,
) -> Result<(Vec<CompatHook>, Vec<SkippedHook>), String> {
    let hooks_map = as_object(raw)
        .and_then(|root| root.get("hooks").and_then(as_object).or_else(|| Some(root)));
    let Some(hooks_map) = hooks_map else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut hooks = Vec::new();
    let mut skipped = Vec::new();
    for event in SETTINGS_EVENTS {
        let Some(raw_groups) = hooks_map.get(event).and_then(Value::as_array) else { continue };
        for raw_group in raw_groups {
            let Some(group) = as_object(raw_group) else { continue };
            let Some(group_hooks) = group.get("hooks").and_then(Value::as_array) else { continue };
            let mut commands: Vec<(String, Option<u64>)> = Vec::new();
            for raw_hook in group_hooks {
                let Some(hook) = as_object(raw_hook) else { continue };
                let kind = hook.get("type").and_then(Value::as_str).unwrap_or("command");
                if kind != "command" {
                    skipped.push(SkippedHook { event: event.into(), reason: format!("unsupported {kind:?} hook") });
                    continue;
                }
                let Some(command) = hook.get("command").and_then(Value::as_str) else { continue };
                let timeout_ms = hook.get("timeout").and_then(Value::as_f64).filter(|t| *t > 0.0).map(|t| t as u64);
                commands.push((substitute_command(command, vars), timeout_ms));
            }
            if commands.is_empty() {
                continue;
            }
            let matcher = if event == "UserPromptSubmit" || event == "Stop" {
                None
            } else {
                group.get("matcher").and_then(Value::as_str).map(str::to_string)
            };
            if let Some(diag) = matcher_diagnostic(matcher.as_deref(), "settings-json") {
                return Err(format!("{diag} on event {event:?}"));
            }
            for (command, timeout_ms) in commands {
                hooks.push(CompatHook {
                    dialect: Dialect::SettingsJson,
                    event: event.to_string(),
                    matcher: matcher.clone(),
                    command,
                    timeout_ms,
                });
            }
        }
    }
    Ok((hooks, skipped))
}

pub fn parse_hooks_json_config(raw: &Value) -> Result<(Vec<CompatHook>, Vec<SkippedHook>), String> {
    let hooks_map = as_object(raw)
        .and_then(|root| root.get("hooks").and_then(as_object).or_else(|| Some(root)));
    let Some(hooks_map) = hooks_map else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut hooks = Vec::new();
    let mut skipped = Vec::new();
    for event in HOOKS_EVENTS {
        let Some(raw_groups) = hooks_map.get(event).and_then(Value::as_array) else { continue };
        for raw_group in raw_groups {
            let Some(group) = as_object(raw_group) else { continue };
            let Some(group_hooks) = group.get("hooks").and_then(Value::as_array) else { continue };
            let mut commands: Vec<(String, Option<u64>)> = Vec::new();
            for raw_hook in group_hooks {
                let Some(hook) = as_object(raw_hook) else { continue };
                let kind = hook.get("type").and_then(Value::as_str).unwrap_or("command");
                if kind != "command" {
                    skipped.push(SkippedHook { event: event.into(), reason: format!("unsupported {kind:?} hook") });
                    continue;
                }
                if hook.get("async").and_then(Value::as_bool) == Some(true) {
                    skipped.push(SkippedHook { event: event.into(), reason: "async hook".into() });
                    continue;
                }
                let Some(command) = hook.get("command").and_then(Value::as_str) else { continue };
                let timeout_ms = hook
                    .get("timeout")
                    .and_then(Value::as_f64)
                    .or_else(|| hook.get("timeoutSec").and_then(Value::as_f64))
                    .filter(|t| *t > 0.0)
                    .map(|t| t as u64);
                commands.push((command.to_string(), timeout_ms));
            }
            if commands.is_empty() {
                continue;
            }
            let matcher = if event == "UserPromptSubmit" || event == "Stop" {
                None
            } else {
                group.get("matcher").and_then(Value::as_str).map(str::to_string)
            };
            if let Some(diag) = matcher_diagnostic(matcher.as_deref(), "hooks-json") {
                return Err(format!("{diag} on event {event:?}"));
            }
            for (command, timeout_ms) in commands {
                hooks.push(CompatHook {
                    dialect: Dialect::HooksJson,
                    event: event.to_string(),
                    matcher: matcher.clone(),
                    command,
                    timeout_ms,
                });
            }
        }
    }
    Ok((hooks, skipped))
}

pub fn load_compat_hooks(workspace: &Path) -> Vec<CompatHook> {
    let vars = SubstitutionVars {
        plugin_root: None,
        project_dir: Some(workspace.display().to_string()),
    };
    let home = crate::paths::home_dir();
    let files: Vec<(PathBuf, Dialect)> = vec![
        (workspace.join(".agent-config").join("settings.json"), Dialect::SettingsJson),
        (workspace.join(".agent-config").join("settings.local.json"), Dialect::SettingsJson),
        (workspace.join(".agent-config").join("hooks.json"), Dialect::SettingsJson),
        (home.join(".agent-config").join("settings.json"), Dialect::SettingsJson),
        (home.join(".agent-config").join("hooks.json"), Dialect::SettingsJson),
        (workspace.join(".agent-hooks").join("hooks.json"), Dialect::HooksJson),
        (home.join(".agent-hooks").join("hooks.json"), Dialect::HooksJson),
    ];
    let mut out = Vec::new();
    for (path, dialect) in files {
        let raw = match std::fs::read_to_string(&path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "compat hook file could not be read");
                continue;
            }
        };
        let value: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "compat hook file is not valid JSON");
                continue;
            }
        };
        let parsed = match dialect {
            Dialect::SettingsJson => parse_settings_json_config(&value, &vars),
            Dialect::HooksJson => parse_hooks_json_config(&value),
        };
        match parsed {
            Ok((hooks, skipped)) => {
                for s in &skipped {
                    tracing::warn!(path = %path.display(), event = %s.event, reason = %s.reason, "skipping unsupported compat hook");
                }
                out.extend(hooks);
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "compat hook config rejected");
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct PayloadContext {
    pub session_id: String,
    pub cwd: String,
    pub project_dir: String,
    pub model: String,
    pub turn_id: String,
    pub prompt: String,
    pub source: String,
    pub tool_name: String,
    pub tool_input: Value,
    pub tool_use_id: String,
    pub tool_response: String,
    pub agent_id: String,
}

fn base_settings(ctx: &PayloadContext, event: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("session_id".into(), json!(ctx.session_id));
    m.insert("transcript_path".into(), json!(""));
    m.insert("cwd".into(), json!(ctx.cwd));
    m.insert("hook_event_name".into(), json!(event));
    m
}

fn base_hooks(ctx: &PayloadContext, event: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("session_id".into(), json!(ctx.session_id));
    m.insert("transcript_path".into(), Value::Null);
    m.insert("cwd".into(), json!(ctx.cwd));
    m.insert("hook_event_name".into(), json!(event));
    m.insert("model".into(), json!(ctx.model));
    m
}

pub fn build_payload(dialect: Dialect, event: &str, ctx: &PayloadContext) -> Value {
    let mut m = match dialect {
        Dialect::SettingsJson => base_settings(ctx, event),
        Dialect::HooksJson => base_hooks(ctx, event),
    };
    match event {
        "SessionStart" => {
            m.insert("source".into(), json!(ctx.source));
        }
        "UserPromptSubmit" => {
            m.insert("prompt".into(), json!(ctx.prompt));
            if dialect == Dialect::HooksJson {
                m.insert("turn_id".into(), json!(ctx.turn_id));
            }
        }
        "PreToolUse" => {
            m.insert("tool_name".into(), json!(ctx.tool_name));
            m.insert("tool_input".into(), ctx.tool_input.clone());
            m.insert("tool_use_id".into(), json!(ctx.tool_use_id));
        }
        "PostToolUse" => {
            m.insert("tool_name".into(), json!(ctx.tool_name));
            m.insert("tool_input".into(), ctx.tool_input.clone());
            m.insert("tool_use_id".into(), json!(ctx.tool_use_id));
            m.insert("tool_response".into(), json!(ctx.tool_response));
        }
        "Stop" => {
            m.insert("stop_hook_active".into(), json!(false));
            if dialect == Dialect::HooksJson {
                m.insert("turn_id".into(), json!(ctx.turn_id));
                m.insert("last_assistant_message".into(), Value::Null);
            }
        }
        "SubagentStart" => {
            m.insert("agent_id".into(), json!(ctx.agent_id));
            m.insert("agent_type".into(), json!("general-purpose"));
        }
        "SubagentStop" => {
            m.insert("agent_id".into(), json!(ctx.agent_id));
            m.insert("agent_type".into(), json!("general-purpose"));
            m.insert("stop_hook_active".into(), json!(false));
        }
        _ => {}
    }
    Value::Object(m)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookOutput {
    pub decision: Option<String>,
    pub reason: Option<String>,
    pub additional_context: Vec<String>,
    pub system_message: Option<String>,
    pub continue_run: bool,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub duration_ms: u64,
}

impl HookOutput {
    pub fn is_deny(&self) -> bool {
        matches!(self.decision.as_deref(), Some("deny") | Some("block"))
    }
}

pub fn parse_hook_output(
    dialect: Dialect,
    event: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    plain_stdout_as_context: bool,
) -> HookOutput {
    let mut out = HookOutput { exit_code, continue_run: true, ..Default::default() };
    if exit_code == Some(2) {
        out.decision = Some("deny".into());
        let reason = stderr.trim();
        out.reason = Some(if reason.is_empty() {
            format!("blocked by {event} hook")
        } else {
            reason.to_string()
        });
        return out;
    }
    if exit_code != Some(0) {
        out.error = Some(format!(
            "hook for {event} exited {}: {}",
            exit_code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()),
            stderr.trim()
        ));
        return out;
    }
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return out;
    }
    let parsed: Option<Value> = serde_json::from_str(trimmed).ok();
    let Some(doc) = parsed else {
        if dialect == Dialect::HooksJson && plain_stdout_as_context && !trimmed.starts_with('{') {
            out.additional_context.push(trimmed.to_string());
        }
        return out;
    };
    let Some(obj) = doc.as_object() else { return out };
    if let Some(decision) = obj.get("decision").and_then(Value::as_str) {
        match decision {
            "block" | "deny" => {
                out.decision = Some("deny".into());
                out.reason = obj.get("reason").and_then(Value::as_str).map(str::to_string);
            }
            "approve" | "allow" => {
                out.decision = None;
            }
            "ask" => {
                out.decision = Some("ask".into());
            }
            _ => {}
        }
    }
    if let Some(cont) = obj.get("continue").and_then(Value::as_bool) {
        if !cont {
            out.continue_run = false;
            if out.decision.is_none() {
                out.decision = Some("deny".into());
                out.reason = obj
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| Some("hook stopped the run".into()));
            }
        }
    }
    if let Some(msg) = obj.get("systemMessage").and_then(Value::as_str) {
        out.system_message = Some(msg.to_string());
    }
    if let Some(specific) = obj.get("hookSpecificOutput").and_then(as_object) {
        let event_ok = specific
            .get("hookEventName")
            .and_then(Value::as_str)
            .map(|n| n == event)
            .unwrap_or(true);
        if event_ok {
            if let Some(ctx) = specific.get("additionalContext").and_then(Value::as_str) {
                if !ctx.trim().is_empty() {
                    out.additional_context.push(ctx.trim().to_string());
                }
            }
            if let Some(d) = specific.get("permissionDecision").and_then(Value::as_str) {
                match d {
                    "deny" => {
                        out.decision = Some("deny".into());
                        out.reason = specific
                            .get("permissionDecisionReason")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .or_else(|| Some("blocked by PreToolUse hook".into()));
                    }
                    "ask" => out.decision = Some("ask".into()),
                    _ => {}
                }
            }
        }
    }
    if out.additional_context.is_empty() {
        if let Some(ctx) = obj.get("additionalContext").and_then(Value::as_str) {
            if !ctx.trim().is_empty() {
                out.additional_context.push(ctx.trim().to_string());
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergedOutcome {
    pub decision: Option<String>,
    pub reason: Option<String>,
    pub additional_context: Vec<String>,
    pub errors: Vec<String>,
    pub ran: usize,
}

impl MergedOutcome {
    pub fn is_deny(&self) -> bool {
        matches!(self.decision.as_deref(), Some("deny") | Some("block"))
    }
}

pub fn merge_outputs(outputs: &[HookOutput]) -> MergedOutcome {
    let mut merged = MergedOutcome { ran: outputs.len(), ..Default::default() };
    let mut reasons: Vec<String> = Vec::new();
    for o in outputs {
        if o.is_deny() {
            merged.decision = Some("deny".into());
            if let Some(r) = &o.reason {
                reasons.push(r.clone());
            }
        } else if o.decision.as_deref() == Some("ask") && merged.decision.is_none() {
            merged.decision = Some("ask".into());
        }
        for ctx in &o.additional_context {
            merged.additional_context.push(ctx.clone());
        }
        if let Some(e) = &o.error {
            merged.errors.push(e.clone());
        }
    }
    if !reasons.is_empty() {
        merged.reason = Some(reasons.join("; "));
    }
    merged
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let pgid = child.id() as i32;
        if pgid > 0 {
            unsafe {
                kill(-pgid, 9);
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn run_hook_process(
    hook: &CompatHook,
    payload: &Value,
    cwd: &Path,
    timeout_override: Option<Duration>,
) -> HookOutput {
    let timeout = timeout_override.unwrap_or_else(|| {
        Duration::from_millis(hook.timeout_ms.unwrap_or(DEFAULT_COMPAT_TIMEOUT_MS).clamp(1, 3_600_000))
    });
    let started = Instant::now();
    let trailing_newline = hook.dialect == Dialect::SettingsJson;
    let bytes = {
        let mut s = payload.to_string();
        if trailing_newline {
            s.push('\n');
        }
        s.into_bytes()
    };

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(&hook.command);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&hook.command);
        c
    };
    crate::util::scrub_secret_env(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let project_dir = payload.get("cwd").and_then(Value::as_str).unwrap_or("");
    if hook.dialect == Dialect::SettingsJson {
        let pd = payload
            .get("project_dir")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(project_dir);
        cmd.env("HOOK_PROJECT_DIR", pd);
    }
    cmd.current_dir(cwd)
        .env("CLOSE_HOOK_EVENT", &hook.event)
        .env("CLOSE_HOOK_DIALECT", hook.dialect.as_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return HookOutput {
                exit_code: None,
                error: Some(format!("could not start hook: {e}")),
                continue_run: true,
                duration_ms: started.elapsed().as_millis() as u64,
                ..Default::default()
            }
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = stdout_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            buf
        })
    });
    let err_handle = stderr_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            buf
        })
    });
    let mut timed_out = false;
    let mut exit_code: Option<i32> = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if started.elapsed() > timeout {
                    kill_tree(&mut child);
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                kill_tree(&mut child);
                return HookOutput {
                    exit_code: None,
                    error: Some(format!("wait failed: {e}")),
                    continue_run: true,
                    duration_ms: started.elapsed().as_millis() as u64,
                    ..Default::default()
                };
            }
        }
    }
    let stdout = out_handle
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let stderr = err_handle
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    if timed_out {
        return HookOutput {
            exit_code: None,
            error: Some(format!("timed out after {}ms", timeout.as_millis())),
            continue_run: true,
            duration_ms: started.elapsed().as_millis() as u64,
            ..Default::default()
        };
    }
    let plain_stdout_as_context = matches!(hook.event.as_str(), "SessionStart" | "UserPromptSubmit");
    let mut output = parse_hook_output(
        hook.dialect,
        &hook.event,
        exit_code,
        &stdout,
        &stderr,
        plain_stdout_as_context,
    );
    output.duration_ms = started.elapsed().as_millis() as u64;
    output
}

fn matcher_selects(matcher: Option<&str>, query: &str) -> bool {
    let Some(m) = matcher.map(str::trim).filter(|m| !m.is_empty()) else { return true };
    match regex::Regex::new(m) {
        Ok(re) => re.is_match(query),
        Err(_) => false,
    }
}

pub fn run_point(
    hooks: &[CompatHook],
    event: &str,
    match_query: &str,
    ctx: &PayloadContext,
    cwd: &Path,
    timeout_override: Option<Duration>,
) -> MergedOutcome {
    let mut outputs = Vec::new();
    for hook in hooks {
        if hook.event != event {
            continue;
        }
        let subject = if event == "UserPromptSubmit" || event == "Stop" { "" } else { match_query };
        if !matcher_selects(hook.matcher.as_deref(), subject) {
            continue;
        }
        let payload = build_payload(hook.dialect, event, ctx);
        let out = run_hook_process(hook, &payload, cwd, timeout_override);
        let deny = out.is_deny();
        outputs.push(out);
        if deny {
            break;
        }
    }
    merge_outputs(&outputs)
}

pub fn describe(hook: &CompatHook) -> String {
    format!(
        "{} {} {} {}",
        hook.dialect.as_str(),
        hook.event,
        hook.matcher.as_deref().unwrap_or("*"),
        hook.command
    )
}

pub type SharedCompatHooks = Arc<Vec<CompatHook>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_cfg() -> Value {
        json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash|Write",
                    "hooks": [
                        {"type": "command", "command": concat!("echo '", "$", "{HOOK_PROJECT_DIR}/guard.sh'"), "timeout": 5},
                        {"type": "prompt", "prompt": "x"}
                    ]
                }],
                "UserPromptSubmit": [{
                    "matcher": "ignored",
                    "hooks": [{"type": "command", "command": "echo prompt"}]
                }],
                "NotAnEvent": [{"hooks": [{"command": "x"}]}]
            }
        })
    }

    #[test]
    fn settings_config_parses_substitution_skips_and_matcher_rules() {
        let vars = SubstitutionVars { plugin_root: Some("/plug".into()), project_dir: Some("/proj".into()) };
        let (hooks, skipped) = parse_settings_json_config(&settings_cfg(), &vars).unwrap();
        assert_eq!(hooks.len(), 2);
        let pre = hooks.iter().find(|h| h.event == "PreToolUse").expect("pre hook");
        assert_eq!(pre.command, "echo '/proj/guard.sh'");
        assert_eq!(pre.timeout_ms, Some(5));
        assert_eq!(pre.matcher.as_deref(), Some("Bash|Write"));
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].reason.contains("prompt"));
        let prompt = hooks.iter().find(|h| h.event == "UserPromptSubmit").expect("prompt hook");
        assert!(prompt.matcher.is_none());
        let bare = json!({"PreToolUse": [{"hooks": [{"command": "true"}]}]});
        let (hooks, _) = parse_settings_json_config(&bare, &SubstitutionVars::default()).unwrap();
        assert_eq!(hooks.len(), 1);
        assert!(hooks[0].matcher.is_none());
        let bad = json!({"PreToolUse": [{"matcher": "[", "hooks": [{"command": "true"}]}]});
        assert!(parse_settings_json_config(&bad, &SubstitutionVars::default()).unwrap_err().contains("matcher"));
    }

    #[test]
    fn hooks_config_skips_async_and_accepts_timeout_alias() {
        let raw = json!({"hooks": {"SessionStart": [{"hooks": [
            {"command": "echo hi", "timeoutSec": 7},
            {"command": "echo bg", "async": true},
            {"type": "prompt", "command": "nope"}
        ]}]}});
        let (hooks, skipped) = parse_hooks_json_config(&raw).unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].timeout_ms, Some(7));
        assert_eq!(hooks[0].dialect, Dialect::HooksJson);
        assert_eq!(skipped.len(), 2);
        assert!(skipped.iter().any(|s| s.reason == "async hook"));
        let bad = json!({"Stop": [{"matcher": "(", "hooks": [{"command": "x"}]}]});
        let (hooks, _) = parse_hooks_json_config(&bad).unwrap();
        assert_eq!(hooks.len(), 1);
    }

    #[test]
    fn payloads_match_dialect_shapes() {
        let ctx = PayloadContext {
            session_id: "s1".into(),
            cwd: "/w".into(),
            project_dir: "/w".into(),
            model: "m1".into(),
            turn_id: "3".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command": "ls"}),
            tool_use_id: "c1".into(),
            tool_response: "ok".into(),
            prompt: "hello".into(),
            source: "user".into(),
            agent_id: "a1".into(),
        };
        let settings = build_payload(Dialect::SettingsJson, "PreToolUse", &ctx);
        assert_eq!(settings["hook_event_name"], "PreToolUse");
        assert_eq!(settings["tool_name"], "Bash");
        assert_eq!(settings["tool_input"]["command"], "ls");
        assert!(settings.get("model").is_none());
        let hooks_json = build_payload(Dialect::HooksJson, "UserPromptSubmit", &ctx);
        assert_eq!(hooks_json["turn_id"], "3");
        assert_eq!(hooks_json["prompt"], "hello");
        assert_eq!(hooks_json["model"], "m1");
        let stop = build_payload(Dialect::HooksJson, "Stop", &ctx);
        assert_eq!(stop["stop_hook_active"], false);
        assert!(stop["last_assistant_message"].is_null());
        let sub = build_payload(Dialect::SettingsJson, "SubagentStart", &ctx);
        assert_eq!(sub["agent_type"], "general-purpose");
        assert_eq!(sub["agent_id"], "a1");
    }

    #[test]
    fn hook_output_decisions_and_merging() {
        let deny = parse_hook_output(Dialect::SettingsJson, "PreToolUse", Some(2), "", "no writes\n", false);
        assert!(deny.is_deny());
        assert_eq!(deny.reason.as_deref(), Some("no writes"));
        let empty_exit2 = parse_hook_output(Dialect::HooksJson, "PreToolUse", Some(2), "", "", false);
        assert!(empty_exit2.is_deny());
        assert_eq!(empty_exit2.reason.as_deref(), Some("blocked by PreToolUse hook"));
        let json_out = parse_hook_output(
            Dialect::SettingsJson,
            "PostToolUse",
            Some(0),
            r#"{"decision":"block","reason":"lint failed","systemMessage":"note"}"#,
            "",
            false,
        );
        assert!(json_out.is_deny());
        assert_eq!(json_out.reason.as_deref(), Some("lint failed"));
        assert_eq!(json_out.system_message.as_deref(), Some("note"));
        let specific = parse_hook_output(
            Dialect::SettingsJson,
            "PreToolUse",
            Some(0),
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"ctx","permissionDecision":"deny","permissionDecisionReason":"policy"}}"#,
            "",
            false,
        );
        assert!(specific.is_deny());
        assert_eq!(specific.reason.as_deref(), Some("policy"));
        assert_eq!(specific.additional_context, vec!["ctx"]);
        let mismatched = parse_hook_output(
            Dialect::SettingsJson,
            "PostToolUse",
            Some(0),
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"wrong"}}"#,
            "",
            false,
        );
        assert!(mismatched.additional_context.is_empty());
        let hooks_plain = parse_hook_output(Dialect::HooksJson, "SessionStart", Some(0), "project facts\n", "", true);
        assert_eq!(hooks_plain.additional_context, vec!["project facts"]);
        let settings_plain = parse_hook_output(Dialect::SettingsJson, "SessionStart", Some(0), "not json", "", true);
        assert!(settings_plain.additional_context.is_empty());
        let error = parse_hook_output(Dialect::HooksJson, "PreToolUse", Some(3), "", "boom", false);
        assert!(error.error.as_deref().unwrap().contains("exited 3"));
        assert!(!error.is_deny());
        let merged = merge_outputs(&[
            HookOutput { additional_context: vec!["a".into()], continue_run: true, ..Default::default() },
            HookOutput { decision: Some("deny".into()), reason: Some("r1".into()), continue_run: true, ..Default::default() },
            HookOutput { decision: Some("deny".into()), reason: Some("r2".into()), continue_run: true, ..Default::default() },
        ]);
        assert!(merged.is_deny());
        assert_eq!(merged.reason.as_deref(), Some("r1; r2"));
        assert_eq!(merged.additional_context, vec!["a"]);
        assert_eq!(merged.ran, 3);
    }

    #[cfg(unix)]
    #[test]
    fn run_point_executes_matching_hooks_and_short_circuits_on_deny() {
        let dir = std::env::temp_dir().join(format!("close-compat-{}-{}", std::process::id(), crate::task_ledger::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let hooks = vec![
            CompatHook {
                dialect: Dialect::SettingsJson,
                event: "PreToolUse".into(),
                matcher: Some("Write".into()),
                command: "echo should-not-run > ran.txt".into(),
                timeout_ms: Some(5),
            },
            CompatHook {
                dialect: Dialect::SettingsJson,
                event: "PreToolUse".into(),
                matcher: Some("Bash".into()),
                command: "echo 'blocked by hook' >&2; exit 2".into(),
                timeout_ms: Some(5),
            },
            CompatHook {
                dialect: Dialect::SettingsJson,
                event: "PreToolUse".into(),
                matcher: None,
                command: "echo second > second.txt".into(),
                timeout_ms: Some(5),
            },
        ];
        let ctx = PayloadContext {
            session_id: "s".into(),
            cwd: dir.display().to_string(),
            project_dir: dir.display().to_string(),
            tool_name: "Bash".into(),
            ..Default::default()
        };
        let out = run_point(&hooks, "PreToolUse", "Bash", &ctx, &dir, Some(Duration::from_secs(5)));
        assert!(out.is_deny());
        assert_eq!(out.reason.as_deref(), Some("blocked by hook"));
        assert_eq!(out.ran, 1, "only the Bash hook matched before the deny short-circuited");
        assert!(!dir.join("ran.txt").exists());
        assert!(!dir.join("second.txt").exists());
        let empty = run_point(&hooks, "PostToolUse", "Bash", &ctx, &dir, Some(Duration::from_secs(5)));
        assert_eq!(empty.ran, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn context_hook_stdout_becomes_additional_context() {
        let dir = std::env::temp_dir().join(format!("close-compat2-{}-{}", std::process::id(), crate::task_ledger::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let hook = CompatHook {
            dialect: Dialect::HooksJson,
            event: "UserPromptSubmit".into(),
            matcher: None,
            command: "cat > /dev/null; printf 'remember the rules'".into(),
            timeout_ms: Some(5),
        };
        let ctx = PayloadContext {
            session_id: "s".into(),
            cwd: dir.display().to_string(),
            ..Default::default()
        };
        let out = run_point(&[hook], "UserPromptSubmit", "", &ctx, &dir, Some(Duration::from_secs(5)));
        assert!(!out.is_deny());
        assert_eq!(out.additional_context, vec!["remember the rules"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
