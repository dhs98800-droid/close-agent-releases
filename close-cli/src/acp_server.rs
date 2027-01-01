//! close acp: Agent Client Protocol server over JSON-RPC stdio (v3.2).
//!
//! Automation-only bridge aligned with Agent Runtime packages/acp:
//! initialize, authenticate, session/new, session/list, session/resume,
//! session/close, session/set_config_option, session/prompt, and the
//! session/cancel notification. Turns stream session/update notifications
//! (agent_message_chunk, agent_thought_chunk, tool_call, tool_call_update) and
//! one-shot approvals travel over session/request_permission.

use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::headless::{self, ProviderOverrides, RunEvent, SessionTarget, TurnOptions};
use crate::jsonrpc::{RpcContext, RpcError, RpcServer};

const ACP_PROTOCOL_VERSION: u64 = 1;
const AGENT_NAME: &str = "close-agent-acp";

#[derive(Clone, Debug)]
pub struct AcpDefaults {
    pub provider: String,
    pub model: String,
    pub cwd: String,
}

impl Default for AcpDefaults {
    fn default() -> Self {
        Self {
            provider: "auto".to_string(),
            model: String::new(),
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
        }
    }
}

struct AcpSession {
    id: String,
    cwd: Mutex<String>,
    provider: Mutex<Option<String>>,
    model: Mutex<Option<String>>,
    effort: Mutex<Option<String>>,
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    running: AtomicBool,
}

impl AcpSession {
    fn new(id: String, cwd: String) -> Self {
        Self {
            id,
            cwd: Mutex::new(cwd),
            provider: Mutex::new(None),
            model: Mutex::new(None),
            effort: Mutex::new(None),
            cancel: Mutex::new(None),
            running: AtomicBool::new(false),
        }
    }
}

struct AcpState {
    defaults: AcpDefaults,
    sessions: Mutex<HashMap<String, Arc<AcpSession>>>,
    ctx: Mutex<Option<RpcContext>>,
}

impl AcpState {
    fn ctx(&self) -> Option<RpcContext> {
        self.ctx.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn set_ctx(&self, ctx: &RpcContext) {
        let mut g = self.ctx.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(ctx.clone());
        }
    }
    fn session(&self, id: &str) -> Option<Arc<AcpSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
    fn notify_update(&self, session_id: &str, update: Value) {
        if let Some(ctx) = self.ctx() {
            let _ = ctx.notify(
                "session/update",
                json!({ "sessionId": session_id, "update": update }),
            );
        }
    }
}

