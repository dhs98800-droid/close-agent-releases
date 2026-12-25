//! v3.1.2 — webhook rules, generic HTTP triggers and durable notifications.
//!
//! Mirrors Agent Runtime's packages/experimental/webhook runtime seam: a
//! registry of trusted rules plus built-in actions (create a Session, send a
//! chat message into a Session, run a workflow definition, create a goal, or
//! raise a notification). Provider authentication belongs to adapters; this
//! module owns the rule store, HMAC-SHA256 request verification, event
//! filtering, template rendering, dispatch receipts and a durable notification
//! centre shared by the GUI, CLI and TUI.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{load_json, new_id, now_ms, save_json, subdir, with_file_lock};

pub const WEBHOOK_STORE_VERSION: u32 = 1;
pub const MAX_NOTIFICATIONS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookError {
    pub code: String,
    pub message: String,
}

impl WebhookError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
}

impl std::fmt::Display for WebhookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for WebhookError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WebhookAction {
    /// Open a new conversation and start its first turn.
    CreateSession {
        #[serde(default)]
        title: String,
        prompt: String,
    },
    /// Deliver a message into an existing conversation.
    Chat { session_id: String, prompt: String },
    /// Run a named workflow definition with the payload as args.
    Workflow {
        name: String,
        #[serde(default)]
        args: Value,
    },
    /// Create (or update) a session goal from the payload.
    Goal {
        #[serde(default)]
        session_id: String,
        objective: String,
        #[serde(default)]
        max_rounds: Option<u32>,
    },
    /// Record a durable notification only (no model turn).
    Notify {
        #[serde(default)]
        title: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WebhookRule {
    pub id: String,
    pub name: String,
    /// Optional shared secret: when present every delivery must carry a valid
    /// X-Close-Signature: sha256=<hex> HMAC over the raw request body.
    #[serde(default)]
    pub secret: Option<String>,
    /// Optional X-Close-Event filter (exact match).
    #[serde(default)]
    pub event_filter: Option<String>,
    pub action: WebhookAction,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub last_triggered_ms: Option<i64>,
    #[serde(default)]
    pub trigger_count: u64,
}

fn default_true() -> bool {
    true
}

impl WebhookRule {
    /// Public/CLI/GUI view: never leaks the secret value.
    pub fn public_value(&self) -> Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "hasSecret": self.secret.as_ref().map(|s| !s.is_empty()).unwrap_or(false),
            "eventFilter": self.event_filter,
            "action": self.action,
            "enabled": self.enabled,
            "createdAtMs": self.created_at_ms,
            "updatedAtMs": self.updated_at_ms,
            "lastTriggeredMs": self.last_triggered_ms,
            "triggerCount": self.trigger_count,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookNotification {
    pub id: String,
    #[serde(default)]
    pub rule_id: String,
    #[serde(default)]
    pub rule_name: String,
    pub title: String,
    pub message: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub action: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RuleStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    rules: Vec<WebhookRule>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NoticeStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    notifications: Vec<WebhookNotification>,
}

pub fn rules_path() -> PathBuf {
    subdir("webhooks").join("rules.json")
}
pub fn notices_path() -> PathBuf {
    subdir("webhooks").join("notifications.json")
}

// ---------------------------------------------------------------------------
// HMAC-SHA256 (RFC 2104) over sha2 — no extra dependency, platform neutral
// ---------------------------------------------------------------------------

pub fn hmac_sha256_hex(secret: &[u8], body: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut key = if secret.len() > BLOCK {
        Sha256::digest(secret).to_vec()
    } else {
        secret.to_vec()
    };
    key.resize(BLOCK, 0);
    let mut ipad = Vec::with_capacity(BLOCK);
    let mut opad = Vec::with_capacity(BLOCK);
    for b in &key {
        ipad.push(b ^ 0x36);
        opad.push(b ^ 0x5c);
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(body);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    let out = outer.finalize();
    let mut hex = String::with_capacity(out.len() * 2);
    for b in out {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Produce the header value a sender should send: sha256=<hex>.
pub fn sign_body(secret: &str, body: &[u8]) -> String {
    format!("sha256={}", hmac_sha256_hex(secret.as_bytes(), body))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verify X-Close-Signature (sha256=<hex> or bare <hex>).
pub fn verify_signature(secret: &str, body: &[u8], header: &str) -> bool {
    let supplied = header.trim();
    let hex = supplied
        .strip_prefix("sha256=")
        .or_else(|| supplied.strip_prefix("SHA256="))
        .unwrap_or(supplied)
        .trim()
        .to_ascii_lowercase();
    let expected = hmac_sha256_hex(secret.as_bytes(), body);
    constant_time_eq(hex.as_bytes(), expected.as_bytes())
}

// ---------------------------------------------------------------------------
// Rule CRUD
// ---------------------------------------------------------------------------

fn validate_action(action: &mut WebhookAction) -> Result<(), WebhookError> {
    match action {
        WebhookAction::CreateSession { title, prompt } => {
            if prompt.trim().is_empty() {
                return Err(WebhookError::new("invalid_action", "create_session requires a non-empty prompt"));
            }
            if title.trim().is_empty() {
                *title = "Webhook session".into();
            }
        }
        WebhookAction::Chat { session_id, prompt } => {
            if session_id.trim().is_empty() {
                return Err(WebhookError::new("invalid_action", "chat requires a non-empty session_id"));
            }
            if prompt.trim().is_empty() {
                return Err(WebhookError::new("invalid_action", "chat requires a non-empty prompt"));
            }
        }
        WebhookAction::Workflow { name, .. } => {
            if name.trim().is_empty() {
                return Err(WebhookError::new("invalid_action", "workflow requires a definition name"));
            }
        }
        WebhookAction::Goal { objective, .. } => {
            if objective.trim().is_empty() {
                return Err(WebhookError::new("invalid_action", "goal requires a non-empty objective"));
            }
        }
        WebhookAction::Notify { title, message } => {
            if message.trim().is_empty() {
                return Err(WebhookError::new("invalid_action", "notify requires a non-empty message"));
            }
            if title.trim().is_empty() {
                *title = "Webhook notification".into();
            }
        }
    }
    Ok(())
}

pub fn list_rules() -> Result<Vec<WebhookRule>, WebhookError> {
    let path = rules_path();
    let store: RuleStore = with_file_lock(&path, || load_json(&path))
        .map_err(|e| WebhookError::new("internal_error", e))?;
    Ok(store.rules)
}

pub fn get_rule(id: &str) -> Result<Option<WebhookRule>, WebhookError> {
    Ok(list_rules()?.into_iter().find(|r| r.id == id))
}

pub fn create_rule(
    name: &str,
    secret: Option<String>,
    event_filter: Option<String>,
    mut action: WebhookAction,
) -> Result<WebhookRule, WebhookError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(WebhookError::new("invalid_rule", "rule name must not be empty"));
    }
    validate_action(&mut action)?;
    // P2-1: a rule without a secret would let any local process (or a
    // DNS-rebound browser page) trigger agent actions knowing only the id.
    // Require a non-empty HMAC secret at creation time; legacy secretless
    // rules remain on disk but dispatch_with_executor refuses them.
    let secret = secret.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if secret.is_none() {
        return Err(WebhookError::new(
            "invalid_rule",
            "a webhook rule requires a non-empty secret for X-Close-Signature verification",
        ));
    }
    let event_filter = event_filter.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let path = rules_path();
    with_file_lock(&path, || {
        let mut store: RuleStore = load_json(&path)
            .map_err(|e| WebhookError::new("internal_error", e))?;
        store.version = WEBHOOK_STORE_VERSION;
        let now = now_ms();
        let rule = WebhookRule {
            id: new_id("wh"),
            name: name.to_string(),
            secret,
            event_filter,
            action,
            enabled: true,
            created_at_ms: now,
            updated_at_ms: now,
            last_triggered_ms: None,
            trigger_count: 0,
        };
        store.rules.push(rule.clone());
        save_json(&path, &store).map_err(|e| WebhookError::new("internal_error", e))?;
        Ok(rule)
    })
}

#[derive(Debug, Clone, Default)]
pub struct RulePatch {
    pub name: Option<String>,
    /// Some(None) clears the secret; Some(Some(x)) sets it.
    pub secret: Option<Option<String>>,
    pub event_filter: Option<Option<String>>,
    pub action: Option<WebhookAction>,
    pub enabled: Option<bool>,
}

pub fn update_rule(id: &str, patch: &RulePatch) -> Result<WebhookRule, WebhookError> {
    let path = rules_path();
    with_file_lock(&path, || {
        let mut store: RuleStore = load_json(&path)
            .map_err(|e| WebhookError::new("internal_error", e))?;
        let rule = store
            .rules
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| WebhookError::new("not_found", format!("no webhook rule with id {id}")))?;
        if let Some(name) = &patch.name {
            if name.trim().is_empty() {
                return Err(WebhookError::new("invalid_rule", "rule name must not be empty"));
            }
            rule.name = name.trim().to_string();
        }
        match &patch.secret {
            Some(Some(s)) => rule.secret = Some(s.trim().to_string()).filter(|v| !v.is_empty()),
            Some(None) => {
                return Err(WebhookError::new(
                    "invalid_rule",
                    "a webhook rule must keep a non-empty secret; clearing it is refused",
                ));
            }
            None => {}
        }
        if rule.secret.as_deref().map(str::trim).unwrap_or("").is_empty() {
            return Err(WebhookError::new(
                "invalid_rule",
                "a webhook rule requires a non-empty secret; set one before updating",
            ));
        }
        match &patch.event_filter {
            Some(Some(s)) => rule.event_filter = Some(s.trim().to_string()).filter(|v| !v.is_empty()),
            Some(None) => rule.event_filter = None,
            None => {}
        }
        if let Some(action) = &patch.action {
            let mut action = action.clone();
            validate_action(&mut action)?;
            rule.action = action;
        }
        if let Some(enabled) = patch.enabled {
            rule.enabled = enabled;
        }
        rule.updated_at_ms = now_ms().max(rule.updated_at_ms + 1);
        let out = rule.clone();
        save_json(&path, &store).map_err(|e| WebhookError::new("internal_error", e))?;
        Ok(out)
    })
}

pub fn delete_rule(id: &str) -> Result<bool, WebhookError> {
    let path = rules_path();
    with_file_lock(&path, || {
        let mut store: RuleStore = load_json(&path)
            .map_err(|e| WebhookError::new("internal_error", e))?;
        let before = store.rules.len();
        store.rules.retain(|r| r.id != id);
        if store.rules.len() == before {
            return Ok(false);
        }
        save_json(&path, &store).map_err(|e| WebhookError::new("internal_error", e))?;
        Ok(true)
    })
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

pub fn push_notification(
    rule_id: &str,
    rule_name: &str,
    title: &str,
    message: &str,
    action: &str,
) -> Result<WebhookNotification, WebhookError> {
    let path = notices_path();
    with_file_lock(&path, || {
        let mut store: NoticeStore = load_json(&path)
            .map_err(|e| WebhookError::new("internal_error", e))?;
        store.version = WEBHOOK_STORE_VERSION;
        let notice = WebhookNotification {
            id: new_id("ntc"),
            rule_id: rule_id.to_string(),
            rule_name: rule_name.to_string(),
            title: title.to_string(),
            message: message.to_string(),
            created_at_ms: now_ms(),
            read: false,
            action: action.to_string(),
        };
        store.notifications.push(notice.clone());
        while store.notifications.len() > MAX_NOTIFICATIONS {
            store.notifications.remove(0);
        }
        save_json(&path, &store).map_err(|e| WebhookError::new("internal_error", e))?;
        Ok(notice)
    })
}

/// Newest-first notifications (optionally unread only).
pub fn list_notifications(unread_only: bool, limit: usize) -> Result<Vec<WebhookNotification>, WebhookError> {
    let path = notices_path();
    let store: NoticeStore = with_file_lock(&path, || load_json(&path))
        .map_err(|e| WebhookError::new("internal_error", e))?;
    let mut rows: Vec<WebhookNotification> = store
        .notifications
        .into_iter()
        .filter(|n| !unread_only || !n.read)
        .collect();
    rows.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    rows.truncate(limit.max(1));
    Ok(rows)
}

pub fn unread_count() -> Result<usize, WebhookError> {
    Ok(list_notifications(true, MAX_NOTIFICATIONS)?.len())
}

pub fn mark_notification_read(id: &str) -> Result<bool, WebhookError> {
    let path = notices_path();
    with_file_lock(&path, || {
        let mut store: NoticeStore = load_json(&path)
            .map_err(|e| WebhookError::new("internal_error", e))?;
        let mut changed = false;
        for n in &mut store.notifications {
            if n.id == id && !n.read {
                n.read = true;
                changed = true;
            }
        }
        if changed {
            save_json(&path, &store).map_err(|e| WebhookError::new("internal_error", e))?;
        }
        Ok(changed)
    })
}

pub fn mark_all_notifications_read() -> Result<usize, WebhookError> {
    let path = notices_path();
    with_file_lock(&path, || {
        let mut store: NoticeStore = load_json(&path)
            .map_err(|e| WebhookError::new("internal_error", e))?;
        let mut n = 0;
        for notice in &mut store.notifications {
            if !notice.read {
                notice.read = true;
                n += 1;
            }
        }
        if n > 0 {
            save_json(&path, &store).map_err(|e| WebhookError::new("internal_error", e))?;
        }
        Ok(n)
    })
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Render {{payload.x.y}}, {{event}} and {{text}} template placeholders.
pub fn render_payload_template(template: &str, payload: &Value, event: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let key = after[..close].trim();
        let resolved = if key == "event" {
            Some(event.to_string())
        } else if let Some(path) = key.strip_prefix("payload.") {
            let mut cur = payload;
            let mut found = true;
            for part in path.split('.') {
                match cur.get(part) {
                    Some(v) => cur = v,
                    None => {
                        found = false;
                        break;
                    }
                }
            }
            if found {
                Some(match cur {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
            } else {
                None
            }
        } else {
            None
        };
        match resolved {
            Some(v) => out.push_str(&v),
            None => {
                out.push_str("{{");
                out.push_str(key);
                out.push_str("}}");
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Result of executing one webhook action, supplied by the embedding runtime
/// (GUI server / CLI / tests).
pub trait WebhookExecutor {
    fn create_session(&self, title: &str, prompt: &str) -> Result<String, String>;
    fn chat(&self, session_id: &str, prompt: &str) -> Result<String, String>;
    fn run_workflow(&self, name: &str, args: &Value) -> Result<Value, String>;
    fn set_goal(&self, session_id: &str, objective: &str, max_rounds: Option<u32>) -> Result<Value, String>;
}

/// A pure-notification executor for rule tests and hosts that only raise notices.
pub struct NoticeOnlyExecutor;

impl WebhookExecutor for NoticeOnlyExecutor {
    fn create_session(&self, _title: &str, _prompt: &str) -> Result<String, String> {
        Err("this host cannot create sessions".into())
    }
    fn chat(&self, _session_id: &str, _prompt: &str) -> Result<String, String> {
        Err("this host cannot send chat messages".into())
    }
    fn run_workflow(&self, _name: &str, _args: &Value) -> Result<Value, String> {
        Err("this host cannot run workflows".into())
    }
    fn set_goal(&self, _session_id: &str, _objective: &str, _max_rounds: Option<u32>) -> Result<Value, String> {
        Err("this host cannot set goals".into())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WebhookDispatch {
    pub rule_id: String,
    pub rule_name: String,
    pub action: String,
    pub notification: WebhookNotification,
    pub result: Value,
}

/// Dispatch a delivery for rule_id.
///
/// raw_body is the EXACT body bytes (HMAC is computed over them). signature
/// is the value of X-Close-Signature (empty when absent). event is the
/// X-Close-Event header (defaults to payload.event or "delivery").
pub fn dispatch_with_executor(
    rule_id: &str,
    inline_rule: Option<&WebhookRule>,
    event: &str,
    raw_body: &[u8],
    signature: &str,
    now: i64,
    exec: &dyn WebhookExecutor,
) -> Result<WebhookDispatch, WebhookError> {
    let rule = match inline_rule {
        Some(r) => r.clone(),
        None => get_rule(rule_id)?
            .ok_or_else(|| WebhookError::new("not_found", format!("no webhook rule with id {rule_id}")))?,
    };
    if !rule.enabled {
        return Err(WebhookError::new("disabled", format!("webhook rule \"{}\" is paused", rule.name)));
    }
    // P2-1: fail closed. A legacy rule stored without a secret cannot be
    // triggered at all (401 in the HTTP layer) instead of accepting unsigned
    // deliveries.
    let Some(secret) = rule.secret.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(WebhookError::new(
            "missing_secret",
            "this webhook rule has no secret configured; set one before triggering it",
        ));
    };
    if signature.trim().is_empty() {
        return Err(WebhookError::new(
            "missing_signature",
            "X-Close-Signature header is required for this rule",
        ));
    }
    if !verify_signature(secret, raw_body, signature) {
        return Err(WebhookError::new("bad_signature", "X-Close-Signature does not match the body"));
    }
    let body_text = String::from_utf8_lossy(raw_body);
    let payload: Value = match serde_json::from_slice::<Value>(raw_body) {
        Ok(v) if v.is_object() => v,
        _ => serde_json::json!({ "text": body_text.to_string() }),
    };
    let event_name = if !event.trim().is_empty() {
        event.trim().to_string()
    } else {
        payload
            .get("event")
            .and_then(|v| v.as_str())
            .unwrap_or("delivery")
            .to_string()
    };
    if let Some(filter) = &rule.event_filter {
        if filter != &event_name {
            return Err(WebhookError::new(
                "event_mismatch",
                format!("rule listens for event \"{filter}\", received \"{event_name}\""),
            ));
        }
    }
    let (action_name, notice_title, notice_message, result) = match &rule.action {
        WebhookAction::CreateSession { title, prompt } => {
            let title = render_payload_template(title, &payload, &event_name);
            let prompt = render_payload_template(prompt, &payload, &event_name);
            let session = exec
                .create_session(&title, &prompt)
                .map_err(|e| WebhookError::new("action_failed", e))?;
            (
                "create_session".to_string(),
                format!("Webhook \"{}\": new session", rule.name),
                format!("{} → session {session}", title),
                serde_json::json!({"sessionId": session, "title": title}),
            )
        }
        WebhookAction::Chat { session_id, prompt } => {
            let prompt = render_payload_template(prompt, &payload, &event_name);
            let session = render_payload_template(session_id, &payload, &event_name);
            let task = exec
                .chat(&session, &prompt)
                .map_err(|e| WebhookError::new("action_failed", e))?;
            (
                "chat".to_string(),
                format!("Webhook \"{}\": message delivered", rule.name),
                format!("session {session} ← {}", prompt.chars().take(120).collect::<String>()),
                serde_json::json!({"sessionId": session, "taskId": task}),
            )
        }
        WebhookAction::Workflow { name, args } => {
            let name = render_payload_template(name, &payload, &event_name);
            let merged = match args {
                Value::Object(map) => {
                    let mut obj = map.clone();
                    obj.insert("payload".into(), payload.clone());
                    obj.insert("event".into(), Value::String(event_name.clone()));
                    Value::Object(obj)
                }
                _ => serde_json::json!({"payload": payload.clone(), "event": event_name}),
            };
            let out = exec
                .run_workflow(&name, &merged)
                .map_err(|e| WebhookError::new("action_failed", e))?;
            (
                "workflow".to_string(),
                format!("Webhook \"{}\": workflow {name}", rule.name),
                format!(
                    "workflow {name} settled: {}",
                    out.get("status").and_then(|v| v.as_str()).unwrap_or("done")
                ),
                out,
            )
        }
        WebhookAction::Goal { session_id, objective, max_rounds } => {
            let objective = render_payload_template(objective, &payload, &event_name);
            let sid = if session_id.trim().is_empty() {
                payload
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                render_payload_template(session_id, &payload, &event_name)
            };
            let sid = if sid.is_empty() { "default".to_string() } else { sid };
            let out = exec
                .set_goal(&sid, &objective, *max_rounds)
                .map_err(|e| WebhookError::new("action_failed", e))?;
            (
                "goal".to_string(),
                format!("Webhook \"{}\": goal created", rule.name),
                format!("session {sid}: {objective}"),
                out,
            )
        }
        WebhookAction::Notify { title, message } => {
            let title = render_payload_template(title, &payload, &event_name);
            let message = render_payload_template(message, &payload, &event_name);
            (
                "notify".to_string(),
                title.clone(),
                message.clone(),
                serde_json::json!({"notified": true}),
            )
        }
    };
    let notification = push_notification(rule_id, &rule.name, &notice_title, &notice_message, &action_name)?;
    if inline_rule.is_none() {
        let path = rules_path();
        with_file_lock(&path, || {
            if let Ok(mut store) = load_json::<RuleStore>(&path) {
                if let Some(stored) = store.rules.iter_mut().find(|r| r.id == rule.id) {
                    stored.last_triggered_ms = Some(now);
                    stored.trigger_count = stored.trigger_count.saturating_add(1);
                    let _ = save_json(&path, &store);
                }
            }
        });
    }
    Ok(WebhookDispatch {
        rule_id: rule.id.clone(),
        rule_name: rule.name.clone(),
        action: action_name,
        notification,
        result,
    })
}

/// Self-test a stored rule with a synthetic payload (signature bypassed).
pub fn test_rule(rule_id: &str, exec: &dyn WebhookExecutor) -> Result<WebhookDispatch, WebhookError> {
    let rule = get_rule(rule_id)?
        .ok_or_else(|| WebhookError::new("not_found", format!("no webhook rule with id {rule_id}")))?;
    let body = serde_json::json!({
        "event": "test",
        "text": "webhook test",
        "message": "webhook test",
        "title": "Webhook test",
    })
    .to_string();
    let mut sandbox = rule.clone();
    sandbox.enabled = true;
    sandbox.event_filter = None;
    // P2-1: self-test keeps the rule's secret and signs the synthetic body;
    // a legacy secretless rule still fails closed inside dispatch.
    let sig = sandbox
        .secret
        .as_deref()
        .map(|s| sign_body(s, body.as_bytes()))
        .unwrap_or_default();
    dispatch_with_executor(rule_id, Some(&sandbox), "test", body.as_bytes(), &sig, now_ms(), exec)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::automation::TEST_ENV_LOCK as ENV_LOCK;

    fn isolate(tag: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let _ = tag;
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        dir
    }

    struct MockExec {
        events: std::sync::Mutex<Vec<String>>,
    }

    impl WebhookExecutor for MockExec {
        fn create_session(&self, title: &str, prompt: &str) -> Result<String, String> {
            self.events.lock().unwrap().push(format!("create:{title}:{prompt}"));
            Ok("sess-new".into())
        }
        fn chat(&self, session_id: &str, prompt: &str) -> Result<String, String> {
            self.events.lock().unwrap().push(format!("chat:{session_id}:{prompt}"));
            Ok("task-1".into())
        }
        fn run_workflow(&self, name: &str, args: &Value) -> Result<Value, String> {
            self.events.lock().unwrap().push(format!("workflow:{name}:{}", args["payload"]["v"]));
            Ok(serde_json::json!({"status":"completed","runId":"r1"}))
        }
        fn set_goal(&self, session_id: &str, objective: &str, _max: Option<u32>) -> Result<Value, String> {
            self.events.lock().unwrap().push(format!("goal:{session_id}:{objective}"));
            Ok(serde_json::json!({"goal":{"id":"goal-1"}}))
        }
    }

    #[test]
    fn hmac_signature_round_trips_and_rejects_tampering() {
        let body = b"{\"a\":1}";
        let sig = sign_body("s3cret", body);
        assert!(sig.starts_with("sha256="));
        assert!(verify_signature("s3cret", body, &sig));
        assert!(verify_signature("s3cret", body, sig.trim_start_matches("sha256=")));
        assert!(!verify_signature("s3cret", b"{\"a\":2}", &sig));
        assert!(!verify_signature("wrong", body, &sig));
        assert!(!verify_signature("s3cret", body, ""));
    }

    #[test]
    fn signed_rule_requires_valid_signature_and_renders_templates() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("signed");
        let rule = create_rule(
            "deploy notice",
            Some("topsecret".into()),
            Some("push".into()),
            WebhookAction::Notify {
                title: "Deploy {{payload.branch}}".into(),
                message: "by {{payload.actor}} event {{event}}".into(),
            },
        )
        .unwrap();
        let exec = MockExec { events: std::sync::Mutex::new(Vec::new()) };
        let body = br#"{"branch":"main","actor":"ada","event":"push"}"#;
        let err = dispatch_with_executor(&rule.id, None, "push", body, "", 1, &exec).unwrap_err();
        assert_eq!(err.code, "missing_signature");
        let err = dispatch_with_executor(&rule.id, None, "push", body, "sha256=deadbeef", 1, &exec).unwrap_err();
        assert_eq!(err.code, "bad_signature");
        let sig = sign_body("topsecret", body);
        let err = dispatch_with_executor(&rule.id, None, "pull", body, &sig, 1, &exec).unwrap_err();
        assert_eq!(err.code, "event_mismatch");
        let out = dispatch_with_executor(&rule.id, None, "push", body, &sig, 1000, &exec).unwrap();
        assert_eq!(out.action, "notify");
        assert_eq!(out.notification.title, "Deploy main");
        assert_eq!(out.notification.message, "by ada event push");
        let stored = get_rule(&rule.id).unwrap().unwrap();
        assert_eq!(stored.trigger_count, 1);
        assert_eq!(stored.last_triggered_ms, Some(1000));
        assert!(stored.public_value().get("secret").is_none());
        assert_eq!(stored.public_value()["hasSecret"], true);
        let notices = list_notifications(false, 10).unwrap();
        assert_eq!(notices.len(), 1);
        assert!(!notices[0].read);
        assert_eq!(unread_count().unwrap(), 1);
        mark_notification_read(&notices[0].id).unwrap();
        assert_eq!(unread_count().unwrap(), 0);
    }

    #[test]
    fn actions_create_chat_workflow_and_goal_through_executor() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("actions");
        let exec = MockExec { events: std::sync::Mutex::new(Vec::new()) };
        let sec = Some("action-secret".to_string());
        let r1 = create_rule("c1", sec.clone(), None, WebhookAction::CreateSession {
            title: "Issue: {{payload.title}}".into(),
            prompt: "handle {{payload.title}}".into(),
        }).unwrap();
        let b1 = br#"{"title":"boom"}"#;
        let out = dispatch_with_executor(&r1.id, None, "", b1, &sign_body("action-secret", b1), 1, &exec).unwrap();
        assert_eq!(out.action, "create_session");
        assert_eq!(out.result["sessionId"], "sess-new");
        let r2 = create_rule("c2", sec.clone(), None, WebhookAction::Chat {
            session_id: "s-1".into(), prompt: "notify {{payload.text}}".into()
        }).unwrap();
        let b2 = br#"{"text":"hi"}"#;
        dispatch_with_executor(&r2.id, None, "", b2, &sign_body("action-secret", b2), 1, &exec).unwrap();
        let r3 = create_rule("c3", sec.clone(), None, WebhookAction::Workflow {
            name: "audit".into(), args: serde_json::json!({"v": "{{payload.v}}"})
        }).unwrap();
        let b3 = br#"{"v":"42"}"#;
        let out = dispatch_with_executor(&r3.id, None, "", b3, &sign_body("action-secret", b3), 1, &exec).unwrap();
        assert_eq!(out.result["status"], "completed");
        let r4 = create_rule("c4", sec.clone(), None, WebhookAction::Goal {
            session_id: "s-2".into(), objective: "ship {{payload.v}}".into(), max_rounds: Some(5)
        }).unwrap();
        let b4 = br#"{"v":"it"}"#;
        dispatch_with_executor(&r4.id, None, "", b4, &sign_body("action-secret", b4), 1, &exec).unwrap();
        let events = exec.events.lock().unwrap().clone();
        assert_eq!(events[0], "create:Issue: boom:handle boom");
        assert_eq!(events[1], "chat:s-1:notify hi");
        assert_eq!(events[2], "workflow:audit:\"42\"");
        assert_eq!(events[3], "goal:s-2:ship it");
        assert_eq!(list_notifications(false, 10).unwrap().len(), 4);
    }

    #[test]
    fn secretless_rules_are_refused_at_creation_update_and_dispatch() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("secretless");
        let action = WebhookAction::Notify { title: "t".into(), message: "m".into() };
        // Creation without a secret (None or blank) is rejected.
        assert_eq!(create_rule("no secret", None, None, action.clone()).unwrap_err().code, "invalid_rule");
        assert_eq!(create_rule("blank", Some("   ".into()), None, action.clone()).unwrap_err().code, "invalid_rule");
        // Clearing an existing secret through PATCH is rejected.
        let rule = create_rule("with secret", Some("s3cret".into()), None, action.clone()).unwrap();
        let err = update_rule(&rule.id, &RulePatch { secret: Some(None), ..Default::default() }).unwrap_err();
        assert_eq!(err.code, "invalid_rule");
        assert_eq!(get_rule(&rule.id).unwrap().unwrap().secret.as_deref(), Some("s3cret"));
        // A legacy on-disk rule with no secret refuses every delivery
        // (unsigned dispatch is no longer accepted).
        let mut legacy = rule.clone();
        legacy.secret = None;
        let exec = MockExec { events: std::sync::Mutex::new(Vec::new()) };
        let err = dispatch_with_executor(&rule.id, Some(&legacy), "e", b"{}", "", 1, &exec).unwrap_err();
        assert_eq!(err.code, "missing_secret");
        assert!(exec.events.lock().unwrap().is_empty(), "legacy rule must not execute");
    }

    #[test]
    fn rule_crud_pause_test_and_delete() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("crud");
        let rule = create_rule("n", Some("sec".into()), None, WebhookAction::Notify { title: "".into(), message: "m".into() }).unwrap();
        let patched = update_rule(&rule.id, &RulePatch { enabled: Some(false), ..Default::default() }).unwrap();
        assert!(!patched.enabled);
        let exec = NoticeOnlyExecutor;
        let err = dispatch_with_executor(&rule.id, None, "e", b"{}", &sign_body("sec", b"{}"), 1, &exec).unwrap_err();
        assert_eq!(err.code, "disabled");
        let out = test_rule(&rule.id, &exec).unwrap();
        assert_eq!(out.action, "notify");
        assert_eq!(get_rule(&rule.id).unwrap().unwrap().trigger_count, 0);
        assert!(delete_rule(&rule.id).unwrap());
        assert!(!delete_rule(&rule.id).unwrap());
        assert!(list_rules().unwrap().is_empty());
    }
}
