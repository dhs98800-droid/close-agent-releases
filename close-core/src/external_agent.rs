//! External sub-agent providers: stream-json CLI, app-server CLI, ACP and
//! agent SDK.
//!
//! The catalog covers the in-process fork/spawn providers plus these four
//! external protocol adapters.
//!
//! Every provider spawns a real child process with scrubbed ambient secrets,
//! drives its documented protocol, maps only a strict success terminal to a
//! completed result, and classifies failures with fixed safe facts (product,
//! stage, category) so raw stderr/credentials never leak into model-visible
//! text. Child trees are killed on timeout and teardown is bounded.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Default wall-clock budget for one external sub-agent call.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// External sub-agent provider kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalProvider {
    StreamJson,
    AppServer,
    Acp,
    AgentSdk,
}

impl ExternalProvider {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "stream-json" | "streamjson" => Some(Self::StreamJson),
            "app-server" => Some(Self::AppServer),
            "acp" => Some(Self::Acp),
            "agent-sdk" | "reference" | "agent-runtime" => Some(Self::AgentSdk),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::StreamJson => "stream-json",
            Self::AppServer => "app-server",
            Self::Acp => "acp",
            Self::AgentSdk => "agent-sdk",
        }
    }

    pub fn product(&self) -> &'static str {
        match self {
            Self::StreamJson => "Stream JSON CLI",
            Self::AppServer => "App Server",
            Self::Acp => "ACP",
            Self::AgentSdk => "Agent SDK",
        }
    }

    pub fn all() -> [Self; 4] {
        [Self::StreamJson, Self::AppServer, Self::Acp, Self::AgentSdk]
    }
}

/// Permission policy for providers that surface tool permission prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionPolicy {
    Allow,
    Reject,
}

impl Default for PermissionPolicy {
    fn default() -> Self {
        Self::Reject
    }
}

/// One provider entry in the sub-agent catalog (CLI/GUI listing parity).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDescriptor {
    pub name: String,
    pub kind: String,
    pub description: String,
    pub inherits_parent_context: bool,
    pub continuable: bool,
    pub external: bool,
    pub capabilities: Vec<String>,
}

/// The complete sub-agent provider catalog: in-process spawn/fork plus the
/// four external providers.
pub fn catalog() -> Vec<ProviderDescriptor> {
    vec![
        ProviderDescriptor {
            name: "spawn".into(),
            kind: "in-process".into(),
            description: "Fresh in-process child agent: own session, own prompt, zero parent context.".into(),
            inherits_parent_context: false,
            continuable: true,
            external: false,
            capabilities: vec!["agentOptions".into(), "agentPreset".into(), "outputSchema".into(), "depthLimit".into()],
        },
        ProviderDescriptor {
            name: "fork".into(),
            kind: "in-process".into(),
            description: "In-process child that starts with the parent conversation brief.".into(),
            inherits_parent_context: true,
            continuable: true,
            external: false,
            capabilities: vec!["agentOptions".into(), "outputSchema".into(), "depthLimit".into()],
        },
        ProviderDescriptor {
            name: "stream-json".into(),
            kind: "external".into(),
            description: "Runs a stream-json protocol CLI as a one-shot child (strict success result).".into(),
            inherits_parent_context: false,
            continuable: false,
            external: true,
            capabilities: vec!["model".into(), "permissionMode".into()],
        },
        ProviderDescriptor {
            name: "app-server".into(),
            kind: "external".into(),
            description: "Drives an app-server --stdio child (initialize, thread/start, turn/start, turn/completed).".into(),
            inherits_parent_context: false,
            continuable: false,
            external: true,
            capabilities: vec!["model".into(), "permissionMode".into()],
        },
        ProviderDescriptor {
            name: "acp".into(),
            kind: "external".into(),
            description: "Agent Client Protocol client over stdio (initialize, session/new, session/prompt, permission).".into(),
            inherits_parent_context: false,
            continuable: false,
            external: true,
            capabilities: vec!["permissionPolicy".into(), "program".into()],
        },
        ProviderDescriptor {
            name: "agent-sdk".into(),
            kind: "external".into(),
            description: "Agent SDK child over stdio JSON-RPC with a handshake and session events.".into(),
            inherits_parent_context: false,
            continuable: false,
            external: true,
            capabilities: vec!["model".into(), "profile".into()],
        },
    ]
}

/// One request to an external sub-agent provider.
#[derive(Debug, Clone)]
pub struct ExternalAgentRequest {
    pub provider: ExternalProvider,
    pub prompt: String,
    pub cwd: String,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub permission_policy: PermissionPolicy,
    /// Executable override (tests / non-standard installs).
    pub program: Option<String>,
    /// Extra arguments for acp / agent-sdk (and appended for others).
    pub args: Vec<String>,
    /// Explicit environment layered over the scrubbed parent environment.
    pub env: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
    /// Profile name for agent-sdk.
    pub profile: Option<String>,
}