pub fn run(defaults: AcpDefaults) -> anyhow::Result<()> {
    let state = Arc::new(AcpState {
        defaults,
        sessions: Mutex::new(HashMap::new()),
        ctx: Mutex::new(None),
    });
    let state_req = state.clone();
    let on_request: Arc<dyn Fn(&str, Value, &RpcContext) -> Result<Value, RpcError> + Send + Sync> =
        Arc::new(move |method, params, ctx| {
            state_req.set_ctx(ctx);
            dispatch(&state_req, method, params, ctx)
        });
    let state_notif = state.clone();
    let on_notification: Arc<dyn Fn(&str, Value, &RpcContext) + Send + Sync> =
        Arc::new(move |method, params, ctx| {
            state_notif.set_ctx(ctx);
            if method == "session/cancel" {
                if let Some(id) = params.get("sessionId").and_then(|v| v.as_str()) {
                    if let Some(session) = state_notif.session(id) {
                        let flag = session.cancel.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(flag) = flag {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
        });
    let eof_state = state.clone();
    let mut server = RpcServer::new(
        Box::new(BufReader::new(std::io::stdin())),
        Box::new(std::io::stdout()),
        on_request,
        on_notification,
    )
    .with_on_eof(move || {
        let sessions: Vec<Arc<AcpSession>> = eof_state
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for session in sessions {
            if let Some(flag) = session.cancel.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    })
    .with_eof_wait(Duration::from_secs(2));
    server.run();
    Ok(())
}

fn dispatch(state: &Arc<AcpState>, method: &str, params: Value, ctx: &RpcContext) -> Result<Value, RpcError> {
    match method {
        "initialize" => Ok(initialize()),
        "authenticate" => Ok(json!({})),
        "session/new" => session_new(state, params),
        "session/list" => session_list(state, params),
        "session/resume" => session_resume(state, params),
        "session/close" => session_close(state, params),
        "session/set_config_option" | "session/setConfigOption" | "session/set_model" => {
            set_config_option(state, params)
        }
        "session/prompt" => session_prompt(state, params, ctx),
        other => Err(RpcError::method_not_found(other)),
    }
}

fn initialize() -> Value {
    json!({
        "protocolVersion": ACP_PROTOCOL_VERSION,
        "agentInfo": { "name": AGENT_NAME, "version": env!("CARGO_PKG_VERSION") },
        "agentCapabilities": {
            "promptCapabilities": { "image": false, "audio": false, "embeddedContext": false },
            "sessionCapabilities": { "close": {}, "list": {}, "resume": {} }
        },
        "authMethods": []
    })
}

fn canonical_dir(raw: &str) -> Result<PathBuf, RpcError> {
    if raw.trim().is_empty() {
        return Err(RpcError::invalid_params("cwd must be a non-empty absolute path"));
    }
    if !std::path::Path::new(raw).is_absolute() {
        return Err(RpcError::invalid_params(format!(
            "cwd must be an absolute path: {raw}"
        )));
    }
    let p = std::fs::canonicalize(raw)
        .map_err(|e| RpcError::invalid_params(format!("cwd is not accessible: {e}")))?;
    if !p.is_dir() {
        return Err(RpcError::invalid_params("cwd must be a directory"));
    }
    Ok(p)
}

fn validate_mcp_servers(params: &Value) -> Result<(), RpcError> {
    if let Some(arr) = params.get("mcpServers").and_then(|v| v.as_array()) {
        if !arr.is_empty() {
            return Err(RpcError::invalid_params(
                "per-session MCP servers are not advertised by close acp; configure servers in close mcp.json instead",
            ));
        }
    }
    Ok(())
}

fn model_value(provider: &str, model: &str) -> String {
    serde_json::to_string(&json!([provider, model])).unwrap_or_else(|_| format!("[{provider},{model}]"))
}

fn catalog() -> Vec<(String, String)> {
    let cfg = close_core::config::Config::load_auto();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |p: String, m: String| {
        if !p.is_empty() && !m.is_empty() && !out.iter().any(|(a, b)| a == &p && b == &m) {
            out.push((p, m));
        }
    };
    if let Some(m) = &cfg.model {
        push("user-model".to_string(), m.model_name.clone());
    }
    for prof in &cfg.profiles {
        push(prof.name.clone(), prof.model.clone());
    }
    for pc in &cfg.providers {
        push(pc.id.clone(), pc.model.clone());
    }
    out
}

fn effective_selection(state: &AcpState, session: &AcpSession) -> (String, String) {
    let provider_override = session.provider.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let model_override = session.model.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let provider = provider_override.unwrap_or_else(|| state.defaults.provider.clone());
    if provider != "auto" {
        let cat = catalog();
        let model = model_override
            .or_else(|| {
                if !state.defaults.model.is_empty() {
                    Some(state.defaults.model.clone())
                } else {
                    None
                }
            })
            .or_else(|| cat.iter().find(|(p, _)| p == &provider).map(|(_, m)| m.clone()))
            .unwrap_or_else(|| {
                if provider == "mock" {
                    "mock-model".to_string()
                } else {
                    "default".to_string()
                }
            });
        return (provider, model);
    }
    if let Some(m) = model_override {
        let cat = catalog();
        let p = cat
            .iter()
            .find(|(_, mm)| mm == &m)
            .map(|(p, _)| p.clone())
            .unwrap_or_else(|| "user-model".to_string());
        return (p, m);
    }
    if !state.defaults.model.is_empty() {
        let cat = catalog();
        if let Some((p, _)) = cat.iter().find(|(_, m)| m == &state.defaults.model) {
            return (p.clone(), state.defaults.model.clone());
        }
        return ("user-model".to_string(), state.defaults.model.clone());
    }
    if let Some(hit) = catalog().into_iter().next() {
        return hit;
    }
    ("mock".to_string(), "mock-model".to_string())
}

fn config_options(state: &AcpState, session: &AcpSession) -> Vec<Value> {
    let cat = catalog();
    let (cur_p, cur_m) = effective_selection(state, session);
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    let mut add = |p: &str, m: &str| {
        let value = model_value(p, m);
        let entry = json!({ "value": value, "name": m });
        if let Some(g) = groups.iter_mut().find(|(name, _)| name == p) {
            if !g.1.iter().any(|o| o["value"] == value) {
                g.1.push(entry);
            }
        } else {
            groups.push((p.to_string(), vec![entry]));
        }
    };
    for (p, m) in &cat {
        add(p, m);
    }
    add(&cur_p, &cur_m);
    if state.defaults.provider == "mock" {
        add("mock", "mock-model");
    }
    let model_options: Vec<Value> = groups
        .into_iter()
        .filter(|(_, opts)| !opts.is_empty())
        .map(|(name, options)| json!({ "group": name, "name": name, "options": options }))
        .collect();
    let current_value = model_value(&cur_p, &cur_m);
    let effort = session
        .effort
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    vec![
        json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": current_value,
            "options": model_options,
        }),
        json!({
            "id": "reasoning_effort",
            "name": "Reasoning effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": effort,
            "options": [
                { "value": "", "name": "Provider default" },
                { "value": "off", "name": "Off" },
                { "value": "low", "name": "Low" },
                { "value": "medium", "name": "Medium" },
                { "value": "high", "name": "High" },
                { "value": "max", "name": "Max" }
            ],
        }),
    ]
}

fn session_new(state: &Arc<AcpState>, params: Value) -> Result<Value, RpcError> {
    let cwd_raw = params
        .get("cwd")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError::invalid_params("session/new requires cwd"))?;
    let cwd = canonical_dir(cwd_raw)?;
    validate_mcp_servers(&params)?;
    let cwd_str = cwd.to_string_lossy().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let db = close_gui::db::Db::open().map_err(RpcError::from)?;
    let ts = close_gui::now_iso();
    db.create_session(&id, &format!("ACP {}", &id[..8]), &ts)
        .map_err(RpcError::from)?;
    db.set_session_cwd(&id, &cwd_str).map_err(RpcError::from)?;
    let session = Arc::new(AcpSession::new(id.clone(), cwd_str));
    state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), session.clone());
    Ok(json!({
        "sessionId": id,
        "configOptions": config_options(state, &session),
    }))
}

