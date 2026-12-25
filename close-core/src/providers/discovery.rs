//! v1.0.113 — "paste a key, see the models".
//!
//! The old flow asked the user to type a model id from memory. This module
//! asks the endpoint itself, using the SAME credential and the SAME protocol
//! the chat request will use, then reports what the account can actually call.
//!
//! Design rules:
//!   * never guess: a failed lookup returns an error, not a fabricated list;
//!   * every probe is bounded (15 s) so a wrong base URL cannot freeze the UI;
//!   * the API key is only ever placed in an auth header, never in a URL that
//!     could end up in a log.

use std::time::Duration;

use anyhow::{anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{anthropic_root, gemini_root, ApiWire};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelEntry {
    /// The id to send on the wire (e.g. `claude-sonnet-4-20250514`).
    pub id: String,
    /// Human name when the provider reports one.
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub context_window: u64,
    #[serde(default)]
    pub vision: bool,
    /// Where the model NAME came from: `endpoint` or `catalog`.
    #[serde(default)]
    pub source: String,
    /// v1.0.125 (P1-2): where the CONTEXT WINDOW came from.
    ///
    /// * `endpoint` — the provider told us (`context_length`, `max_model_len`,
    ///   `inputTokenLimit`, …). This is a fact.
    /// * `catalog`  — our static table knew the model family.
    /// * `guessed`  — neither: a heuristic default.
    ///
    /// 1.0.124 labelled every OpenAI-compatible entry `source: "endpoint"` even
    /// though its window came from the local table and its vision flag from a
    /// substring heuristic. A half-true record is worse than an honest guess,
    /// because the UI cannot tell the user which numbers to trust.
    #[serde(default)]
    pub window_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Discovery {
    pub models: Vec<ModelEntry>,
    pub wire_api: String,
    pub base_url: String,
    /// True when the endpoint did not answer and the curated catalog was used.
    pub fallback: bool,
    #[serde(default)]
    pub message: String,
}

/// Append a preset's path prefix to a HOST-ONLY base URL.
///
/// Same rule as `VendorPreset::endpoint_base`: a base that already carries a
/// path is authoritative and is never rewritten.
pub(crate) fn join_prefix(base: &str, path_prefix: &str) -> String {
    // Trim the base FIRST: a trailing slash is not a path, but a naive
    // `rest.contains('/')` check would read one as if it were.
    let base = base.trim_end_matches('/');
    let prefix = path_prefix.trim().trim_end_matches('/');
    if base.is_empty() || prefix.is_empty() || !prefix.starts_with('/') {
        return base.to_string();
    }
    let after_scheme = base.split_once("://").map(|(_, rest)| rest).unwrap_or(base);
    if after_scheme.contains('/') {
        return base.to_string();
    }
    format!("{base}{prefix}")
}

fn client(base: &str) -> anyhow::Result<reqwest::blocking::Client> {
    // A model-discovery request can target a local server; the system proxy
    // must not swallow it (see `close_core::net`).
    Ok(crate::net::blocking_builder_for("provider:discovery", base)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .build()?)
}

/// Normalise an OpenAI-compatible base URL for the `/models` lookup.
fn openai_models_url(base: &str) -> String {
    let mut b = base.trim().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/completions"] {
        if let Some(pos) = b.find(suffix) {
            b.truncate(pos);
        }
    }
    if b.ends_with("/models") {
        return b;
    }
    format!("{b}/models")
}

pub fn discover(wire: ApiWire, base_url: &str, api_key: &str) -> anyhow::Result<Discovery> {
    discover_with_prefix(wire, base_url, api_key, "")
}

/// v1.0.125 (P2-2): discover through a vendor preset's path prefix.
///
/// A relay is rarely mounted on `/v1`. When a preset says the API lives under
/// `/api/v1` or `/openai/v1`, the probe must ask THERE — otherwise the user gets
/// "the endpoint answered but listed no models" (or a 404) for a station that
/// works perfectly in a browser. `path_prefix` is empty for every ordinary host.
pub fn discover_with_prefix(
    wire: ApiWire,
    base_url: &str,
    api_key: &str,
    path_prefix: &str,
) -> anyhow::Result<Discovery> {
    let key = api_key.trim();
    let base = join_prefix(base_url.trim(), path_prefix);
    match discover_live_base(wire, &base, key) {
        Ok(models) => Ok(Discovery {
            models,
            wire_api: wire.as_str().to_string(),
            base_url: base,
            fallback: false,
            message: String::new(),
        }),
        Err(e) => {
            // A curated catalog is honest as long as it is labelled as such:
            // the UI shows "suggestions" and the user can still type an id.
            let fallback = catalog(wire, &base, key);
            if fallback.is_empty() {
                return Err(e);
            }
            Ok(Discovery {
                models: fallback,
                wire_api: wire.as_str().to_string(),
                base_url: base,
                fallback: true,
                message: format!("Live lookup failed ({e}); showing built-in suggestions."),
            })
        }
    }
}

/// Live model discovery only — never substitutes the curated catalog.
///
/// v3.1.1 (G04): the first-run "Test connection" button must not report a
/// green check for a list Close itself invented. A failed live lookup is an
/// error the caller can classify and show as a human sentence.
pub fn discover_live_with_prefix(
    wire: ApiWire,
    base_url: &str,
    api_key: &str,
    path_prefix: &str,
) -> anyhow::Result<Vec<ModelEntry>> {
    let key = api_key.trim();
    let base = join_prefix(base_url.trim(), path_prefix);
    discover_live_base(wire, &base, key)
}

fn discover_live_base(wire: ApiWire, base: &str, key: &str) -> anyhow::Result<Vec<ModelEntry>> {
    let mut models = match wire {
        ApiWire::OpenAi | ApiWire::Gateway => discover_openai(base, key),
        ApiWire::Anthropic => discover_anthropic(base, key),
        ApiWire::Gemini => discover_gemini(base, key),
    }?;
    models.sort_by(|a, b| a.id.to_lowercase().cmp(&b.id.to_lowercase()));
    models.dedup_by(|a, b| a.id.eq_ignore_ascii_case(&b.id));
    if models.is_empty() {
        bail!("the endpoint answered but listed no models");
    }
    Ok(models)
}

fn discover_openai(base: &str, key: &str) -> anyhow::Result<Vec<ModelEntry>> {
    let url = openai_models_url(base);
    let client = client(base)?;
    let mut rb = client.get(&url);
    if !key.is_empty() {
        rb = rb.header("Authorization", format!("Bearer {key}"));
    }
    let resp = rb.send().map_err(|e| anyhow!("cannot reach {url}: {e}"))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        bail!("{url} returned HTTP {}: {}", status.as_u16(), snippet(&text));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| anyhow!("{url}: bad JSON: {e}"))?;
    let arr = v
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| v.get("models").and_then(|m| m.as_array()))
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .or_else(|| item.get("name"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if id.trim().is_empty() {
            continue;
        }
        let mut entry = entry_from_id(&id, item.get("owned_by").and_then(|x| x.as_str()).unwrap_or(""));
        // v1.0.125 (P1-2): the endpoint's own number wins over our table.
        if let Some(w) = window_from_item(&item) {
            entry.context_window = w;
            entry.window_source = "endpoint".to_string();
        }
        out.push(entry);
    }
    Ok(out)
}

