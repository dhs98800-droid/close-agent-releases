//! Endpoint CAPABILITIES, measured instead of assumed (v3.0.6).
//!
//! The app used to carry three assumptions it never checked:
//!
//! 1. every endpoint accepts tool schemas;
//! 2. the model can return several tool calls in ONE assistant message, which
//!    is what makes the prompt's "batch independent calls, they run
//!    concurrently" promise true;
//! 3. the context window is the one in our static table, or the one /models
//!    advertises.
//!
//! Each is a guess about somebody else's server. This module asks, once, with
//! the smallest possible requests, and caches the answer.
//!
//! # What the probe costs
//!
//! At most three requests per (host, model) per week:
//!
//! * GET /models - free, no tokens. Also the honest source of the window.
//! * one chat request carrying ONE tiny tool schema, max_tokens: 1;
//! * one chat request with TWO no-argument tools asking for both at once,
//!   max_tokens: 48, only when tools are known to work;
//! * one stream: true, max_tokens: 1 request.
//!
//! Worst case is well under 200 tokens, once per week, and only on the first
//! run or after the endpoint/model changes. CLOSE_DISABLE_CAPABILITY_PROBE=1
//! turns it off entirely; a failed probe costs nothing further because it is
//! cached too (for an hour, so a flapping endpoint is not hammered).
//!
//! # Why measuring beats assuming - and what the papers say
//!
//! * RULER (Hsieh et al., arXiv:2404.06654) shows the EFFECTIVE context size of
//!   long-context models is far below the advertised one. A number read from a
//!   marketing page is not the number the model can use, so the window we budget
//!   against is recorded WITH its source (WindowSource) and an unmeasured
//!   endpoint falls back to the conservative table instead of trusting a label.
//! * Lost in the Middle (Liu et al., TACL 2024, arXiv:2307.03172) shows accuracy
//!   degrades as the input grows and is worst for material in the middle of the
//!   window. Compaction therefore has to happen BEFORE the window is full - the
//!   pressure ladder - and a small window needs an earlier ladder than a 200k
//!   one, because the same 15% headroom is ~5k tokens there and ~30k here. That
//!   is the whole reason thresholds_for_window exists.
//! * StreamingLLM (Xiao et al., arXiv:2309.17453) is the reason compaction never
//!   touches the leading tokens: the first few positions carry the attention
//!   sink (here: the system prompt and the tool declarations), and a transcript
//!   without them is not the same task. That is why the window is budgeted
//!   against a measured FLOOR in agent::prompt_floor_tokens.
//!
//! None of those papers talk about "parallel tool calls"; that one is measured
//! because the protocol, not the literature, decides it.
//!
//! # Failure is a first-class outcome
//!
//! A probe that could not answer does NOT change behaviour: Capabilities stays
//! Unknown, Strategy keeps today's documented defaults, and the settings pane
//! says unprobed (see Capabilities::summary). The only thing a measurement may
//! REMOVE is a promise we cannot keep - the concurrency hint is dropped only
//! when the endpoint PROVED it cannot emit two calls (see shape_prompt).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{Config, ModelConfig};
use crate::context_budget::Thresholds;

/// How long a successful measurement is trusted.
pub const PROBE_TTL_SECS: u64 = 7 * 24 * 3600;
/// How long a FAILED probe is remembered. Short on purpose: a 429 or a
/// five-minute outage must not pin "unprobed" for a week.
pub const FAILED_TTL_SECS: u64 = 3600;

/// The concurrency promise the prompt makes. It is a const so the shaping code
/// removes exactly the documented sentence and nothing else.
pub const PARALLEL_HINT: &str =
    "BATCH independent read-only calls in ONE message (they run concurrently).";

/// A three-valued answer. Unknown is never treated as No except where keeping a
/// promise we cannot keep would be a lie (see the module header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Yes,
    No,
    Unknown,
}

impl Default for Verdict {
    fn default() -> Self {
        Verdict::Unknown
    }
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Yes => "yes",
            Verdict::No => "no",
            Verdict::Unknown => "unknown",
        }
    }

    pub fn is_yes(self) -> bool {
        self == Verdict::Yes
    }

    /// A one-glyph marker for the settings sentence.
    fn mark(self) -> &'static str {
        match self {
            Verdict::Yes => "✓",
            Verdict::No => "✗",
            Verdict::Unknown => "?",
        }
    }
}

/// Where the window number came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSource {
    /// The endpoint told us (a /models field).
    Endpoint,
    /// Our static table knew the model family.
    Catalog,
    /// Nothing knew: the conservative 32k default.
    Assumed,
}

impl Default for WindowSource {
    fn default() -> Self {
        WindowSource::Assumed
    }
}

impl WindowSource {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowSource::Endpoint => "endpoint",
            WindowSource::Catalog => "catalog",
            WindowSource::Assumed => "assumed",
        }
    }
}

/// What one endpoint was measured to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub tools: Verdict,
    /// Several tool calls in ONE assistant message. This is the capability the
    /// prompt's batching advice depends on.
    pub parallel_tools: Verdict,
    pub streaming: Verdict,
    /// A thinking/reasoning parameter was accepted (from crate::probe).
    pub reasoning: Verdict,
    pub window: Option<u64>,
    pub window_source: WindowSource,
    /// True when the probe actually produced measurements. False means
    /// unprobed: the caller must keep the conservative defaults.
    pub probed: bool,
    pub note: String,
    /// Unix seconds when the probe ran.
    pub at: u64,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            tools: Verdict::Unknown,
            parallel_tools: Verdict::Unknown,
            streaming: Verdict::Unknown,
            reasoning: Verdict::Unknown,
            window: None,
            window_source: WindowSource::Assumed,
            probed: false,
            note: String::new(),
            at: 0,
        }
    }
}