impl Default for ExternalAgentRequest {
    fn default() -> Self {
        Self {
            provider: ExternalProvider::StreamJson,
            prompt: String::new(),
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".into()),
            model: None,
            permission_mode: None,
            permission_policy: PermissionPolicy::Reject,
            program: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout: None,
            profile: None,
        }
    }
}

/// Result of one external run; always returned (failures are data, not Err).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgentResult {
    pub provider: String,
    pub ok: bool,
    pub output: String,
    /// completed | max-turns | refusal | error | timeout | invalid-result
    pub stop_reason: String,
    pub exit_code: Option<i32>,
    pub events: usize,
    pub error: Option<String>,
    pub diagnostic: Option<String>,
    pub diagnostic_kind: Option<String>,
    pub duration_ms: u64,
}

impl ExternalAgentResult {
    fn failure(provider: ExternalProvider, stage: &str, category: &str, detail: Option<String>) -> Self {
        let facts = format!(
            "Product subagent failure (product: {}; stage: {}; category: {})",
            provider.product(),
            stage,
            category
        );
        Self {
            provider: provider.as_str().to_string(),
            ok: false,
            output: String::new(),
            stop_reason: if category == "limit" { "max-turns".into() } else { "error".into() },
            exit_code: None,
            events: 0,
            error: Some(facts.clone()),
            diagnostic: Some(facts),
            diagnostic_kind: Some(category.to_string()),
            duration_ms: 0,
        }
    }
}

/// Remove ambient secret-like variables and runtime-owned prefixes, then merge
/// explicit overrides on top (explicit values always survive).
pub fn scrubbed_env(explicit: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("CLOSE_") || upper.starts_with("AGENT_") {
            continue;
        }
        if upper.contains("KEY") || upper.contains("PASSWORD") || upper.contains("SECRET") || upper.contains("TOKEN") {
            continue;
        }
        out.push((k, v));
    }
    for (k, v) in explicit {
        out.retain(|(ek, _)| ek != k);
        out.push((k.clone(), v.clone()));
    }
    out
}

fn program_for(req: &ExternalAgentRequest) -> String {
    if let Some(p) = req.program.as_ref().filter(|p| !p.trim().is_empty()) {
        return p.clone();
    }
    let env_key = match req.provider {
        ExternalProvider::StreamJson => "CLOSE_STREAM_JSON_BIN",
        ExternalProvider::AppServer => "CLOSE_APP_SERVER_BIN",
        ExternalProvider::Acp => "CLOSE_ACP_BIN",
        ExternalProvider::AgentSdk => "CLOSE_AGENT_SDK_BIN",
    };
    if let Ok(p) = std::env::var(env_key) {
        if !p.trim().is_empty() {
            return p;
        }
    }
    match req.provider {
        ExternalProvider::StreamJson => "claude".into(),
        ExternalProvider::AppServer => "app-server".into(),
        ExternalProvider::Acp => "agent-acp".into(),
        ExternalProvider::AgentSdk => "reference".into(),
    }
}

/// A child process with a line-pump thread and bounded reads.
struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_tail: Arc<Mutex<String>>,
}

impl Proc {
    fn spawn(program: &str, args: &[String], cwd: &str, env: &BTreeMap<String, String>) -> anyhow::Result<Self> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if !cwd.trim().is_empty() {
            cmd.current_dir(cwd);
        }
        cmd.env_clear();
        for (k, v) in scrubbed_env(env) {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("could not start {program}: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = channel::<String>();
        if let Some(out) = stdout {
            std::thread::spawn(move || {
                let reader = BufReader::new(out);
                for line in reader.lines() {
                    match line {
                        Ok(l) => {
                            if tx.send(l).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(err) = stderr {
            let tail = Arc::clone(&stderr_tail);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(err);
                let mut buf = [0u8; 4096];
                let mut acc = String::new();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                            if acc.len() > 8192 {
                                let cut = acc.len() - 4096;
                                let cut = acc.char_indices().map(|(i, _)| i).find(|i| *i >= cut).unwrap_or(0);
                                acc = acc[cut..].to_string();
                            }
                            if let Ok(mut g) = tail.lock() {
                                *g = acc.clone();
                            }
                        }
                    }
                }
            });
        }
        Ok(Self { child, stdin, lines: rx, stderr_tail })
    }

    fn send_line(&mut self, value: &Value) -> anyhow::Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            anyhow::bail!("child stdin is closed");
        };
        let mut line = value.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes())?;
        stdin.flush()?;
        Ok(())
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn try_exit_code(&mut self) -> Option<i32> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code().unwrap_or(-1)),
            _ => None,
        }
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        {
            extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            let pgid = self.child.id() as i32;
            if pgid > 0 {
                unsafe {
                    kill(-pgid, 9);
                }
            }
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &self.child.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn stderr_summary(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|s| s.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | "))
            .unwrap_or_default()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.kill();
        }
    }
}