fn discover_anthropic(base: &str, key: &str) -> anyhow::Result<Vec<ModelEntry>> {
    let root = anthropic_root(base);
    let client = client(&root)?;
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..10 {
        let mut url = format!("{root}/v1/models?limit=100");
        if let Some(a) = &after {
            url.push_str("&after_id=");
            url.push_str(&percent(a));
        }
        let mut rb = client.get(&url).header("anthropic-version", "2023-06-01");
        if !key.is_empty() {
            rb = rb.header("x-api-key", key);
        }
        let resp = rb.send().map_err(|e| anyhow!("cannot reach {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            bail!("{url} returned HTTP {}: {}", status.as_u16(), snippet(&text));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| anyhow!("{url}: bad JSON: {e}"))?;
        for item in v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default() {
            let id = item.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if id.trim().is_empty() {
                continue;
            }
            let mut e = entry_from_id(&id, "anthropic");
            if let Some(name) = item.get("display_name").and_then(|x| x.as_str()) {
                if !name.trim().is_empty() {
                    e.display_name = name.to_string();
                }
            }
            // The listing has no window today; read it if the API starts
            // reporting one, instead of silently preferring the local table.
            if let Some(w) = window_from_item(&item) {
                e.context_window = w;
                e.window_source = "endpoint".to_string();
            }
            out.push(e);
        }
        let has_more = v.get("has_more").and_then(|x| x.as_bool()).unwrap_or(false);
        if !has_more {
            break;
        }
        let next = v.get("last_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if next.is_empty() || after.as_deref() == Some(next.as_str()) {
            break;
        }
        after = Some(next);
    }
    Ok(out)
}

fn discover_gemini(base: &str, key: &str) -> anyhow::Result<Vec<ModelEntry>> {
    let root = gemini_root(base);
    let client = client(&root)?;
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    for _ in 0..10 {
        let mut url = format!("{root}/models?pageSize=1000");
        if let Some(p) = &page {
            url.push_str("&pageToken=");
            url.push_str(&percent(p));
        }
        let mut rb = client.get(&url);
        if !key.is_empty() {
            rb = rb.header("x-goog-api-key", key);
        }
        let resp = rb.send().map_err(|e| anyhow!("cannot reach {url}: {e}"))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            bail!("{url} returned HTTP {}: {}", status.as_u16(), snippet(&text));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| anyhow!("{url}: bad JSON: {e}"))?;
        for item in v.get("models").and_then(|m| m.as_array()).cloned().unwrap_or_default() {
            let name = item
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim_start_matches("models/")
                .to_string();
            if name.is_empty() {
                continue;
            }
            // Skip embedding / AQA models: they cannot run a chat turn.
            let methods = item
                .get("supportedGenerationMethods")
                .and_then(|m| m.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>())
                .unwrap_or_default();
            if !methods.is_empty() && !methods.contains(&"generateContent") {
                continue;
            }
            let mut e = entry_from_id(&name, "google");
            if let Some(dn) = item.get("displayName").and_then(|x| x.as_str()) {
                if !dn.trim().is_empty() {
                    e.display_name = dn.to_string();
                }
            }
            if let Some(w) = item.get("inputTokenLimit").and_then(|x| x.as_u64()) {
                if w > 0 {
                    e.context_window = w;
                    e.window_source = "endpoint".to_string();
                }
            }
            if let Some(w) = window_from_item(&item) {
                e.context_window = w;
                e.window_source = "endpoint".to_string();
            }
            out.push(e);
        }
        let next = v.get("nextPageToken").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if next.is_empty() {
            break;
        }
        page = Some(next);
    }
    Ok(out)
}

fn entry_from_id(id: &str, owner: &str) -> ModelEntry {
    // v1.0.125: `_opt` so an unknown family is labelled `guessed`, not `catalog`.
    let known = crate::config::known_context_window_opt(id);
    let ctx = known.unwrap_or_else(|| {
        let l = id.to_ascii_lowercase();
        if l.contains("claude") {
            200_000
        } else if l.contains("gemini") {
            1_048_576
        } else if l.contains("gpt") {
            128_000
        } else {
            32_768
        }
    });
    ModelEntry {
        id: id.to_string(),
        display_name: String::new(),
        context_window: ctx,
        vision: vision_likely(id, owner),
        source: "endpoint".to_string(),
        window_source: if known.is_some() { "catalog" } else { "guessed" }.to_string(),
    }
}

/// Fields real endpoints use for their context window, in the order they are
/// trusted when several are present. Covers OpenAI-compatible gateways
/// (vLLM, LM Studio, one-api/new-api), OpenRouter-style catalogs and the
/// Anthropic listing's future shape.
const WINDOW_FIELDS: &[&str] = &[
    "context_length",
    "context_window",
    "max_model_len",
    "max_input_tokens",
    "max_sequence_length",
    "inputTokenLimit",
    "input_token_limit",
    "max_context_length",
];

/// Read a context window out of one catalog item.
///
/// v1.0.125 (P1-2): Gemini already read `inputTokenLimit`; the same treatment
/// is now applied to every wire. Relay catalogs often nest the value one level
/// down (`meta` / `limits` / `top_provider`), so those are checked too — a
/// window we can read is always better than a table lookup.
pub fn window_from_item(item: &Value) -> Option<u64> {
    fn direct(v: &Value) -> Option<u64> {
        for field in WINDOW_FIELDS {
            if let Some(n) = v.get(*field).and_then(|x| x.as_u64()) {
                if n > 0 {
                    return Some(n);
                }
            }
        }
        None
    }
    if let Some(n) = direct(item) {
        return Some(n);
    }
    for nested in ["meta", "metadata", "limits", "top_provider", "capabilities"] {
        if let Some(child) = item.get(nested) {
            if let Some(n) = direct(child) {
                return Some(n);
            }
        }
    }
    None
}

pub fn vision_likely(id: &str, owner: &str) -> bool {
    let s = format!("{} {}", id.to_ascii_lowercase(), owner.to_ascii_lowercase());
    [
        "vision",
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "claude-3",
        "claude-4",
        "claude-sonnet",
        "claude-opus",
        "gemini",
        "glm-4v",
        "qwen-vl",
        "qwen2-vl",
        "qwen2.5-vl",
        "qwen3-vl",
        "llava",
        "pixtral",
        "minicpm-v",
        "internvl",
        "molmo",
        "idefics",
        "paligemma",
        "grok-2-vision",
        "grok-4",
        "kimi-vl",
        "doubao-vision",
        "step-1v",
        "yi-vl",
    ]
    .iter()
    .any(|needle| s.contains(needle))
}

/// Curated suggestions for first-party vendors. These are SHOWN AS SUGGESTIONS
/// when the live endpoint cannot be reached (wrong key, offline, relay without
/// `/models`) — never silently treated as an authoritative account list.
pub fn catalog(wire: ApiWire, base_url: &str, _key: &str) -> Vec<ModelEntry> {
    let host = base_url.to_ascii_lowercase();
    let (ids, owner): (&[&str], &str) = match wire {
        ApiWire::Anthropic => (
            &[
                "claude-sonnet-4-20250514",
                "claude-opus-4-20250514",
                "claude-3-7-sonnet-latest",
                "claude-3-5-haiku-latest",
            ],
            "anthropic",
        ),
        ApiWire::Gateway => (&[], "gateway"),
        ApiWire::Gemini => (
            &[
                "gemini-2.5-pro",
                "gemini-2.5-flash",
                "gemini-2.0-flash",
                "gemini-1.5-pro",
            ],
            "google",
        ),
        ApiWire::OpenAi => {
            // Data-driven host → fallback suggestions table: every vendor is an
            // equal row (no vendor-specific branch in the lookup code).
            const HOST_CATALOG: &[(&[&str], &[&str], &str)] = &[
                (&["deepseek"], &["deepseek-chat", "deepseek-reasoner", "deepseek-v4-flash"], "deepseek"),
                (&["dashscope", "aliyun"], &["qwen-max", "qwen-plus", "qwen-turbo", "qwen3.8", "qwen-flash", "qwen3-coder-plus"], "alibaba"),
                (&["bigmodel", "zhipu"], &["glm-4.6", "glm-4.5", "glm-4-plus", "glm-4-flash"], "zhipu"),
                (&["moonshot"], &["kimi-k2-0905-preview", "moonshot-v1-128k"], "moonshot"),
                (&["minimax"], &["MiniMax-M4", "MiniMax-M4-Flash", "MiniMax-M3", "MiniMax-Text-01", "abab6.5s-chat"], "minimax"),
                (&["openai.com"], &["gpt-4o", "gpt-4o-mini", "o4-mini"], "openai"),
                (&["openrouter"], &["anthropic/claude-sonnet-4", "openai/gpt-4o", "google/gemini-2.5-pro", "deepseek/deepseek-chat"], "openrouter"),
                (&["siliconflow"], &["deepseek-ai/DeepSeek-V3", "Qwen/Qwen2.5-72B-Instruct"], "siliconflow"),
                (&["11434", "ollama"], &["qwen2.5:7b", "llama3.2:3b", "deepseek-r1:7b"], "ollama"),
            ];
            HOST_CATALOG
                .iter()
                .find(|(needles, _, _)| needles.iter().any(|n| host.contains(n)))
                .map(|(_, ids, owner)| (*ids, *owner))
                .unwrap_or((&[], "custom"))
        }
    };
    ids.iter()
        .map(|id| {
            let mut e = entry_from_id(id, owner);
            e.source = "catalog".to_string();
            e
        })
        .collect()
}

fn snippet(body: &str) -> String {
    body.trim().replace('\n', " ").chars().take(240).collect()
}

fn percent(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => out.push(ch),
            other => {
                let mut buf = [0u8; 4];
                for byte in other.encode_utf8(&mut buf).as_bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_models_url_handles_pasted_endpoints() {
        assert_eq!(openai_models_url("https://api.deepseek.com/v1"), "https://api.deepseek.com/v1/models");
        assert_eq!(openai_models_url("https://x/v1/chat/completions"), "https://x/v1/models");
        assert_eq!(openai_models_url("https://x/v1/models"), "https://x/v1/models");
    }

    #[test]
    fn catalog_is_labelled_and_never_empty_for_a_known_host() {
        let list = catalog(ApiWire::Anthropic, "https://api.anthropic.com", "");
        assert!(!list.is_empty());
        assert!(list.iter().all(|m| m.source == "catalog"));
        assert!(list.iter().any(|m| m.id.contains("claude")));
    }

    #[test]
    fn context_window_is_filled_for_discovered_models() {
        let e = entry_from_id("claude-sonnet-4-20250514", "anthropic");
        assert_eq!(e.context_window, 200_000);
        assert!(e.vision);
        assert_eq!(e.window_source, "catalog");
        let e2 = entry_from_id("gemini-2.5-pro", "google");
        assert_eq!(e2.context_window, 1_048_576);
    }

    // ===== v1.0.125 (P1-2): endpoint-reported windows ====================

    use std::io::{Read, Write};

    /// Serve exactly one HTTP response on a loopback port. A real socket is the
    /// point: the test must exercise the same path a relay does.
    fn serve_once(body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    // v1.0.125 (P2-2): a relay mounted under /api/v1 is probed there.
    #[test]
    fn a_path_prefix_moves_the_probe() {
        let base = serve_once(r#"{"data":[{"id":"qwen-max","context_length":131072}]}"#);
        let models = discover_with_prefix(ApiWire::OpenAi, &base, "", "/api/v1").unwrap();
        assert_eq!(models.models.len(), 1);
        assert_eq!(models.models[0].context_window, 131_072);
        assert_eq!(
            models.base_url,
            format!("{base}/api/v1"),
            "the reported base must be the URL actually probed"
        );
        assert_eq!(join_prefix("https://relay.example.com", "/api/v1"), "https://relay.example.com/api/v1");
        assert_eq!(join_prefix("https://relay.example.com/", "/api/v1"), "https://relay.example.com/api/v1");
        assert_eq!(join_prefix("https://relay.example.com/other/v1", "/api/v1"), "https://relay.example.com/other/v1");
        assert_eq!(join_prefix("https://relay.example.com", ""), "https://relay.example.com");
    }

    #[test]
    fn a_fake_endpoint_context_length_becomes_the_window() {
        let base = serve_once(
            r#"{"data":[{"id":"deepseek-chat","owned_by":"deepseek","context_length":1000000}]}"#,
        );
        let models = discover_openai(&base, "").unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(
            models[0].context_window, 1_000_000,
            "the endpoint's own number must win over the 128K table"
        );
        assert_eq!(models[0].window_source, "endpoint");
    }

    #[test]
    fn alternate_window_field_names_are_understood() {
        let base = serve_once(
            r#"{"data":[{"id":"m-a","max_model_len":262144},{"id":"m-b","max_input_tokens":131072},{"id":"m-c","context_window":65536},{"id":"m-d","max_sequence_length":32768}]}"#,
        );
        let models = discover_openai(&base, "").unwrap();
        let by_id = |id: &str| models.iter().find(|m| m.id == id).unwrap().clone();
        assert_eq!(by_id("m-a").context_window, 262_144);
        assert_eq!(by_id("m-b").context_window, 131_072);
        assert_eq!(by_id("m-c").context_window, 65_536);
        assert_eq!(by_id("m-d").context_window, 32_768);
        assert!(models.iter().all(|m| m.window_source == "endpoint"));
    }

    #[test]
    fn nested_relay_metadata_is_understood() {
        let item: serde_json::Value =
            serde_json::from_str(r#"{"id":"x","meta":{"context_length":500000}}"#).unwrap();
        assert_eq!(window_from_item(&item), Some(500_000));
        let empty: serde_json::Value = serde_json::from_str(r#"{"id":"x"}"#).unwrap();
        assert_eq!(window_from_item(&empty), None);
    }

    #[test]
    fn a_window_we_did_not_read_is_labelled_catalog_or_guessed() {
        let base = serve_once(r#"{"data":[{"id":"deepseek-chat"},{"id":"totally-unknown-model"}]}"#);
        let models = discover_openai(&base, "").unwrap();
        let known = models.iter().find(|m| m.id == "deepseek-chat").unwrap();
        assert_eq!(known.context_window, 128_000);
        assert_eq!(known.window_source, "catalog", "table hit must not claim endpoint");
        let unknown = models.iter().find(|m| m.id == "totally-unknown-model").unwrap();
        assert_eq!(unknown.context_window, 32_768);
        assert_eq!(unknown.window_source, "guessed");
    }
}