impl Capabilities {
    /// The sentence the settings pane shows. It is built HERE (not in the web
    /// layer) so the word unprobed and every value are testable in Rust.
    pub fn summary(&self) -> String {
        if !self.probed {
            let why = if self.note.trim().is_empty() {
                "this endpoint has not been measured yet".to_string()
            } else {
                self.note.trim().to_string()
            };
            return format!("Capability probe: unprobed ({why}; parallel tools and window use conservative defaults)");
        }
        let window = match self.window {
            Some(w) => format!("{} ({})", w, self.window_source.as_str()),
            None => "unknown".to_string(),
        };
        format!(
            "Capability probe: probed - tool calls {} - parallel tools {} - streaming {} - reasoning parameter {} - window {}",
            self.tools.mark(),
            self.parallel_tools.mark(),
            self.streaming.mark(),
            self.reasoning.mark(),
            window
        )
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ===========================================================================
// The transport: one trait, so tests never open a socket
// ===========================================================================

/// One HTTP answer, with the bit the probe needs: did this arrive as SSE?
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub body: String,
    /// The response was an event stream (content-type or a data: first line).
    pub sse: bool,
}

/// The two calls a probe makes. Injected so every test is offline: the real
/// implementation is HttpTransport, the tests use a scripted one.
pub trait ProbeTransport: Send + Sync {
    /// GET {base}{path} - used for /models (no tokens spent).
    fn get(&self, path: &str) -> Result<Answer, String>;
    /// POST {base}{path} with a JSON body.
    fn post_json(&self, path: &str, body: &Value) -> Result<Answer, String>;
}

/// The real transport: blocking reqwest, the same builder the provider uses.
pub struct HttpTransport {
    pub base_url: String,
    pub api_key: String,
    pub timeout_secs: u64,
}

impl HttpTransport {
    pub fn new(base_url: &str, api_key: &str) -> Self {
        Self {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            // A probe is not urgent. Twenty seconds bounds the worst case.
            timeout_secs: 20,
        }
    }

    fn client(&self) -> Result<reqwest::blocking::Client, String> {
        crate::net::blocking_builder_for("provider:capability", &self.base_url)
            .timeout(Duration::from_secs(self.timeout_secs.max(5)))
            .user_agent("Close-Agent/capability")
            .build()
            .map_err(|e| e.to_string())
    }

    fn auth(&self, rb: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        if self.api_key.is_empty() {
            rb
        } else {
            rb.header("Authorization", format!("Bearer {}", self.api_key))
        }
    }

    fn read(resp: reqwest::blocking::Response) -> Answer {
        let status = resp.status().as_u16();
        let declared_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_ascii_lowercase().contains("text/event-stream"))
            .unwrap_or(false);
        let body = resp.text().unwrap_or_default();
        let looks_sse = body.trim_start().starts_with("data:");
        Answer { status, body, sse: declared_sse || looks_sse }
    }
}

impl ProbeTransport for HttpTransport {
    fn get(&self, path: &str) -> Result<Answer, String> {
        let url = format!("{}{}", self.base_url, path);
        let client = self.client()?;
        let resp = self.auth(client.get(&url)).send().map_err(|e| e.to_string())?;
        Ok(Self::read(resp))
    }

    fn post_json(&self, path: &str, body: &Value) -> Result<Answer, String> {
        let url = format!("{}{}", self.base_url, path);
        let client = self.client()?;
        let resp = self
            .auth(client.post(&url).json(body))
            .send()
            .map_err(|e| e.to_string())?;
        Ok(Self::read(resp))
    }
}

pub fn probe_disabled() -> bool {
    matches!(
        std::env::var("CLOSE_DISABLE_CAPABILITY_PROBE").ok().as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

// ===========================================================================
// The probe
// ===========================================================================

/// The smallest tool schema that still proves "this endpoint accepts tools".
fn tiny_tool(name: &str) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": "Probe. No arguments.",
            "parameters": { "type": "object", "properties": {} }
        }
    })
}

fn chat_body(model: &str, max_tokens: u32, prompt: &str) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "max_tokens": max_tokens,
        "stream": false,
    })
}

/// Does the body say the ENDPOINT does not accept tools?
///
/// Same wordings openai_provider::is_tools_unsupported degrades on, plus the
/// schema-shaped refusals. Deliberately narrower than "contains tool": a 400
/// that mentions a tool but is about something else must not turn into "no
/// tools", which would silently narrow the whole product.
fn names_tools_as_unsupported(body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    if b.contains("support tools")
        || b.contains("tools are not supported")
        || b.contains("tool use is not supported")
        || b.contains("tool calling is not supported")
        || b.contains("does not support function calling")
        || b.contains("function calling is not supported")
    {
        return true;
    }
    (b.contains("unknown field")
        || b.contains("unrecognized field")
        || b.contains("invalid parameter"))
        && b.contains("tool")
}

fn names_parallel_as_unsupported(body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    b.contains("parallel_tool_calls")
        && (b.contains("unknown")
            || b.contains("unrecognized")
            || b.contains("unsupported")
            || b.contains("invalid"))
}

/// How many tool calls came back in one assistant message?
///
/// None means "this answer does not tell us" (not JSON, no choices, a refusal
/// body) - which must stay Unknown, never become No.
fn tool_call_count(body: &str) -> Option<usize> {
    let v: Value = serde_json::from_str(body).ok()?;
    let choice = v.get("choices")?.get(0)?;
    // P1-25: a reply cut by the token cap can contain ONE complete tool call
    // while the second was truncated away. Counting that as "1 => cannot call
    // in parallel" cached a false NO for a week. A truncated answer proves
    // nothing about the tool count.
    if let Some(reason) = choice.get("finish_reason").and_then(|r| r.as_str()) {
        let r = reason.to_ascii_lowercase();
        if r == "length" || r == "max_tokens" {
            return None;
        }
    }
    let msg = choice.get("message")?;
    if let Some(arr) = msg.get("tool_calls").and_then(|a| a.as_array()) {
        return Some(arr.len());
    }
    // Legacy single-call spelling: it proves the model can call, not that it
    // can call twice.
    if msg.get("function_call").is_some() {
        return Some(1);
    }
    Some(0)
}

/// Does a 400 body say the STREAM parameter itself was rejected?
///
/// P1-25: `body.contains("stream")` matched "upstream request failed" (and
/// "downstream"), so a gateway error turned streaming into a cached `No`.
/// Only a standalone stream/streaming word (or a `stream_` parameter name)
/// counts.
fn names_stream_as_unsupported(body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    b.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|tok| {
            tok == "stream"
                || tok == "streaming"
                || tok == "streams"
                || tok.starts_with("stream_")
        })
}