fn session_resume(state: &Arc<AcpState>, params: Value) -> Result<Value, RpcError> {
    let id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RpcError::invalid_params("session/resume requires sessionId"))?
        .to_string();
    let cwd_raw = params
        .get("cwd")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError::invalid_params("session/resume requires cwd"))?;
    let cwd = canonical_dir(cwd_raw)?;
    validate_mcp_servers(&params)?;
    if state.session(&id).is_some() {
        return Err(RpcError::invalid_params(format!(
            "session is already active: {id}"
        )));
    }
    let db = close_gui::db::Db::open().map_err(RpcError::from)?;
    let exists = db.session_exists(&id).map_err(RpcError::from)?;
    if !exists {
        return Err(RpcError::invalid_params(format!(
            "session is not resumable: {id}"
        )));
    }
    let recorded = db.session_cwd(&id).map_err(RpcError::from)?;
    let cwd_str = cwd.to_string_lossy().to_string();
    match recorded {
        Some(prev) if prev != cwd_str => {
            return Err(RpcError::invalid_params(format!(
                "session cwd does not match: {cwd_raw} (recorded {prev})"
            )));
        }
        None => {
            return Err(RpcError::invalid_params(format!(
                "session is not resumable: {id} (no working directory recorded)"
            )));
        }
        _ => {}
    }
    let session = Arc::new(AcpSession::new(id.clone(), cwd_str));
    state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, session.clone());
    Ok(json!({ "configOptions": config_options(state, &session) }))
}