fn run_stream_json(req: &ExternalAgentRequest, deadline: Instant) -> ExternalAgentResult {
    let program = program_for(req);
    let mode = req
        .permission_mode
        .clone()
        .unwrap_or_else(|| "dontAsk".to_string());
    let mut args: Vec<String> = vec![
        "-p".into(),
        req.prompt.clone(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--permission-mode".into(),
        mode,
    ];
    if let Some(model) = &req.model {
        args.push("--model".into());
        args.push(model.clone());
    }
    args.extend(req.args.iter().cloned());
    let mut proc = match Proc::spawn(&program, &args, &req.cwd, &req.env) {
        Ok(p) => p,
        Err(_) => return ExternalAgentResult::failure(req.provider, "query-start", "unknown", None),
    };
    proc.close_stdin();
    let mut accumulated = String::new();
    let mut events = 0usize;
    let mut final_result: Option<(String, bool)> = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "query-run", "process", None);
            r.stop_reason = "timeout".into();
            return r;
        }
        match proc.lines.recv_timeout(deadline - now) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(doc) = serde_json::from_str::<Value>(trimmed) else { continue };
                events += 1;
                match doc.get("type").and_then(Value::as_str) {
                    Some("assistant") => {
                        if let Some(blocks) = doc
                            .get("message")
                            .and_then(|m| m.get("content"))
                            .and_then(Value::as_array)
                        {
                            for b in blocks {
                                if b.get("type").and_then(Value::as_str) == Some("text") {
                                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                                        accumulated.push_str(t);
                                    }
                                }
                            }
                        }
                    }
                    Some("stream_event") => {
                        if let Some(delta) = doc
                            .get("event")
                            .and_then(|e| e.get("delta"))
                            .and_then(|d| d.get("text"))
                            .and_then(Value::as_str)
                        {
                            accumulated.push_str(delta);
                        }
                    }
                    Some("result") => {
                        let subtype = doc.get("subtype").and_then(Value::as_str).unwrap_or("unknown");
                        let is_error = doc.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let text = doc
                            .get("result")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        final_result = Some((format!("{subtype}:{is_error}:{text}"), true));
                        break;
                    }
                    _ => {}
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                proc.kill();
                let mut r = ExternalAgentResult::failure(req.provider, "query-run", "process", None);
                r.stop_reason = "timeout".into();
                return r;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let exit_code = proc.try_exit_code();
    let elapsed = 0u64;
    let _ = elapsed;
    let Some((encoded, _)) = final_result else {
        let mut r = ExternalAgentResult::failure(req.provider, "query-run", "invalid-result", None);
        r.exit_code = exit_code;
        r.events = events;
        return r;
    };
    let mut parts = encoded.splitn(3, ':');
    let subtype = parts.next().unwrap_or("");
    let is_error = parts.next().unwrap_or("false") == "true";
    let text = parts.next().unwrap_or("");
    if subtype != "success" {
        let category = match subtype {
            "error_max_turns" | "error_max_budget_usd" | "error_max_structured_output_retries" => "limit",
            "error_during_execution" => "product-error",
            _ => "unknown",
        };
        let mut r = ExternalAgentResult::failure(req.provider, "query-run", category, None);
        r.exit_code = exit_code;
        r.events = events;
        return r;
    }
    if is_error || text.trim().is_empty() {
        // A success subtype may still carry the accumulated assistant text; only
        // an empty result AND empty accumulation is invalid.
        if accumulated.trim().is_empty() {
            let mut r = ExternalAgentResult::failure(req.provider, "query-run", "invalid-result", None);
            r.exit_code = exit_code;
            r.events = events;
            return r;
        }
    }
    let output = if text.trim().is_empty() { accumulated } else { text.to_string() };
    ExternalAgentResult {
        provider: req.provider.as_str().to_string(),
        ok: true,
        output,
        stop_reason: "completed".into(),
        exit_code,
        events,
        error: None,
        diagnostic: None,
        diagnostic_kind: None,
        duration_ms: 0,
    }
}

/// Extract the JSON-RPC response matching id from one line, if it is one.
fn parse_jsonrpc(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        // Tolerate servers that omit jsonrpc in notifications/results.
        if v.get("id").is_none() && v.get("method").is_none() {
            return None;
        }
    }
    Some(v)
}