/// The id an advertised model entry carries, trimmed and lowercased.
///
/// `models/` is the prefix OpenAI-style catalogs put in front of an id; stripping
/// it is what lets the same entry match the model name the user configured.
fn item_id(item: &Value) -> String {
    item.get("id")
        .or_else(|| item.get("name"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim_start_matches("models/")
        .trim()
        .to_ascii_lowercase()
}

/// The context window an endpoint advertises for a model.
///
/// Reuses the field list providers::discovery already trusts (relay catalogs
/// nest the number under meta/limits), so a probe and a discovery pass cannot
/// disagree about the same JSON.
pub fn advertised_window(body: &str, model: &str) -> Option<u64> {
    let v: Value = serde_json::from_str(body).ok()?;
    let want = model.trim().to_ascii_lowercase();
    let items: Vec<&Value> = v
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| v.get("models").and_then(|m| m.as_array()))
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    // An exact id match first; then the only entry, if there is exactly one.
    let pick = items.iter().find(|item| item_id(item) == want);
    let item = match pick {
        Some(i) => *i,
        // v3.0.6 (P1): a single entry whose id names ANOTHER model describes
        // that model's window, not this one's. Taking it as the answer is how a
        // relay's one-model catalog set Close's window to something too small —
        // and the value was then cached for a week, so every turn refused to
        // run. Only an entry with NO id at all (some relays publish bare
        // limits) can still stand for the model we asked about.
        None if items.len() == 1 && item_id(items[0]).is_empty() => items[0],
        None => return None,
    };
    crate::providers::discovery::window_from_item(item)
}

fn snippet(body: &str) -> String {
    let flattened: String = body
        .trim()
        .chars()
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    flattened.chars().take(160).collect()
}

/// Probe through an injected transport. Pure with respect to I/O: the caller
/// owns the network.
pub fn probe_with(t: &dyn ProbeTransport, model: &str) -> Capabilities {
    let mut caps = Capabilities { at: now_secs(), ..Default::default() };
    if model.trim().is_empty() {
        caps.note = "no model configured".to_string();
        return caps;
    }

    // 1. Free: the catalog. Window + reachability, no tokens.
    match t.get("/models") {
        Ok(a) if a.status == 401 || a.status == 403 => {
            caps.note = format!("endpoint refused the key (HTTP {})", a.status);
            return caps;
        }
        Ok(a) if (200..300).contains(&a.status) => {
            if let Some(w) = advertised_window(&a.body, model) {
                caps.window = Some(w);
                caps.window_source = WindowSource::Endpoint;
            }
        }
        Ok(_) => {
            // A relay without /models is normal (that is why discovery ships a
            // catalog). Keep going: the chat probe still measures the rest.
        }
        Err(e) => {
            caps.note = format!("unreachable: {e}");
            return caps;
        }
    }

    // 2. Tools - one 1-token request with the smallest legal schema.
    let mut tools_body = chat_body(model, 1, "hi");
    tools_body["tools"] = json!([tiny_tool("probe_noop")]);
    tools_body["tool_choice"] = json!("auto");
    match t.post_json("/chat/completions", &tools_body) {
        Ok(a) if (200..300).contains(&a.status) => caps.tools = Verdict::Yes,
        Ok(a) if a.status == 400 || a.status == 422 => {
            if !names_tools_as_unsupported(&a.body) {
                caps.note = format!("probe rejected (HTTP {}): {}", a.status, snippet(&a.body));
                return caps;
            }
            // v3.0.6 (P1): "a 400 that mentions a tool" is not the same claim as
            // "this endpoint has no tools". The probe adds `tool_choice` and a
            // `max_tokens` of 1, and relays reject BOTH while supporting tools
            // perfectly well — the note then read "does not support tools" and
            // the false verdict was cached for a week. Ask once more with the
            // smallest body that still declares a tool; only a second refusal
            // means no tools.
            let mut retry = chat_body(model, 64, "hi");
            retry["tools"] = json!([tiny_tool("probe_noop")]);
            match t.post_json("/chat/completions", &retry) {
                Ok(b) if (200..300).contains(&b.status) => {
                    caps.tools = Verdict::Yes;
                    caps.note = format!(
                        "tools accepted; the fuller probe was rejected (HTTP {}): {}",
                        a.status,
                        snippet(&a.body)
                    );
                }
                Ok(b) if b.status == 400 || b.status == 422 => {
                    // P1-25: only a refusal that actually names tools proves
                    // the endpoint has no tools. A second 400 about something
                    // else (bad model, gateway error) is inconclusive, not No.
                    if !names_tools_as_unsupported(&b.body) {
                        caps.note = format!(
                            "tool probe inconclusive (HTTP {}): {}",
                            b.status,
                            snippet(&b.body)
                        );
                        return caps;
                    }
                    caps.tools = Verdict::No;
                    caps.note = format!(
                        "tools refused twice (HTTP {}): {}",
                        b.status,
                        snippet(&b.body)
                    );
                }
                Ok(b) => {
                    caps.note = format!(
                        "tool probe inconclusive (HTTP {}): {}",
                        b.status,
                        snippet(&b.body)
                    );
                    return caps;
                }
                Err(e) => {
                    caps.note = format!("tool probe failed: {e}");
                    return caps;
                }
            }
        }
        Ok(a) if a.status == 401 || a.status == 403 => {
            caps.note = format!("endpoint refused the key (HTTP {})", a.status);
            return caps;
        }
        Ok(a) if a.status == 429 || a.status >= 500 => {
            caps.note = format!("endpoint busy (HTTP {})", a.status);
            return caps;
        }
        Ok(a) => {
            caps.note = format!("probe rejected (HTTP {})", a.status);
            return caps;
        }
        Err(e) => {
            caps.note = format!("probe failed: {e}");
            return caps;
        }
    }

    // 3. Parallel tool calls - only when tools work at all. Two no-argument
    //    tools and an explicit instruction: a model that can emit both does,
    //    and one that cannot returns a single call (or prose).
    if caps.tools.is_yes() {
        let mut body = chat_body(model, 48, "Call BOTH tools now, probe_ping and probe_pong, in one reply. No prose.");
        body["tools"] = json!([tiny_tool("probe_ping"), tiny_tool("probe_pong")]);
        body["tool_choice"] = json!("auto");
        match t.post_json("/chat/completions", &body) {
            Ok(a) if (200..300).contains(&a.status) => match tool_call_count(&a.body) {
                Some(n) if n >= 2 => caps.parallel_tools = Verdict::Yes,
                Some(1) => caps.parallel_tools = Verdict::No,
                // Prose instead of a call proves nothing about the protocol.
                _ => caps.parallel_tools = Verdict::Unknown,
            },
            Ok(a) if a.status == 400 && names_parallel_as_unsupported(&a.body) => {
                caps.parallel_tools = Verdict::No;
            }
            _ => caps.parallel_tools = Verdict::Unknown,
        }
    }

    // 4. Streaming - one more 1-token request. A 200 that comes back as plain
    //    JSON despite stream: true is a "no", not an "unknown".
    let mut stream_body = chat_body(model, 1, "hi");
    stream_body["stream"] = json!(true);
    match t.post_json("/chat/completions", &stream_body) {
        Ok(a) if (200..300).contains(&a.status) => {
            caps.streaming = if a.sse { Verdict::Yes } else { Verdict::No };
        }
        Ok(a) if a.status == 400 => {
            caps.streaming = if names_stream_as_unsupported(&a.body) {
                Verdict::No
            } else {
                Verdict::Unknown
            };
        }
        _ => caps.streaming = Verdict::Unknown,
    }

    caps.probed = caps.tools != Verdict::Unknown;
    if caps.probed {
        caps.note = caps.summary();
    }
    caps
}

/// The thinking verdict from the existing probe cache, for the settings line.
///
/// crate::probe answers "which dialect does this endpoint accept"; we only need
/// the yes/no here, and it must never trigger a probe of its own.
fn reasoning_verdict(base_url: &str, model: &str) -> Verdict {
    match crate::probe::cached(base_url, model, PROBE_TTL_SECS) {
        Some(r) if r.ok => Verdict::Yes,
        // P1-33: a probe whose negative conclusion rests on weak evidence
        // (transport error, 429/5xx, a first-party shortcut) must not become
        // "unsupported thinking" — it proves nothing.
        Some(r) if r.weak_evidence => Verdict::Unknown,
        Some(_) => Verdict::No,
        None => Verdict::Unknown,
    }
}

// ===========================================================================
// Cache: memory + one JSON file, keyed by host|model
// ===========================================================================

fn cache_path() -> PathBuf {
    crate::paths::config_root().join("endpoint_capabilities.json")
}

/// Cache key: host + model. The key is NOT part of it, so a rotated key does
/// not force a re-probe; changing the endpoint or the model does.
pub fn key_for(base_url: &str, model: &str) -> String {
    // P2-55 same-family second place: lower-case BEFORE stripping the scheme,
    // or `HTTPS://a.example/v1` keeps "https:" as its host and collides with
    // every other upper-case-scheme endpoint in the capability cache.
    let lower = base_url.trim().to_ascii_lowercase();
    let host = lower
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("");
    format!("{}|{}", host, model.trim().to_ascii_lowercase())
}

fn mem_cache() -> &'static Mutex<HashMap<String, Capabilities>> {
    static C: OnceLock<Mutex<HashMap<String, Capabilities>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The disk map, re-read only when the file's mtime changes.
///
/// Config::context_window() consults this on every turn and every settings read,
/// so an unconditional read_to_string would put a file read on the hot path. A
/// stat is cheap; parsing is not.
fn disk_cache() -> &'static Mutex<(Option<SystemTime>, HashMap<String, Capabilities>)> {
    static D: OnceLock<Mutex<(Option<SystemTime>, HashMap<String, Capabilities>)>> = OnceLock::new();
    D.get_or_init(|| Mutex::new((None, HashMap::new())))
}