fn session_list(state: &Arc<AcpState>, params: Value) -> Result<Value, RpcError> {
    if let Some(cwd) = params.get("cwd").and_then(|v| v.as_str()) {
        if !std::path::Path::new(cwd).is_absolute() {
            return Err(RpcError::invalid_params(format!(
                "cwd must be an absolute path: {cwd}"
            )));
        }
    }
    let filter_cwd = match params.get("cwd").and_then(|v| v.as_str()) {
        Some(c) => Some(
            std::fs::canonicalize(c)
                .unwrap_or_else(|_| PathBuf::from(c))
                .to_string_lossy()
                .to_string(),
        ),
        None => None,
    };
    let offset = match params.get("cursor").and_then(|v| v.as_str()) {
        None => 0usize,
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .map_err(|_| RpcError::invalid_params(format!("invalid cursor: {raw}")))?,
    };
    let db = close_gui::db::Db::open().map_err(RpcError::from)?;
    let active: Vec<String> = state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    let mut rows = db.list_sessions().map_err(RpcError::from)?;
    rows.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    let page_size = 100usize;
    let mut entries: Vec<(String, String)> = Vec::new();
    for row in rows {
        if active.iter().any(|a| a == &row.id) {
            continue;
        }
        let Some(cwd) = db.session_cwd(&row.id).map_err(RpcError::from)? else {
            continue;
        };
        if let Some(filter) = &filter_cwd {
            if &cwd != filter {
                continue;
            }
        }
        entries.push((row.id, cwd));
    }
    let page: Vec<Value> = entries
        .iter()
        .skip(offset)
        .take(page_size)
        .map(|(id, cwd)| json!({ "sessionId": id, "cwd": cwd }))
        .collect();
    let mut out = json!({ "sessions": page });
    if offset + page_size < entries.len() {
        out["nextCursor"] = json!((offset + page_size).to_string());
    }
    Ok(out)
}

fn session_close(state: &Arc<AcpState>, params: Value) -> Result<Value, RpcError> {
    let id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RpcError::invalid_params("session/close requires sessionId"))?
        .to_string();
    let session = state
        .session(&id)
        .ok_or_else(|| RpcError::invalid_params(format!("unknown session: {id}")))?;
    if let Some(flag) = session.cancel.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        flag.store(true, Ordering::SeqCst);
    }
    state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    Ok(json!({}))
}

fn set_config_option(state: &Arc<AcpState>, params: Value) -> Result<Value, RpcError> {
    let id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RpcError::invalid_params("session/set_config_option requires sessionId"))?
        .to_string();
    let session = state
        .session(&id)
        .ok_or_else(|| RpcError::invalid_params(format!("unknown session: {id}")))?;
    let config_id = params
        .get("configId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError::invalid_params("set_config_option requires configId"))?;
    let value = params
        .get("value")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError::invalid_params("set_config_option value must be a string"))?;
    match config_id {
        "model" => {
            let parsed: Value = serde_json::from_str(value)
                .map_err(|_| RpcError::invalid_params(format!("unknown model option: {value}")))?;
            let pair = parsed
                .as_array()
                .filter(|a| a.len() == 2)
                .and_then(|a| Some((a[0].as_str()?.to_string(), a[1].as_str()?.to_string())))
                .ok_or_else(|| RpcError::invalid_params(format!("unknown model option: {value}")))?;
            *session.provider.lock().unwrap_or_else(|e| e.into_inner()) = Some(pair.0);
            *session.model.lock().unwrap_or_else(|e| e.into_inner()) = Some(pair.1);
        }
        "reasoning_effort" => {
            let ok = ["", "off", "low", "medium", "high", "max"].contains(&value);
            if !ok {
                return Err(RpcError::invalid_params(format!(
                    "unknown reasoning effort: {value}"
                )));
            }
            *session.effort.lock().unwrap_or_else(|e| e.into_inner()) = Some(value.to_string());
        }
        other => {
            return Err(RpcError::invalid_params(format!(
                "unknown session config option: {other}"
            )));
        }
    }
    Ok(json!({ "configOptions": config_options(state, &session) }))
}