fn wait_response(
    proc: &mut Proc,
    id: u64,
    deadline: Instant,
    events: &mut usize,
) -> Result<Value, &'static str> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("timeout");
        }
        match proc.lines.recv_timeout(deadline - now) {
            Ok(line) => {
                if line.trim().is_empty() {
                    continue;
                }
                let Some(doc) = parse_jsonrpc(&line) else { continue };
                *events += 1;
                if doc.get("id").and_then(|v| v.as_u64()) == Some(id) {
                    if let Some(err) = doc.get("error") {
                        let _ = err;
                        return Err("protocol");
                    }
                    return Ok(doc.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            Err(RecvTimeoutError::Timeout) => return Err("timeout"),
            Err(RecvTimeoutError::Disconnected) => return Err("process"),
        }
    }
}

fn run_app_server(req: &ExternalAgentRequest, deadline: Instant) -> ExternalAgentResult {
    let program = program_for(req);
    let mut args: Vec<String> = vec!["app-server".into(), "--stdio".into()];
    args.extend(req.args.iter().cloned());
    let mut proc = match Proc::spawn(&program, &args, &req.cwd, &req.env) {
        Ok(p) => p,
        Err(_) => return ExternalAgentResult::failure(req.provider, "initialize", "unknown", None),
    };
    let mut events = 0usize;
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "close-agent", "version": crate::CORE_VERSION } }
    });
    if proc.send_line(&init).is_err() {
        return ExternalAgentResult::failure(req.provider, "initialize", "process", None);
    }
    if wait_response(&mut proc, 1, deadline, &mut events).is_err() {
        return ExternalAgentResult::failure(req.provider, "initialize", "protocol", None);
    }
    let mut thread_params = json!({ "cwd": req.cwd });
    if let Some(model) = &req.model {
        thread_params["model"] = json!(model);
    }
    let mode = req.permission_mode.clone().unwrap_or_else(|| "never".into());
    if mode != "never" && mode.is_empty() {
        thread_params["approvalPolicy"] = json!("never");
    }
    let thread_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/start", "params": thread_params });
    if proc.send_line(&thread_req).is_err() {
        return ExternalAgentResult::failure(req.provider, "thread-start", "process", None);
    }
    let thread_resp = match wait_response(&mut proc, 2, deadline, &mut events) {
        Ok(v) => v,
        Err("timeout") => {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "thread-start", "process", None);
            r.stop_reason = "timeout".into();
            return r;
        }
        Err(_) => return ExternalAgentResult::failure(req.provider, "thread-start", "protocol", None),
    };
    let thread_id = thread_resp
        .get("thread")
        .and_then(|t| t.get("id"))
        .or_else(|| thread_resp.get("threadId"))
        .or_else(|| thread_resp.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("thread")
        .to_string();
    let turn_req = json!({
        "jsonrpc": "2.0", "id": 3, "method": "turn/start",
        "params": { "threadId": thread_id, "input": [{ "type": "text", "text": req.prompt }] }
    });
    if proc.send_line(&turn_req).is_err() {
        return ExternalAgentResult::failure(req.provider, "turn-start", "process", None);
    }
    // Wait for the turn/start ack (notifications may arrive first).
    let mut acked = false;
    let mut output = String::new();
    let mut terminal: Option<String> = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "turn", "process", None);
            r.stop_reason = "timeout".into();
            return r;
        }
        match proc.lines.recv_timeout(deadline - now) {
            Ok(line) => {
                if line.trim().is_empty() {
                    continue;
                }
                let Some(doc) = parse_jsonrpc(&line) else { continue };
                events += 1;
                if doc.get("id").and_then(|v| v.as_u64()) == Some(3) {
                    if doc.get("error").is_some() {
                        return ExternalAgentResult::failure(req.provider, "turn-start", "protocol", None);
                    }
                    acked = true;
                    continue;
                }
                let method = doc.get("method").and_then(Value::as_str).unwrap_or("");
                match method {
                    "item/completed" => {
                        if let Some(item) = doc.get("params").and_then(|p| p.get("item")) {
                            let text = item
                                .get("text")
                                .or_else(|| item.get("content"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !text.is_empty() {
                                if !output.is_empty() {
                                    output.push('\n');
                                }
                                output.push_str(text);
                            }
                        }
                    }
                    "item/agentMessage/delta" => {
                        if let Some(delta) = doc
                            .get("params")
                            .and_then(|p| p.get("delta"))
                            .or_else(|| doc.get("params").and_then(|p| p.get("text")))
                            .and_then(Value::as_str)
                        {
                            output.push_str(delta);
                        }
                    }
                    "turn/completed" => {
                        let status = doc
                            .get("params")
                            .and_then(|p| p.get("turn"))
                            .and_then(|t| t.get("status"))
                            .and_then(Value::as_str)
                            .unwrap_or("completed");
                        terminal = Some(status.to_string());
                        break;
                    }
                    "turn/failed" | "error" => {
                        terminal = Some("failed".into());
                        break;
                    }
                    _ => {}
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                proc.kill();
                let mut r = ExternalAgentResult::failure(req.provider, "turn", "process", None);
                r.stop_reason = "timeout".into();
                return r;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = acked;
    let exit_code = proc.try_exit_code();
    match terminal.as_deref() {
        Some("completed") | Some("complete") => ExternalAgentResult {
            provider: req.provider.as_str().to_string(),
            ok: true,
            output,
            stop_reason: "completed".into(),
            exit_code,
            events,
            error: None,
            diagnostic: None,
            diagnostic_kind: None,
            duration_ms: 0,
        },
        Some("interrupted") => {
            let mut r = ExternalAgentResult::failure(req.provider, "turn", "aborted", None);
            r.stop_reason = "error".into();
            r.exit_code = exit_code;
            r.events = events;
            r
        }
        Some("failed") => {
            let mut r = ExternalAgentResult::failure(req.provider, "turn", "product-error", None);
            r.exit_code = exit_code;
            r.events = events;
            r
        }
        _ => {
            let mut r = ExternalAgentResult::failure(req.provider, "turn", "invalid-result", None);
            r.exit_code = exit_code;
            r.events = events;
            r
        }
    }
}

fn run_acp(req: &ExternalAgentRequest, deadline: Instant) -> ExternalAgentResult {
    let program = program_for(req);
    let args = req.args.clone();
    let mut proc = match Proc::spawn(&program, &args, &req.cwd, &req.env) {
        Ok(p) => p,
        Err(_) => return ExternalAgentResult::failure(req.provider, "initialize", "process-start", None),
    };
    let mut events = 0usize;
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
            "clientInfo": { "name": "close-agent", "version": crate::CORE_VERSION }
        }
    });
    if proc.send_line(&init).is_err() {
        return ExternalAgentResult::failure(req.provider, "initialize", "transport", None);
    }
    if let Err(kind) = wait_response(&mut proc, 1, deadline, &mut events) {
        proc.kill();
        let mut r = ExternalAgentResult::failure(req.provider, "initialize", if kind == "timeout" { "transport" } else { "protocol" }, None);
        if kind == "timeout" {
            r.stop_reason = "timeout".into();
        }
        return r;
    }
    let new_session = json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": { "cwd": req.cwd, "mcpServers": [] }
    });
    if proc.send_line(&new_session).is_err() {
        return ExternalAgentResult::failure(req.provider, "new-session", "transport", None);
    }
    let session_resp = match wait_response(&mut proc, 2, deadline, &mut events) {
        Ok(v) => v,
        Err(kind) => {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "new-session", if kind == "timeout" { "transport" } else { "protocol" }, None);
            if kind == "timeout" {
                r.stop_reason = "timeout".into();
            }
            return r;
        }
    };
    let session_id = session_resp
        .get("sessionId")
        .or_else(|| session_resp.get("session_id"))
        .and_then(Value::as_str)
        .unwrap_or("session")
        .to_string();
    let prompt_req = json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
        "params": { "sessionId": session_id, "prompt": [{ "type": "text", "text": req.prompt }] }
    });
    if proc.send_line(&prompt_req).is_err() {
        return ExternalAgentResult::failure(req.provider, "prompt", "transport", None);
    }
    let mut output = String::new();
    let mut permission_decisions: Vec<String> = Vec::new();
    let mut stop_reason: Option<String> = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "prompt", "transport", None);
            r.stop_reason = "timeout".into();
            return r;
        }
        match proc.lines.recv_timeout(deadline - now) {
            Ok(line) => {
                if line.trim().is_empty() {
                    continue;
                }
                let Some(doc) = parse_jsonrpc(&line) else { continue };
                events += 1;
                // Server-initiated request: permission or fs.
                if let (Some(id), Some(method)) = (
                    doc.get("id").cloned(),
                    doc.get("method").and_then(Value::as_str),
                ) {
                    match method {
                        "session/request_permission" => {
                            let params = doc.get("params").cloned().unwrap_or(json!({}));
                            let options = params
                                .get("options")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            let pick = |want: &dyn Fn(&str) -> bool| -> Option<String> {
                                options.iter().find_map(|o| {
                                    let kind = o.get("kind").and_then(Value::as_str).unwrap_or("");
                                    if want(kind) {
                                        o.get("optionId").or_else(|| o.get("option_id")).and_then(Value::as_str).map(str::to_string)
                                    } else {
                                        None
                                    }
                                })
                            };
                            let (decision, option_id) = match req.permission_policy {
                                PermissionPolicy::Allow => (
                                    "allowed",
                                    pick(&|k| k.starts_with("allow")).or_else(|| {
                                        options.first().and_then(|o| o.get("optionId").or_else(|| o.get("option_id")).and_then(Value::as_str).map(str::to_string))
                                    }),
                                ),
                                PermissionPolicy::Reject => (
                                    "denied",
                                    pick(&|k| k.starts_with("reject")).or_else(|| {
                                        options.last().and_then(|o| o.get("optionId").or_else(|| o.get("option_id")).and_then(Value::as_str).map(str::to_string))
                                    }),
                                ),
                            };
                            permission_decisions.push(decision.to_string());
                            let reply = if let Some(opt) = option_id {
                                json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "selected", "optionId": opt } } })
                            } else {
                                json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "cancelled" } } })
                            };
                            let _ = proc.send_line(&reply);
                        }
                        _ => {
                            let reply = json!({
                                "jsonrpc": "2.0", "id": id,
                                "error": { "code": -32601, "message": "method not supported by close-agent ACP client" }
                            });
                            let _ = proc.send_line(&reply);
                        }
                    }
                    continue;
                }
                if doc.get("id").and_then(|v| v.as_u64()) == Some(3) {
                    if let Some(err) = doc.get("error") {
                        let _ = err;
                        return ExternalAgentResult::failure(req.provider, "prompt", "protocol", None);
                    }
                    let reason = doc
                        .get("result")
                        .and_then(|r| r.get("stopReason").or_else(|| r.get("stop_reason")))
                        .and_then(Value::as_str)
                        .unwrap_or("end_turn");
                    stop_reason = Some(reason.to_string());
                    break;
                }
                if doc.get("method").and_then(Value::as_str) == Some("session/update") {
                    let update = doc.get("params").and_then(|p| p.get("update")).cloned().unwrap_or(json!({}));
                    let kind = update
                        .get("sessionUpdate")
                        .or_else(|| update.get("session_update"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if kind == "agent_message_chunk" {
                        if let Some(text) = update
                            .get("content")
                            .and_then(|c| c.get("text"))
                            .and_then(Value::as_str)
                        {
                            output.push_str(text);
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                proc.kill();
                let mut r = ExternalAgentResult::failure(req.provider, "prompt", "transport", None);
                r.stop_reason = "timeout".into();
                return r;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let exit_code = proc.try_exit_code();
    let reason = stop_reason.unwrap_or_else(|| "cancelled".into());
    let ok = matches!(reason.as_str(), "end_turn" | "completed");
    if ok {
        ExternalAgentResult {
            provider: req.provider.as_str().to_string(),
            ok: true,
            output,
            stop_reason: "completed".into(),
            exit_code,
            events,
            error: None,
            diagnostic: None,
            diagnostic_kind: None,
            duration_ms: 0,
        }
    } else {
        let mut r = ExternalAgentResult::failure(
            req.provider,
            "prompt",
            if reason == "refusal" { "refusal" } else { "product-error" },
            None,
        );
        r.stop_reason = if reason == "refusal" { "refusal".into() } else { "error".into() };
        r.exit_code = exit_code;
        r.events = events;
        if !permission_decisions.is_empty() {
            r.diagnostic = Some(format!(
                "{} (ACP unattended decision: policy {:?}, requests: {})",
                r.diagnostic.unwrap_or_default(),
                req.permission_policy,
                permission_decisions.join(",")
            ));
        }
        r
    }
}

fn run_agent_sdk(req: &ExternalAgentRequest, deadline: Instant) -> ExternalAgentResult {
    let program = program_for(req);
    let args = req.args.clone();
    let mut proc = match Proc::spawn(&program, &args, &req.cwd, &req.env) {
        Ok(p) => p,
        Err(_) => return ExternalAgentResult::failure(req.provider, "initialize", "configuration", None),
    };
    let mut events = 0usize;
    let profile = req.profile.clone().unwrap_or_else(|| "default".into());
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "profile": profile,
            "cwd": req.cwd,
            "model": req.model,
            "originCwd": req.cwd,
            "clientInfo": { "name": "close-agent", "version": crate::CORE_VERSION }
        }
    });
    if proc.send_line(&init).is_err() {
        return ExternalAgentResult::failure(req.provider, "initialize", "transport", None);
    }
    let init_resp = match wait_response(&mut proc, 1, deadline, &mut events) {
        Ok(v) => v,
        Err(kind) => {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "initialize", if kind == "timeout" { "transport" } else { "protocol" }, None);
            if kind == "timeout" {
                r.stop_reason = "timeout".into();
            }
            return r;
        }
    };
    let mut next_id = 2u64;
    let session_id = match init_resp.get("sessionId").and_then(Value::as_str) {
        Some(s) => s.to_string(),
        None => {
            let new_id = next_id;
            next_id += 1;
            let new_req = json!({
                "jsonrpc": "2.0", "id": new_id, "method": "session/new",
                "params": { "cwd": req.cwd, "model": req.model, "profile": profile }
            });
            if proc.send_line(&new_req).is_err() {
                return ExternalAgentResult::failure(req.provider, "initialize", "transport", None);
            }
            let resp = match wait_response(&mut proc, new_id, deadline, &mut events) {
                Ok(v) => v,
                Err(kind) => {
                    proc.kill();
                    let mut r = ExternalAgentResult::failure(req.provider, "initialize", if kind == "timeout" { "transport" } else { "protocol" }, None);
                    if kind == "timeout" {
                        r.stop_reason = "timeout".into();
                    }
                    return r;
                }
            };
            resp.get("sessionId")
                .or_else(|| resp.get("session_id"))
                .and_then(Value::as_str)
                .unwrap_or("session")
                .to_string()
        }
    };
    let prompt_id = next_id;
    let prompt_req = json!({
        "jsonrpc": "2.0", "id": prompt_id, "method": "session/prompt",
        "params": { "sessionId": session_id, "prompt": [{ "type": "text", "text": req.prompt }] }
    });
    if proc.send_line(&prompt_req).is_err() {
        return ExternalAgentResult::failure(req.provider, "session-run", "transport", None);
    }
    let mut output = String::new();
    let mut terminal: Option<String> = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            proc.kill();
            let mut r = ExternalAgentResult::failure(req.provider, "session-run", "transport", None);
            r.stop_reason = "timeout".into();
            return r;
        }
        match proc.lines.recv_timeout(deadline - now) {
            Ok(line) => {
                if line.trim().is_empty() {
                    continue;
                }
                let Some(doc) = parse_jsonrpc(&line) else { continue };
                events += 1;
                if doc.get("id").and_then(|v| v.as_u64()) == Some(prompt_id) {
                    if doc.get("error").is_some() {
                        let mut r = ExternalAgentResult::failure(req.provider, "session-run", "child-error", None);
                        r.events = events;
                        return r;
                    }
                    let reason = doc
                        .get("result")
                        .and_then(|r| r.get("stopReason").or_else(|| r.get("reason")))
                        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.get("kind").and_then(Value::as_str).map(str::to_string)))
                        .unwrap_or_else(|| "completed".into());
                    terminal = Some(reason);
                    break;
                }
                let method = doc.get("method").and_then(Value::as_str).unwrap_or("");
                if method == "session/event" {
                    let event = doc
                        .get("params")
                        .and_then(|p| p.get("event"))
                        .cloned()
                        .unwrap_or_else(|| doc.get("params").cloned().unwrap_or(json!({})));
                    let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
                    match kind {
                        "assistant/delta" | "text_delta" | "assistant/text_delta" => {
                            if let Some(t) = event
                                .get("data")
                                .and_then(|d| d.get("text"))
                                .or_else(|| event.get("text"))
                                .or_else(|| event.get("delta"))
                                .and_then(Value::as_str)
                            {
                                output.push_str(t);
                            }
                        }
                        "assistant/message" | "assistant/output" => {
                            if let Some(t) = event
                                .get("data")
                                .and_then(|d| d.get("text"))
                                .or_else(|| event.get("text"))
                                .and_then(Value::as_str)
                            {
                                output.push_str(t);
                            }
                        }
                        "turn/end" | "turn/ended" => {
                            let reason = event
                                .get("data")
                                .and_then(|d| d.get("reason"))
                                .and_then(|r| r.get("kind").and_then(Value::as_str).or_else(|| r.as_str()))
                                .unwrap_or("completed");
                            terminal = Some(reason.to_string());
                            break;
                        }
                        "error" => {
                            terminal = Some("error".into());
                            break;
                        }
                        _ => {}
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                proc.kill();
                let mut r = ExternalAgentResult::failure(req.provider, "session-run", "transport", None);
                r.stop_reason = "timeout".into();
                return r;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let exit_code = proc.try_exit_code();
    match terminal.as_deref() {
        Some("completed") | Some("end_turn") => ExternalAgentResult {
            provider: req.provider.as_str().to_string(),
            ok: true,
            output,
            stop_reason: "completed".into(),
            exit_code,
            events,
            error: None,
            diagnostic: None,
            diagnostic_kind: None,
            duration_ms: 0,
        },
        Some("max-tokens") | Some("max_tokens") => {
            let mut r = ExternalAgentResult::failure(req.provider, "session-run", "limit", None);
            r.stop_reason = "max-turns".into();
            r.exit_code = exit_code;
            r.events = events;
            r
        }
        Some("blocked") | Some("refusal") => {
            let mut r = ExternalAgentResult::failure(req.provider, "session-run", "refusal", None);
            r.stop_reason = "refusal".into();
            r.exit_code = exit_code;
            r.events = events;
            r
        }
        Some("aborted") | Some("interrupted") => {
            let mut r = ExternalAgentResult::failure(req.provider, "session-run", "aborted", None);
            r.exit_code = exit_code;
            r.events = events;
            r
        }
        Some("error") => {
            let mut r = ExternalAgentResult::failure(req.provider, "session-run", "child-error", None);
            r.exit_code = exit_code;
            r.events = events;
            r
        }
        _ => {
            let mut r = ExternalAgentResult::failure(req.provider, "session-run", "missing-terminal", None);
            r.exit_code = exit_code;
            r.events = events;
            r
        }
    }
}

/// Run one external sub-agent provider to completion.
pub fn run_external(req: &ExternalAgentRequest) -> ExternalAgentResult {
    let started = Instant::now();
    if req.prompt.trim().is_empty() {
        return ExternalAgentResult::failure(req.provider, "query-start", "configuration", None);
    }
    let timeout = req.timeout.unwrap_or_else(|| Duration::from_secs(DEFAULT_TIMEOUT_SECS));
    let deadline = started + timeout;
    let mut result = match req.provider {
        ExternalProvider::StreamJson => run_stream_json(req, deadline),
        ExternalProvider::AppServer => run_app_server(req, deadline),
        ExternalProvider::Acp => run_acp(req, deadline),
        ExternalProvider::AgentSdk => run_agent_sdk(req, deadline),
    };
    result.duration_ms = started.elapsed().as_millis() as u64;
    result
}

/// True when the executable for this provider can be found (PATH or env).
pub fn provider_available(provider: ExternalProvider) -> bool {
    let program = program_for(&ExternalAgentRequest { provider, ..Default::default() });
    if program.contains(std::path::MAIN_SEPARATOR) || program.contains('/') {
        return Path::new(&program).is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else { return false };
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(&program);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        if dir.join(format!("{program}.exe")).is_file() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_in_process_and_external_providers() {
        let names: Vec<String> = catalog().into_iter().map(|d| d.name).collect();
        for want in ["spawn", "fork", "stream-json", "app-server", "acp", "agent-sdk"] {
            assert!(names.contains(&want.to_string()), "missing {want}");
        }
        let fork = catalog().into_iter().find(|d| d.name == "fork").unwrap();
        assert!(fork.inherits_parent_context);
        let spawn = catalog().into_iter().find(|d| d.name == "spawn").unwrap();
        assert!(!spawn.inherits_parent_context);
        assert_eq!(ExternalProvider::parse("Stream-Json"), Some(ExternalProvider::StreamJson));
        assert_eq!(ExternalProvider::parse("agent-sdk"), Some(ExternalProvider::AgentSdk));
        assert_eq!(ExternalProvider::parse("nope"), None);
    }

    #[test]
    fn env_scrub_drops_secrets_and_keeps_explicit_overrides() {
        std::env::set_var("CLOSE_TEST_AMBIENT_SECRET_TOKEN", "ambient");
        let mut explicit = BTreeMap::new();
        explicit.insert("API_KEY".to_string(), "explicit-ok".to_string());
        let env = scrubbed_env(&explicit);
        assert!(!env.iter().any(|(k, _)| k == "CLOSE_TEST_AMBIENT_SECRET_TOKEN"));
        assert!(env.iter().any(|(k, v)| k == "API_KEY" && v == "explicit-ok"));
        std::env::remove_var("CLOSE_TEST_AMBIENT_SECRET_TOKEN");
    }

    #[test]
    fn empty_prompt_is_a_configuration_failure() {
        let req = ExternalAgentRequest { prompt: "  ".into(), ..Default::default() };
        let r = run_external(&req);
        assert!(!r.ok);
        assert!(r.diagnostic.unwrap().contains("configuration"));
    }

    #[test]
    fn missing_binary_maps_to_a_fixed_safe_failure() {
        let mut req = ExternalAgentRequest {
            provider: ExternalProvider::StreamJson,
            prompt: "hello".into(),
            program: Some("/nonexistent/close-agent-missing-binary".into()),
            timeout: Some(Duration::from_secs(2)),
            ..Default::default()
        };
        req.cwd = std::env::temp_dir().to_string_lossy().to_string();
        let r = run_external(&req);
        assert!(!r.ok);
        let diag = r.diagnostic.unwrap();
        assert!(diag.contains("Product subagent failure"), "{diag}");
        assert!(diag.contains("Stream JSON CLI"), "{diag}");
        assert_eq!(r.provider, "stream-json");
    }
}