fn disk_map() -> HashMap<String, Capabilities> {
    let path = cache_path();
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut guard = disk_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.0 == mtime {
        return guard.1.clone();
    }
    let parsed = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<HashMap<String, Capabilities>>(&s).ok())
        .unwrap_or_default();
    *guard = (mtime, parsed.clone());
    parsed
}

/// Serialises read-modify-write updates of the capability cache file.
///
/// P1-25: remember()/forget() read the map, changed it and wrote it back with
/// no lock, and write_disk() used one fixed `.json.tmp` name. Two concurrent
/// probes or a probe + a settings edit could overwrite each other's key or
/// rename a temp file another thread was still writing.
fn disk_update_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn write_disk(map: &HashMap<String, Capabilities>) {
    let Ok(s) = serde_json::to_string_pretty(map) else { return };
    let path = cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Atomic-ish: unique temp file per write, then rename.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
    if std::fs::write(&tmp, s).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    // Keep the mtime-guarded view honest for the same process.
    if let Ok(meta) = std::fs::metadata(&path) {
        let mut guard = disk_cache().lock().unwrap_or_else(|e| e.into_inner());
        *guard = (meta.modified().ok(), map.clone());
    }
}

/// A cached measurement that is still fresh. Successes live a week, failures an
/// hour.
pub fn cached(base_url: &str, model: &str) -> Option<Capabilities> {
    let key = key_for(base_url, model);
    let fresh = |c: &Capabilities, now: u64| {
        let ttl = if c.probed { PROBE_TTL_SECS } else { FAILED_TTL_SECS };
        now.saturating_sub(c.at) <= ttl
    };
    if let Ok(g) = mem_cache().lock() {
        if let Some(c) = g.get(&key) {
            if fresh(c, now_secs()) {
                return Some(c.clone());
            }
        }
    }
    let disk = disk_map();
    if let Some(c) = disk.get(&key) {
        if fresh(c, now_secs()) {
            if let Ok(mut g) = mem_cache().lock() {
                g.insert(key.clone(), c.clone());
            }
            return Some(c.clone());
        }
    }
    None
}

/// Store a measurement (memory + disk).
pub fn remember(base_url: &str, model: &str, caps: &Capabilities) {
    let key = key_for(base_url, model);
    if let Ok(mut g) = mem_cache().lock() {
        g.insert(key.clone(), caps.clone());
    }
    let _guard = disk_update_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut disk = disk_map();
    disk.insert(key, caps.clone());
    write_disk(&disk);
}

/// Forget one endpoint (called when a profile is edited or deleted).
pub fn forget(base_url: &str, model: &str) {
    let key = key_for(base_url, model);
    if let Ok(mut g) = mem_cache().lock() {
        g.remove(&key);
    }
    let _guard = disk_update_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut disk = disk_map();
    if disk.remove(&key).is_some() {
        write_disk(&disk);
    }
}