fn parse_prompt_blocks(params: &Value) -> Result<String, RpcError> {
    let blocks = params
        .get("prompt")
        .and_then(|v| v.as_array())
        .ok_or_else(|| RpcError::invalid_params("session/prompt requires a prompt block array"))?;
    let mut text = String::new();
    for block in blocks {
        match block.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                let t = block
                    .get("text")
                    .and_then(|t| t.as_str())
                    .ok_or_else(|| RpcError::invalid_params("text block needs a string text"))?;
                text.push_str(t);
            }
            Some("resource_link") => {
                let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("resource");
                let uri = block.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                text.push_str(&format!("\n[resource_link name={name:?} uri={uri:?}]\n"));
            }
            Some("image") => {
                return Err(RpcError::invalid_params(
                    "inline image prompts were not advertised by this connection",
                ));
            }
            Some("audio") => {
                return Err(RpcError::invalid_params("audio prompt content is not supported"));
            }
            Some("resource") => {
                return Err(RpcError::invalid_params(
                    "embedded resource prompt content is not supported",
                ));
            }
            Some(other) => {
                return Err(RpcError::invalid_params(format!(
                    "unsupported ACP prompt content type '{other}'"
                )));
            }
            None => return Err(RpcError::invalid_params("prompt block needs a type")),
        }
    }
    if text.trim().is_empty() {
        return Err(RpcError::invalid_params("empty prompt"));
    }
    Ok(text)
}