/// Drop every cached measurement.
pub fn clear() {
    if let Ok(mut g) = mem_cache().lock() {
        g.clear();
    }
    let _ = std::fs::remove_file(cache_path());
    if let Ok(mut g) = disk_cache().lock() {
        *g = (None, HashMap::new());
    }
}

/// Probe one endpoint NOW through the real transport and cache the answer.
pub fn probe_now(base_url: &str, api_key: &str, model: &str) -> Capabilities {
    let mut caps = probe_with(&HttpTransport::new(base_url, api_key), model);
    caps.reasoning = reasoning_verdict(base_url, model);
    if caps.probed {
        // Only a measurement replaces the sentence; a failure keeps its reason.
        caps.note = caps.summary();
    }
    remember(base_url, model, &caps);
    caps
}

/// Probe in the background. Never blocks a caller, never panics.
pub fn probe_async(base_url: String, api_key: String, model: String) {
    if probe_disabled() {
        return;
    }
    // Already measured and fresh: the week-long cache is the rate limit.
    if cached(&base_url, &model).is_some() {
        return;
    }
    std::thread::spawn(move || {
        let caps = probe_now(&base_url, &api_key, &model);
        tracing::info!(
            endpoint = %key_for(&base_url, &model),
            probed = caps.probed,
            tools = caps.tools.as_str(),
            parallel = caps.parallel_tools.as_str(),
            streaming = caps.streaming.as_str(),
            window = ?caps.window,
            "endpoint capability probe finished"
        );
    });
}

// ===========================================================================
// Strategy: what the measured capabilities change
// ===========================================================================

/// The resolved policy for one run. Nothing here is a constant read from the
/// environment: every field was either measured or derived from the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strategy {
    /// The window this run budgets against.
    pub window: u64,
    /// The pressure ladder for that window.
    pub thresholds: Thresholds,
    /// May the prompt promise that batched calls run concurrently?
    pub parallel_hint: bool,
    /// Was this endpoint actually measured?
    pub probed: bool,
    pub note: String,
}

impl Strategy {
    /// The conservative default: today's documented behaviour.
    pub fn conservative(window: u64, base: Thresholds) -> Self {
        Self {
            window,
            thresholds: thresholds_for_window(window, base),
            parallel_hint: true,
            probed: false,
            note: String::new(),
        }
    }
}

/// A small window needs an EARLIER ladder than a large one.
///
/// Why (Lost in the Middle, TACL 2024): accuracy falls as the input grows, and
/// the same percentage is not the same headroom. At 85% of 32k the request has
/// ~5k tokens left, which one read_file of a big source file eats; at 85% of
/// 200k it has ~30k. Compacting at 78% on a small window buys back the room that
/// makes the next few steps survive, and a 32k compaction is cheap enough to
/// afford doing it earlier.
///
/// Windows above the threshold keep the caller's ladder untouched, so every
/// existing install behaves exactly as before.
pub fn thresholds_for_window(window: u64, base: Thresholds) -> Thresholds {
    const SMALL: u64 = 64_000;
    if window > 0 && window <= SMALL {
        Thresholds { warn: 60, compact: 78, reset: 92 }
    } else {
        base.or_default()
    }
}

/// Build the policy for one run from the cached measurement (if any).
///
/// resolved_window is what Config::context_window() already computed, so this
/// function never re-decides the window; it only decides the LADDER and whether
/// the concurrency promise survives.
pub fn strategy(caps: Option<&Capabilities>, resolved_window: u64, base: Thresholds) -> Strategy {
    let mut s = Strategy::conservative(resolved_window, base);
    if let Some(c) = caps {
        s.probed = c.probed;
        s.note = c.note.clone();
        // Only a PROVEN absence removes the hint. Unknown keeps the documented
        // default on purpose: the prompt must not depend on whether a background
        // probe has finished yet, or two runs of the same task would send
        // different prompts.
        s.parallel_hint = c.parallel_tools != Verdict::No;
    }
    s
}

/// Remove the concurrency promise from a prompt the endpoint cannot keep.
///
/// Byte-for-byte identical when the hint is allowed (tested): the shaping must
/// be invisible for every capable endpoint, because the prompt snapshots are
/// taken on the default path.
pub fn shape_prompt(prompt: &str, s: &Strategy) -> String {
    if s.parallel_hint {
        return prompt.to_string();
    }
    let mut out = String::with_capacity(prompt.len());
    for line in prompt.split_inclusive('\n') {
        if line.contains(PARALLEL_HINT) {
            continue;
        }
        out.push_str(line);
    }
    out
}

// ===========================================================================
// Switching endpoints: plan -> apply -> verify -> roll back
// ===========================================================================

/// Everything a switch needs, computed BEFORE anything is written.
#[derive(Debug, Clone)]
pub struct SwitchPlan {
    pub name: String,
    /// The whole [model] section as it was, so a rollback is exact.
    pub previous: ModelConfig,
    /// The [model] section a successful switch leaves behind.
    pub next: ModelConfig,
    /// What the verifier dials.
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    /// No profile by that name: a switch to nothing is a mistake, not a state.
    UnknownProfile(String),
    /// The profile exists but points nowhere.
    NoEndpoint(String),
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SwitchError::UnknownProfile(n) => {
                write!(f, "Model profile '{}' does not exist (it may have been deleted); config unchanged", n)
            }
            SwitchError::NoEndpoint(n) => {
                write!(f, "Model profile '{}' has no usable base_url or model name; config unchanged", n)
            }
        }
    }
}

impl std::error::Error for SwitchError {}

/// Work out what a switch would do, WITHOUT touching cfg.
///
/// The [model] section is kept in lock-step with the profile (base_url, model
/// name, key, wire) because every fallback path - sub-agents, the default
/// provider, the CLI - reads it. That is the pre-existing rule; this function
/// exists so it is testable and so a failure can restore the exact previous
/// section instead of a half-written one.
pub fn plan_switch(cfg: &Config, name: &str) -> Result<SwitchPlan, SwitchError> {
    let wanted = name.trim();
    if wanted.is_empty() {
        return Err(SwitchError::UnknownProfile(String::new()));
    }
    let profile = cfg
        .profiles
        .iter()
        .find(|p| p.name == wanted)
        .ok_or_else(|| SwitchError::UnknownProfile(wanted.to_string()))?;
    let previous = cfg.model.clone().unwrap_or_default();
    let mut next = previous.clone();
    // v4.2.1: mirror the profile with its credential slot intact. When the
    // profile is keyring-backed, `[model]` points at that SAME reference
    // instead of retaining a stale `keyring:model` value; verification still
    // uses the resolved key in `profile.api_key`.
    next.mirror_profile(profile);
    if next.base_url.trim().is_empty() && next.model_name.trim().is_empty() {
        return Err(SwitchError::NoEndpoint(wanted.to_string()));
    }
    Ok(SwitchPlan {
        name: wanted.to_string(),
        model: next.model_name.clone(),
        api_key: profile.api_key.clone(),
        base_url: next.base_url.clone(),
        previous,
        next,
    })
}

/// Write the plan into the config. The caller persists afterwards.
pub fn apply_switch(cfg: &mut Config, plan: &SwitchPlan) {
    cfg.model = Some(plan.next.clone());
}

/// Put the previous [model] section back.
///
/// Returns false when the config no longer points at plan.name - i.e. some other
/// request switched in the meantime - because clobbering a newer choice with our
/// old rollback would be worse than the failure we are recovering from.
pub fn rollback_switch(cfg: &mut Config, plan: &SwitchPlan) -> bool {
    let still_ours = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .as_deref()
        == Some(plan.name.as_str());
    if !still_ours {
        return false;
    }
    cfg.model = Some(plan.previous.clone());
    true
}

/// What a switch committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchOutcome {
    /// The endpoint answered our protocol.
    Committed,
    /// The endpoint did not answer (connect / timeout / 5xx). The switch is
    /// COMMITTED anyway and the caller must pass the sentence on.
    ///
    /// Why this is not a rollback: a connect failure proves nothing about the
    /// endpoint. The machine may be offline, on a VPN that is not up yet, or the
    /// host may be in a five-minute outage - and refusing the switch would make
    /// the model impossible to CONFIGURE offline, which is a regression no user
    /// asked for. What is never allowed is doing it silently: the caller returns
    /// this reason to the pane.
    CommittedUnverified(String),
}

/// Apply a plan, verify it, and undo it when the endpoint REFUSES.
///
/// This is the whole switch contract in one place, so the rollback is a tested
/// function and not a branch inside an HTTP handler:
///
/// * an endpoint that answers our protocol (or one with no base_url to dial)
///   commits the switch;
/// * a REFUSAL (401/403 - the endpoint answered and said no) restores the
///   previous [model] section and returns the reason, because only the user can
///   fix a credential and nothing about this switch can work until they do;
/// * an unreachable host commits with a warning (see SwitchOutcome).
///
/// The error string always names the reason and what happened to the config.
pub fn apply_and_verify(
    cfg: &mut Config,
    plan: &SwitchPlan,
    verifier: &dyn EndpointVerifier,
) -> Result<SwitchOutcome, String> {
    apply_switch(cfg, plan);
    // Nothing to dial: the profile omitted base_url and the previous one stays.
    let verdict = if plan.base_url.trim().is_empty() {
        Verify::Reachable
    } else {
        verifier.verify(&plan.base_url, &plan.api_key)
    };
    match verdict {
        Verify::Reachable => return Ok(SwitchOutcome::Committed),
        Verify::Unreachable(why) => {
            return Ok(SwitchOutcome::CommittedUnverified(format!(
                "The endpoint is temporarily unreachable ({}). The selected profile was kept and the session context is untouched; the next request will retry once the network recovers",
                why
            )))
        }
        Verify::Rejected(_) => {}
    }
    let reason = verdict.reason();
    let back_to = plan
        .previous
        .active_profile
        .clone()
        .unwrap_or_else(|| "previous profile".to_string());
    if rollback_switch(cfg, plan) {
        Err(format!("{}; rolled back to '{}', session context untouched", reason, back_to))
    } else {
        Err(format!(
            "{}; rollback failed (another switch happened during verification), please select a model profile again",
            reason
        ))
    }
}

/// The answer to "can this endpoint actually serve a request?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verify {
    /// It answered our protocol. A listing is not required: a relay without
    /// /models is a working endpoint.
    Reachable,
    /// It answered and refused us (bad key / forbidden).
    Rejected(String),
    /// It did not answer, or answered 5xx.
    Unreachable(String),
}

impl Verify {
    pub fn is_reachable(&self) -> bool {
        matches!(self, Verify::Reachable)
    }

    /// The sentence shown when a switch is rolled back.
    pub fn reason(&self) -> String {
        match self {
            Verify::Reachable => String::new(),
            Verify::Rejected(why) => format!("The endpoint rejected this request ({})", why),
            Verify::Unreachable(why) => format!("The endpoint is unreachable ({})", why),
        }
    }
}

/// The one call a switch makes before it is trusted. Injected so the rollback
/// path is tested without a socket.
pub trait EndpointVerifier: Send + Sync {
    fn verify(&self, base_url: &str, api_key: &str) -> Verify;
}

/// GET /models - free, and enough to tell "wrong key" from "no such host".
///
/// A 404/405 means the host speaks HTTP but does not publish a catalog; that is
/// a reachable endpoint (the chat probe would cost tokens, and a switch is not
/// the place to spend them).
pub struct HttpVerifier {
    pub timeout_secs: u64,
}

impl HttpVerifier {
    pub fn new() -> Self {
        Self { timeout_secs: 8 }
    }
}