fn session_prompt(state: &Arc<AcpState>, params: Value, ctx: &RpcContext) -> Result<Value, RpcError> {
    let id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RpcError::invalid_params("session/prompt requires sessionId"))?
        .to_string();
    let session = state
        .session(&id)
        .ok_or_else(|| RpcError::invalid_params(format!("unknown session: {id}")))?;
    let task = parse_prompt_blocks(&params)?;
    if session
        .running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(RpcError::invalid_params(
            "a prompt is already in flight for this session",
        ));
    }
    let cancel = Arc::new(AtomicBool::new(false));
    *session.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());

    let (provider, model) = effective_selection(state, &session);
    let effort_sel = session.effort.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // v4.0.4: absent effort follows the user's config/profile; an explicit
    // "off" is an explicit override.
    let (reasoning, reasoning_effort, reasoning_explicit) = match effort_sel.as_deref() {
        None | Some("") => (false, None, false),
        Some("off") => (false, None, true),
        Some(level) => (
            true,
            close_core::config::ReasoningEffort::parse(level),
            true,
        ),
    };
    let cwd = session.cwd.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let turn_id = format!("turn_{}", uuid::Uuid::new_v4().simple());

    // One-shot permission requests: ACP clients answer session/request_permission.
    let approval_router: close_core::approval::ApprovalRouter = {
        let ctx = ctx.clone();
        let session_id = id.clone();
        Arc::new(move |view: &close_core::approval::ApprovalView| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let wait_secs = view.expires_at.saturating_sub(now).clamp(5, 600);
            let request = json!({
                "sessionId": session_id,
                "toolCall": { "toolCallId": view.tool_call_id },
                "options": [
                    { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" }
                ],
            });
            let decision = match ctx.request("session/request_permission", request, Duration::from_secs(wait_secs)) {
                Ok(v) => {
                    let outcome = v.get("outcome").cloned().unwrap_or_else(|| v.clone());
                    match outcome.get("outcome").and_then(|o| o.as_str()) {
                        Some("cancelled") => close_core::approval::Decision::Cancelled,
                        Some("selected") => {
                            if outcome.get("optionId").and_then(|o| o.as_str()) == Some("allow-once") {
                                close_core::approval::Decision::Approve
                            } else {
                                close_core::approval::Decision::Deny
                            }
                        }
                        _ => close_core::approval::Decision::Deny,
                    }
                }
                Err(_) => close_core::approval::Decision::Deny,
            };
            let _ = close_core::approval::resolve(&view.approval_id, decision);
        })
    };

    let opts = TurnOptions {
        cwd: PathBuf::from(&cwd),
        task,
        session: SessionTarget::Ensure { id: id.clone(), title: None },
        provider,
        overrides: ProviderOverrides {
            wire: None,
            base_url: None,
            model: if model.is_empty() { None } else { Some(model.clone()) },
        },
        steps: 30,
        reasoning,
        reasoning_explicit,
        reasoning_effort,
        max_tokens: None,
        trace: false,
        sandbox: None,
        intercept: None,
        add_dirs: Vec::new(),
        temperature: None,
        output_schema: None,
        prompt_mode: close_core::atelier_prompts::PromptMode::Normal,
        turn_id: Some(turn_id.clone()),
        ask_router: None,
        approval_router: Some(approval_router),
        // v5.3.1: protocol front ends do not expose the worktree flag.
        worktree: None,
    };

    let state_emit = state.clone();
    let sid_emit = id.clone();
    let tid_emit = turn_id.clone();
    let message_id = format!("msg-{}", &tid_emit[..tid_emit.len().min(12)]);
    let emit: Arc<dyn Fn(RunEvent) + Send + Sync> = Arc::new(move |ev| match ev {
        RunEvent::TextDelta { delta, .. } => {
            state_emit.notify_update(
                &sid_emit,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message_id,
                    "content": { "type": "text", "text": delta },
                }),
            );
        }
        RunEvent::ReasoningDelta { delta, .. } => {
            state_emit.notify_update(
                &sid_emit,
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": message_id,
                    "content": { "type": "text", "text": delta },
                }),
            );
        }
        RunEvent::ToolStarted { call_id, name, args, .. } => {
            let raw: Value = serde_json::from_str(&args).unwrap_or(Value::String(args.clone()));
            state_emit.notify_update(
                &sid_emit,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": call_id,
                    "title": name,
                    "kind": "other",
                    "status": "in_progress",
                    "rawInput": raw,
                }),
            );
        }
        RunEvent::ToolFinished { call_id, ok, result, .. } => {
            let text: String = result.chars().take(8000).collect();
            let tr_status = if ok { "completed" } else { "failed" };
            state_emit.notify_update(
                &sid_emit,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": tr_status,
                    "content": [{
                        "type": "content",
                        "content": { "type": "text", "text": text }
                    }],
                }),
            );
        }
        _ => {}
    });

    let result = headless::run_turn(&opts, emit, cancel);
    session.running.store(false, Ordering::SeqCst);
    *session.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;

    match result {
        Ok(turn) => {
            let stop_reason = if turn.cancelled {
                "cancelled"
            } else if matches!(turn.outcome.outcome, close_core::agent::TurnOutcome::Truncated) {
                "max_tokens"
            } else {
                "end_turn"
            };
            Ok(json!({ "stopReason": stop_reason }))
        }
        Err(e) => Err(RpcError::internal(format!("turn failed: {e:#}"))),
    }
}