impl Default for HttpVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl EndpointVerifier for HttpVerifier {
    fn verify(&self, base_url: &str, api_key: &str) -> Verify {
        let t = HttpTransport {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            timeout_secs: self.timeout_secs,
        };
        match t.get("/models") {
            Ok(a) if (200..300).contains(&a.status) => Verify::Reachable,
            Ok(a) if a.status == 401 || a.status == 403 => {
                Verify::Rejected(format!("HTTP {}: {}", a.status, snippet(&a.body)))
            }
            Ok(a) if a.status >= 500 => Verify::Unreachable(format!("HTTP {}", a.status)),
            Ok(a) if (400..500).contains(&a.status) => Verify::Reachable,
            Ok(a) => Verify::Unreachable(format!("HTTP {}", a.status)),
            Err(e) => Verify::Unreachable(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_window_compacts_earlier_and_a_large_one_keeps_the_ladder() {
        let base = Thresholds::default();
        let small = thresholds_for_window(32_768, base);
        assert_eq!(small, Thresholds { warn: 60, compact: 78, reset: 92 });
        assert!(small.valid());
        // 128k and 1M keep the shipped ladder byte for byte.
        assert_eq!(thresholds_for_window(128_000, base), base);
        assert_eq!(thresholds_for_window(1_000_000, base), base);
        // An invalid configured set still resolves to something usable.
        let bad = Thresholds { warn: 0, compact: 0, reset: 0 };
        assert!(thresholds_for_window(1_000_000, bad).valid());
        assert!(thresholds_for_window(16_384, bad).valid());
    }

    #[test]
    fn the_summary_says_unprobed_when_nothing_was_measured() {
        let c = Capabilities { note: "unreachable: connection refused".into(), ..Default::default() };
        let s = c.summary();
        assert!(s.contains("unprobed"), "{}", s);
        assert!(s.contains("connection refused"), "{}", s);
    }

    #[test]
    fn the_summary_lists_every_measured_field() {
        let c = Capabilities {
            tools: Verdict::Yes,
            parallel_tools: Verdict::No,
            streaming: Verdict::Yes,
            reasoning: Verdict::Unknown,
            window: Some(128_000),
            window_source: WindowSource::Endpoint,
            probed: true,
            note: String::new(),
            at: 1,
        };
        let s = c.summary();
        assert!(s.contains("probed"), "{}", s);
        assert!(s.contains("128000"), "{}", s);
        assert!(s.contains("endpoint"), "{}", s);
        assert!(!s.contains("unprobed"), "{}", s);
    }

    #[test]
    fn shaping_is_invisible_when_the_hint_is_allowed() {
        let prompt = "TOOL FLOW:\n- BATCH independent read-only calls in ONE message (they run concurrently). Sequence only when a call consumes the previous output.\n- READ BEFORE WRITE: read first.";
        let s = Strategy::conservative(128_000, Thresholds::default());
        assert_eq!(shape_prompt(prompt, &s), prompt);
    }

    #[test]
    fn a_proven_absence_removes_only_the_concurrency_line() {
        let prompt = "TOOL FLOW:\n- BATCH independent read-only calls in ONE message (they run concurrently). Sequence only when a call consumes the previous output.\n- READ BEFORE WRITE: read first.";
        let caps = Capabilities { parallel_tools: Verdict::No, probed: true, ..Default::default() };
        let s = strategy(Some(&caps), 128_000, Thresholds::default());
        assert!(!s.parallel_hint);
        let shaped = shape_prompt(prompt, &s);
        assert!(!shaped.contains("run concurrently"), "{}", shaped);
        assert!(shaped.contains("READ BEFORE WRITE"), "the rest must survive: {}", shaped);
        assert!(shaped.contains("TOOL FLOW:"), "{}", shaped);
    }

    #[test]
    fn an_unmeasured_endpoint_keeps_the_documented_prompt() {
        let prompt = "x\n- BATCH independent read-only calls in ONE message (they run concurrently). y\n";
        let s = strategy(None, 128_000, Thresholds::default());
        assert!(s.parallel_hint, "unknown must not remove a hint");
        assert_eq!(shape_prompt(prompt, &s), prompt);
    }

    #[test]
    fn the_window_is_never_re_derived_here() {
        // strategy takes the already-resolved window: config owns precedence.
        let s = strategy(None, 8_192, Thresholds::default());
        assert_eq!(s.window, 8_192);
        assert_eq!(s.thresholds, Thresholds { warn: 60, compact: 78, reset: 92 });
    }

    /// v3.0.6 (P1): a one-entry catalog that names ANOTHER model must not set
    /// this model's window. The wrong (usually smaller) number was cached for a
    /// week, and every turn then refused to run.
    #[test]
    fn a_single_entry_for_another_model_does_not_set_the_window() {
        let foreign = r#"{"data":[{"id":"some-other-model","context_length":8000}]}"#;
        assert_eq!(advertised_window(foreign, "my-model"), None);
        // No id at all: some relays publish bare limits, and those may stand for
        // the model we asked about.
        let bare = r#"{"data":[{"context_length":8000}]}"#;
        assert_eq!(advertised_window(bare, "my-model"), Some(8000));
        let matching = r#"{"data":[{"id":"my-model","context_length":64000}]}"#;
        assert_eq!(advertised_window(matching, "my-model"), Some(64000));
    }

    /// A transport that answers from a script, so the probe is offline.
    struct Scripted {
        replies: std::sync::Mutex<Vec<Result<Answer, String>>>,
        posted: std::sync::Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(replies: Vec<Result<Answer, String>>) -> Self {
            Self {
                replies: std::sync::Mutex::new(replies),
                posted: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl ProbeTransport for Scripted {
        fn get(&self, _path: &str) -> Result<Answer, String> {
            Ok(Answer { status: 404, body: String::new(), sse: false })
        }
        fn post_json(&self, _path: &str, body: &Value) -> Result<Answer, String> {
            self.posted.lock().unwrap().push(body.to_string());
            let mut q = self.replies.lock().unwrap();
            if q.is_empty() {
                return Ok(Answer {
                    status: 200,
                    body: r#"{"choices":[{"message":{"content":"hi"}}]}"#.to_string(),
                    sse: false,
                });
            }
            q.remove(0)
        }
    }

    /// v3.0.6 (P1): the probe adds tool_choice and max_tokens: 1, and a relay can
    /// reject BOTH while supporting tools. One refusal used to become "does not
    /// support tools", cached for a week.
    #[test]
    fn a_probe_rejected_for_its_own_shaping_is_retried_before_blaming_the_tools() {
        let t = Scripted::new(vec![Ok(Answer {
            status: 400,
            body: r#"{"error":"invalid parameter: tool_choice"}"#.to_string(),
            sse: false,
        })]);
        let caps = probe_with(&t, "my-model");
        // The NOTE is not the assertion: probe_with rewrites it as later probes
        // report. The observable facts are the verdict and what went on the wire.
        assert_eq!(caps.tools, Verdict::Yes, "a rejected probe became a tool verdict");
        let posted = t.posted.lock().unwrap();
        assert!(posted.len() >= 2, "the probe must ask twice: {posted:?}");
        assert!(
            !posted[1].contains("tool_choice"),
            "the retry must drop the probe's own shaping: {}",
            posted[1]
        );
    }

    /// Only a SECOND refusal means the endpoint has no tools.
    #[test]
    fn tools_are_only_reported_absent_after_a_second_refusal() {
        let refuse = || {
            Ok(Answer {
                status: 400,
                body: r#"{"error":"this model does not support tools"}"#.to_string(),
                sse: false,
            })
        };
        let t = Scripted::new(vec![refuse(), refuse(), refuse(), refuse()]);
        let caps = probe_with(&t, "my-model");
        assert_eq!(caps.tools, Verdict::No);
        // The second ask on the wire must be the TOOL retry, not the next probe:
        // that is what "a second refusal" means, and it is what the old code did
        // not do before writing tools = No.
        let posted = t.posted.lock().unwrap();
        assert!(posted.len() >= 2, "asked once only: {posted:?}");
        assert!(posted[0].contains("tool_choice"), "the first ask is the fuller probe");
        assert!(
            !posted[1].contains("tool_choice") && !posted[1].contains("parallel_tool_calls"),
            "the second ask must be the tool retry: {}",
            posted[1]
        );
    }

}


#[cfg(test)]
mod v311_p1_tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Barrier};

    struct Scripted {
        get: Mutex<Option<Result<Answer, String>>>,
        posts: Mutex<VecDeque<Result<Answer, String>>>,
    }

    impl Scripted {
        fn new(get: Result<Answer, String>, posts: Vec<Result<Answer, String>>) -> Self {
            Self { get: Mutex::new(Some(get)), posts: Mutex::new(posts.into()) }
        }
    }

    impl ProbeTransport for Scripted {
        fn get(&self, _path: &str) -> Result<Answer, String> {
            self.get
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Err("no GET reply".into()))
        }
        fn post_json(&self, _path: &str, _body: &Value) -> Result<Answer, String> {
            self.posts
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err("no POST reply".into()))
        }
    }

    fn plain(status: u16, body: &str) -> Result<Answer, String> {
        Ok(Answer { status, body: body.to_string(), sse: false })
    }
    fn sse(status: u16, body: &str) -> Result<Answer, String> {
        Ok(Answer { status, body: body.to_string(), sse: true })
    }

    const MODELS: &str = r#"{"data":[{"id":"mock-large","context_length":128000}]}"#;
    const TOOLS_OK: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
    const TWO_CALLS: &str = r#"{"choices":[{"message":{"content":"","tool_calls":[
      {"id":"a","type":"function","function":{"name":"probe_ping","arguments":"{}"}},
      {"id":"b","type":"function","function":{"name":"probe_pong","arguments":"{}"}}]}}]}"#;
    const ONE_CALL_LENGTH: &str = r#"{"choices":[{"finish_reason":"length","message":{"content":"","tool_calls":[
      {"id":"a","type":"function","function":{"name":"probe_ping","arguments":"{}"}}]}}]}"#;
    const STREAM_OK: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n";

    #[test]
    fn p1_25_length_truncated_single_call_is_not_evidence_of_no_parallel_tools() {
        let t = Scripted::new(
            plain(200, MODELS),
            vec![
                plain(200, TOOLS_OK),
                plain(200, ONE_CALL_LENGTH),
                sse(200, STREAM_OK),
            ],
        );
        let caps = probe_with(&t, "mock-large");
        assert_eq!(
            caps.parallel_tools,
            Verdict::Unknown,
            "a max-token-truncated answer with one call proves nothing: {}",
            caps.note
        );
    }

    #[test]
    fn p1_25_upstream_error_body_does_not_disable_streaming() {
        let t = Scripted::new(
            plain(200, MODELS),
            vec![
                plain(200, TOOLS_OK),
                plain(200, TWO_CALLS),
                plain(400, r#"{"error":{"message":"upstream request failed"}}"#),
            ],
        );
        let caps = probe_with(&t, "mock-large");
        assert_eq!(
            caps.streaming,
            Verdict::Unknown,
            "'upstream' must not be read as rejecting the stream parameter: {}",
            caps.note
        );
    }

    #[test]
    fn p1_25_second_400_about_something_else_is_not_no_tools() {
        let t = Scripted::new(
            plain(404, "not found"),
            vec![
                plain(400, r#"{"error":"invalid parameter: tools"}"#),
                plain(400, r#"{"error":{"message":"model is overloaded"}}"#),
                sse(200, STREAM_OK),
            ],
        );
        let caps = probe_with(&t, "mock-large");
        assert_eq!(
            caps.tools,
            Verdict::Unknown,
            "a second refusal that never mentions tools is inconclusive: {}",
            caps.note
        );
    }

    #[test]
    fn p1_33_weak_negative_probe_is_unknown_reasoning_not_no() {
        let base = "https://weak-cap-p1-33.example/v1";
        let model = "m-p1-33";
        let r = crate::probe::ProbeReport {
            ok: false,
            wire: String::new(),
            efforts: vec![],
            models: vec![],
            note: "transport failed".into(),
            at: now_secs(),
            weak_evidence: true,
        };
        crate::probe::remember(base, model, &r);
        assert_eq!(
            reasoning_verdict(base, model),
            Verdict::Unknown,
            "weak evidence must not become a negative reasoning verdict"
        );
    }

    #[test]
    fn p1_25_concurrent_remember_keeps_every_key() {
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("CLOSE_CODE_HOME").ok();
        std::env::set_var("CLOSE_CODE_HOME", tmp.path());
        clear();

        let threads = 8usize;
        let rounds = 12usize;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::new();
        for t in 0..threads {
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                for r in 0..rounds {
                    b.wait();
                    let base = format!("https://p1-25-{t}-{r}.example/v1");
                    let caps = Capabilities {
                        tools: Verdict::Yes,
                        probed: true,
                        at: now_secs(),
                        ..Default::default()
                    };
                    remember(&base, "m", &caps);
                }
            }));
        }
        for h in handles {
            h.join().expect("worker");
        }
        let path = cache_path();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let map: HashMap<String, Capabilities> = serde_json::from_str(&text).unwrap_or_default();
        clear();
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        assert_eq!(
            map.len(),
            threads * rounds,
            "concurrent remember() lost entries: {} of {} kept",
            map.len(),
            threads * rounds
        );
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-55 same-family second place: capability::key_for had the identical
    /// case-sensitive scheme strip, colliding upper-case-scheme endpoints.
    #[test]
    fn p2_55_capability_cache_key_normalises_scheme_case() {
        assert_eq!(
            key_for("HTTPS://A.EXAMPLE/v1", "M"),
            key_for("https://a.example/v1", "m")
        );
    }
}

