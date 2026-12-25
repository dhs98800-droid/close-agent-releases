//! Endpoint capability probe (v1.0.96).
//!
//! The thinking engine carries a static table of dialects, keyed by host and
//! model family. That table can never know about a vendor that shipped
//! yesterday, and it cannot know whether a relay actually forwards the field it
//! claims to support. So instead of guessing forever, the app *asks the
//! endpoint*: it sends a handful of one-token requests, each carrying one
//! candidate thinking parameter, and records which one is accepted.
//!
//! Cost is bounded and tiny: `max_tokens: 1`, at most a dozen requests, once per
//! (host, model) and cached for a week. Everything is best-effort: a failed
//! probe never changes behaviour, it just leaves the static table in charge.
//!
//! Turn it off with `CLOSE_DISABLE_PROBE=1`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One candidate dialend: a body fragment plus the dialect name it proves.
struct Candidate {
    /// Dialect name understood by `thinking::wire_from_name`.
    name: &'static str,
    /// Human label used in the cached report / UI.
    label: &'static str,
    /// Key whose presence in an error body means "this endpoint refused it".
    probe_key: &'static str,
    /// Body fragment for the "on" request.
    on: fn() -> Value,
    /// Whether this dialect has an effort axis worth probing.
    efforts: bool,
}

fn candidates() -> Vec<Candidate> {
    vec![
        Candidate {
            name: "openai",
            label: "reasoning_effort",
            probe_key: "reasoning_effort",
            on: || json!({ "reasoning_effort": "low" }),
            efforts: true,
        },
        Candidate {
            name: "thinking-type-effort",
            label: "thinking{type}",
            probe_key: "thinking",
            on: || json!({ "thinking": { "type": "enabled" } }),
            efforts: false,
        },
        Candidate {
            name: "enable-thinking",
            label: "enable_thinking",
            probe_key: "enable_thinking",
            on: || json!({ "enable_thinking": true }),
            efforts: false,
        },
        Candidate {
            name: "qwen",
            label: "thinking_budget",
            probe_key: "thinking_budget",
            on: || json!({ "enable_thinking": true, "thinking_budget": 1024 }),
            efforts: false,
        },
        Candidate {
            name: "anthropic",
            label: "thinking{budget_tokens}",
            probe_key: "budget_tokens",
            on: || json!({ "thinking": { "type": "enabled", "budget_tokens": 1024 } }),
            efforts: false,
        },
        Candidate {
            name: "openrouter",
            label: "reasoning{effort}",
            probe_key: "reasoning",
            on: || json!({ "reasoning": { "effort": "low" } }),
            efforts: true,
        },
        Candidate {
            name: "gemini",
            label: "thinking_config{budget}",
            probe_key: "thinking_config",
            on: || json!({ "thinking_config": { "thinking_budget": 1024 } }),
            efforts: false,
        },
    ]
}

/// What we learned about one endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProbeReport {
    /// True when at least one parameter was accepted.
    pub ok: bool,
    /// Accepted dialect name (usable with `thinking::wire_from_name`).
    pub wire: String,
    /// Effort values the endpoint accepted, in ascending order.
    pub efforts: Vec<String>,
    /// Models advertised by `GET /models` (informational).
    pub models: Vec<String>,
    /// One-line summary for the UI / logs.
    pub note: String,
    /// Unix seconds when the probe ran.
    pub at: u64,
    /// True when at least one rejection did not name the field that was sent,
    /// so "no dialect was accepted" is a weak conclusion. v3.0.6 (P2): a weak
    /// negative is not written to the 7-day disk cache, so the next run tries
    /// again instead of repeating a guess for a week.
    #[serde(default)]
    pub weak_evidence: bool,
}

impl ProbeReport {
    fn summary(&self) -> String {
        if self.ok {
            let e = if self.efforts.is_empty() {
                "no effort axis".to_string()
            } else {
                format!("efforts: {}", self.efforts.join("/"))
            };
            format!("{} accepted ({})", self.wire, e)
        } else if !self.note.is_empty() {
            self.note.clone()
        } else {
            "no thinking parameter was accepted".to_string()
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_path() -> PathBuf {
    crate::paths::config_root().join("thinking_probe.json")
}

fn mem_cache() -> &'static Mutex<HashMap<String, ProbeReport>> {
    static C: OnceLock<Mutex<HashMap<String, ProbeReport>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cache key: host + model. The API key is deliberately NOT part of it, so a
/// rotated key does not force a re-probe.
fn key_for(base_url: &str, model: &str) -> String {
    // P2-55: lower-case FIRST. Stripping the scheme before lower-casing meant
    // `HTTPS://a.example/v1` kept its scheme and became host "https:", colliding
    // with every other upper-case-scheme endpoint and serving its capabilities.
    let lower = base_url.trim().to_lowercase();
    let host = lower
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("");
    format!("{host}|{}", model.trim().to_lowercase())
}

/// A cached report younger than `max_age` seconds, if any.
pub fn cached(base_url: &str, model: &str, max_age: u64) -> Option<ProbeReport> {
    let key = key_for(base_url, model);
    if let Ok(g) = mem_cache().lock() {
        if let Some(r) = g.get(&key) {
            if now_secs().saturating_sub(r.at) <= max_age {
                return Some(r.clone());
            }
        }
    }
    // Disk cache: read once, then serve from memory.
    let disk = read_disk();
    if let Some(r) = disk.get(&key) {
        if now_secs().saturating_sub(r.at) <= max_age {
            if let Ok(mut g) = mem_cache().lock() {
                g.insert(key.clone(), r.clone());
            }
            return Some(r.clone());
        }
    }
    None
}

fn read_disk() -> HashMap<String, ProbeReport> {
    std::fs::read_to_string(cache_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Serialises read-modify-write updates of the probe cache file (same family
/// as capability.rs P1-25: fixed `.json.tmp` + unlocked read/write lost keys).
fn disk_update_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn write_disk(map: &HashMap<String, ProbeReport>) {
    if let Ok(s) = serde_json::to_string_pretty(map) {
        let p = cache_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Atomic-ish: unique temp file per write, then rename.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = p.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
        if std::fs::write(&tmp, s).is_ok() {
            if std::fs::rename(&tmp, &p).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Store a report (memory + disk).
pub fn remember(base_url: &str, model: &str, report: &ProbeReport) {
    let key = key_for(base_url, model);
    if let Ok(mut g) = mem_cache().lock() {
        g.insert(key.clone(), report.clone());
    }
    // v3.0.6 (P2): a NEGATIVE verdict built on rejections that never named the
    // field is not evidence, and the disk cache keeps answers for 7 days. Keep
    // it in memory for this process (so the UI can show it) but let the next run
    // ask again.
    // P2-54: a positive report whose effort tiers were only partially probed
    // is likewise incomplete; keep it in memory for this process but do not
    // pin a missing tier in the 7-day disk cache.
    if report.weak_evidence {
        return;
    }
    let _guard = disk_update_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut disk = read_disk();
    disk.insert(key, report.clone());
    write_disk(&disk);
}

/// Drop every cached verdict (called when a profile's base_url changes).
pub fn clear() {
    if let Ok(mut g) = mem_cache().lock() {
        g.clear();
    }
    let _ = std::fs::remove_file(cache_path());
}

fn disabled() -> bool {
    matches!(
        std::env::var("CLOSE_DISABLE_PROBE").ok().as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

/// Local endpoints are Ollama / LM Studio / llama.cpp — their dialect is known
/// from the port and a probe would only cost time.
pub fn skip_for(base_url: &str) -> bool {
    let b = base_url.to_lowercase();
    b.contains("127.0.0.1")
        || b.contains("localhost")
        || b.contains("[::1]")
        || b.contains("0.0.0.0")
        || b.contains(":11434")
}

/// Does `body` look like the endpoint complaining about `key`?
/// Every field name any dialect might carry. A rejection that names *any* of
/// them is about thinking control, so it is safe to fall through to the next
/// dialect. A 400 that names none of them is about something else (bad model,
/// bad request shape) and must stop the probe instead of silently skipping a
/// dialect that would have worked.
const KNOWN_KEYS: &[&str] = &[
    "reasoning_effort",
    "reasoning",
    "thinking",
    "enable_thinking",
    "thinking_budget",
    "budget_tokens",
    "thinking_config",
];

/// Does this rejection actually name the field we probed?
///
/// v3.0.6 (P2): this accepted a rejection that named ANY known thinking key, so
/// a 400 about `reasoning_effort` was read as proof that `thinking_budget` was
/// unsupported -- one bad probe verdict for the whole dialect, cached for a
/// week. The rejection has to mention the key we sent.
fn rejection_names_a_key(body: &str, probe_key: &str) -> bool {
    let b = body.to_lowercase();
    let key = probe_key.trim().to_lowercase();
    if key.is_empty() {
        return false;
    }
    if !b.contains(&key) {
        return false;
    }
    b.contains("unknown")
        || b.contains("unrecognized")
        || b.contains("unsupported")
        || b.contains("not supported")
        || b.contains("not allowed")
        || b.contains("invalid")
        || b.contains("unexpected")
        || b.contains("extra")
        || b.contains("no such")
        || b.contains("does not")
        || b.contains("must not")
        || b.contains("not permitted")
        || b.contains("cannot")
}

fn chat_url(base_url: &str) -> String {
    format!("{}/chat/completions", base_url.trim_end_matches('/'))
}

fn auth(builder: reqwest::blocking::RequestBuilder, api_key: &str) -> reqwest::blocking::RequestBuilder {
    if api_key.trim().is_empty() {
        builder
    } else {
        builder.header("Authorization", format!("Bearer {}", api_key.trim()))
    }
}

/// One probe request. Returns `Ok(true)`, `Ok(false)` (clean rejection) or
/// `Err` when the answer is inconclusive (auth, quota, server error).
/// What one probe request proved about the field it sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeAnswer {
    /// The endpoint took the field.
    Accepted,
    /// The endpoint refused it AND said which field it was refusing.
    Rejected,
    /// A 400-family answer that did not name our field: something was wrong
    /// with the request, but nothing here says the dialect is unsupported.
    Ambiguous,
}

fn try_body(
    client: &reqwest::blocking::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    extra: Value,
    probe_key: &str,
) -> anyhow::Result<ProbeAnswer> {
    let mut body = json!({
        "model": model,
        "messages": [{ "role": "user", "content": "hi" }],
        "max_tokens": 1,
        "stream": false,
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let resp = auth(client.post(chat_url(base_url)).json(&body), api_key)
        .send()
        .map_err(|e| anyhow::anyhow!("transport: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp.text().unwrap_or_default();
    match status {
        200..=299 => Ok(ProbeAnswer::Accepted),
        // Auth / quota / rate-limit / server faults say nothing about the field.
        401 | 403 => Err(anyhow::anyhow!("auth rejected (HTTP {status})")),
        429 => Err(anyhow::anyhow!("rate limited (HTTP 429)")),
        500..=599 => Err(anyhow::anyhow!("server error (HTTP {status})")),
        400 | 404 | 422 => {
            // v3.0.6 (P2): only a rejection that NAMES THE FIELD WE SENT proves
            // the dialect is unsupported. A 400 about some other field used to
            // count as proof (any known key was enough), so one misleading
            // answer rejected every remaining dialect -- and that verdict was
            // then cached for a week.
            if rejection_names_a_key(&text, probe_key) {
                Ok(ProbeAnswer::Rejected)
            } else {
                Ok(ProbeAnswer::Ambiguous)
            }
        }
        _ => {
            if text.to_lowercase().contains("model") && text.to_lowercase().contains("not found") {
                Err(anyhow::anyhow!("model not found on this endpoint"))
            } else {
                Ok(ProbeAnswer::Rejected)
            }
        }
    }
}

/// Probe one endpoint. Blocking; call from a plain thread.
pub fn probe(base_url: &str, api_key: &str, model: &str) -> ProbeReport {
    probe_inner(base_url, api_key, model, false)
}

/// Same, but ignores the "local endpoint" shortcut. Used by tests and by any
/// caller that knowingly points at a non-Ollama local gateway.
pub fn probe_forced(base_url: &str, api_key: &str, model: &str) -> ProbeReport {
    probe_inner(base_url, api_key, model, true)
}

fn probe_inner(base_url: &str, api_key: &str, model: &str, force: bool) -> ProbeReport {
    let mut report = ProbeReport {
        at: now_secs(),
        ..Default::default()
    };
    if disabled() || (!force && skip_for(base_url)) || base_url.trim().is_empty() || model.trim().is_empty() {
        report.note = "probe skipped".into();
        // P1-33: "skipped" is not evidence that no dialect works.
        report.weak_evidence = true;
        return report;
    }
    // v1.0.102: first-party hosts have an authoritative static dialect; a
    // lenient 200 to an unknown field there is not evidence, so probing only
    // burns requests and pollutes the cache.
    if !force && crate::thinking::host_wire(base_url).is_some() {
        report.note = "first-party host: static dialect authoritative".into();
        // P1-33: this early return is "we did not ask", not "the endpoint
        // refused". Without weak_evidence the empty negative was written to the
        // 7-day disk cache and the capability check read it as Verdict::No.
        report.weak_evidence = true;
        return report;
    }
    let client = match crate::net::blocking_builder_for("provider:probe", base_url)
        .timeout(Duration::from_secs(20))
        .user_agent("Close-Agent/probe")
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            report.note = format!("client error: {e}");
            report.weak_evidence = true;
            return report;
        }
    };

    // Model list is informational: it tells the UI what this key can reach.
    if let Ok(resp) = auth(client.get(format!("{}/models", base_url.trim_end_matches('/'))), api_key).send() {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>() {
                if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                    report.models = arr
                        .iter()
                        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string))
                        .take(200)
                        .collect();
                }
            }
        }
    }

    let mut ambiguous = 0usize;
    for c in candidates() {
        match try_body(&client, base_url, api_key, model, (c.on)(), c.probe_key) {
            Ok(ProbeAnswer::Accepted) => {
                report.ok = true;
                report.wire = c.name.to_string();
                if c.efforts {
                    // Probe each tier independently: some vendors accept
                    // low|high only, and a rejection of `medium` must not hide
                    // that `high` works.
                    //
                    // P2-54: an inconclusive answer (transport error / ambiguous
                    // 400) used to be skipped silently, so a partial list was
                    // cached for 7 days as if it were the complete answer. Mark
                    // the report weak instead; Weak reports are not persisted.
                    let mut effort_uncertain = false;
                    for tier in ["low", "medium", "high", "max"] {
                        let body = if c.name == "openrouter" {
                            json!({ "reasoning": { "effort": tier } })
                        } else {
                            json!({ "reasoning_effort": tier })
                        };
                        match try_body(&client, base_url, api_key, model, body, c.probe_key) {
                            Ok(ProbeAnswer::Accepted) => report.efforts.push(tier.to_string()),
                            Ok(ProbeAnswer::Rejected) => {}
                            Ok(ProbeAnswer::Ambiguous) | Err(_) => effort_uncertain = true,
                        }
                    }
                    if effort_uncertain {
                        report.weak_evidence = true;
                        report.note = format!(
                            "{} — effort list is incomplete (at least one tier was inconclusive)",
                            c.label
                        );
                    }
                }
                if !report.weak_evidence {
                    report.note = format!("{} — {}", c.label, report.summary());
                }
                return report;
            }
            Ok(ProbeAnswer::Rejected) => continue,
            Ok(ProbeAnswer::Ambiguous) => {
                // Something was wrong with the request, but not with a field we
                // named: try the next dialect and remember that the evidence was
                // weak.
                ambiguous += 1;
                continue;
            }
            Err(e) => {
                // Inconclusive: keep whatever we have and say why. A transport,
                // auth, rate-limit or 5xx failure proves nothing about the
                // dialect, so it is weak evidence (P1-33) and must not be
                // written to the long-lived cache.
                report.note = format!("probe stopped: {e}");
                report.weak_evidence = true;
                return report;
            }
        }
    }
    report.note = if ambiguous == 0 {
        "no thinking parameter was accepted".to_string()
    } else {
        format!(
            "no thinking parameter was accepted ({ambiguous} rejection(s) did not name the field, \
             so this is not conclusive)"
        )
    };
    report.weak_evidence = ambiguous > 0;
    report
}

/// Probe in the background and cache the result. Never blocks the caller and
/// never panics; safe to call at startup and on every model switch.
pub fn probe_async(base_url: String, api_key: String, model: String) {
    if disabled() || skip_for(&base_url) {
        return;
    }
    std::thread::spawn(move || {
        let r = probe(&base_url, &api_key, &model);
        remember(&base_url, &model, &r);
        tracing::info!(wire = %r.wire, note = %r.note, "endpoint capability probe finished");
    });
}

/// Tuning the effort axis from a probe result: the effort values the endpoint
/// accepted, mapped onto our tiers (ascending). Empty when there is no axis.
pub fn efforts_for(base_url: &str, model: &str) -> Vec<String> {
    cached(base_url, model, 7 * 24 * 3600)
        .filter(|r| r.ok && !r.efforts.is_empty())
        .map(|r| r.efforts)
        .unwrap_or_default()
}

/// The dialect the endpoint proved it accepts, if a fresh report exists.
pub fn wire_for(base_url: &str, model: &str) -> Option<String> {
    cached(base_url, model, 7 * 24 * 3600)
        .filter(|r| r.ok && !r.wire.is_empty())
        .map(|r| r.wire)
}

#[cfg(test)]
pub(crate) fn env_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Minimal OpenAI-shaped mock: accepts only the body fragments listed in
    /// `accept_keys`, rejects everything else with a 400 that names the field.
    fn mock_server(accept: &'static [&'static str]) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming().take(32) {
                let mut s = stream.unwrap();
                // v1.0.103: read the FULL request before classifying it. A
                // single read() can return just the headers when the client
                // segments the write (seen on macOS 26), which made the mock
                // answer 200 to an empty body and the probe mis-report the
                // dialect. Loop until Content-Length bytes of body arrived.
                let mut data: Vec<u8> = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            data.extend_from_slice(&buf[..n]);
                            let text = String::from_utf8_lossy(&data);
                            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                                let clen: usize = head
                                    .lines()
                                    .find_map(|l| {
                                        let lower = l.to_ascii_lowercase();
                                        lower.strip_prefix("content-length:")
                                            .map(|v| v.trim().parse().unwrap_or(0))
                                    })
                                    .unwrap_or(0);
                                if body.len() >= clen {
                                    break;
                                }
                            }
                        }
                    }
                }
                let req = String::from_utf8_lossy(&data).to_string();
                let is_models = req.contains("/models");
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let (code, payload) = if is_models {
                    (200u16, json!({"data":[{"id":"mock-large"},{"id":"mock-mini"}]}))
                } else {
                    // Which known key does this body carry?
                    let mut hit: Option<&str> = None;
                    for k in ["reasoning_effort", "thinking", "enable_thinking", "thinking_budget", "reasoning", "thinking_config"] {
                        if body.contains(&format!("\"{k}\"")) {
                            hit = Some(k);
                            break;
                        }
                    }
                    match hit {
                        Some(k) if accept.contains(&k) => (200, json!({"choices":[{"message":{"content":"ok"}}]})),
                        Some(k) => (400, json!({"error":{"message":format!("unknown parameter: {k}")}})),
                        None => (200, json!({"choices":[{"message":{"content":"ok"}}]})),
                    }
                };
                let resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.to_string().len(),
                    payload
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}/v1")
    }

    /// v3.0.6 (P2): a rejection that named a DIFFERENT thinking key was read as
    /// "this probe key is unsupported", so one misleading 400 produced a wrong
    /// dialect verdict that was then cached for a week.
    #[test]
    fn a_rejection_must_name_the_key_we_probed() {
        assert!(rejection_names_a_key(
            "unknown field 'thinking_budget'",
            "thinking_budget"
        ));
        assert!(
            !rejection_names_a_key(
                "unknown field 'reasoning_effort'",
                "thinking_budget"
            ),
            "a rejection about another field proves nothing about ours"
        );
        assert!(
            !rejection_names_a_key("invalid model for this endpoint", "thinking_budget"),
            "an unrelated 400 is not a rejection of the dialect"
        );
    }

    #[test]
    fn probe_finds_an_openai_effort_endpoint() {
        let base = mock_server(&["reasoning_effort"]);
        let r = probe_forced(&base, "", "mock-large");
        assert!(r.ok, "expected acceptance, got: {}", r.note);
        assert_eq!(r.wire, "openai");
        assert_eq!(r.efforts, vec!["low", "medium", "high", "max"]);
        assert_eq!(r.models, vec!["mock-large", "mock-mini"]);
    }

    #[test]
    fn probe_falls_through_to_the_next_dialect() {
        let base = mock_server(&["enable_thinking"]);
        let r = probe_forced(&base, "", "mock-mini");
        assert!(r.ok, "expected acceptance, got: {}", r.note);
        assert_eq!(r.wire, "enable-thinking");
        assert!(r.efforts.is_empty(), "this dialect has no effort axis");
    }

    #[test]
    fn probe_reports_nothing_when_no_dialect_is_accepted() {
        let base = mock_server(&[]);
        let r = probe_forced(&base, "", "mock-mini");
        assert!(!r.ok);
        assert!(r.wire.is_empty());
        assert!(r.note.contains("no thinking parameter"), "note was: {}", r.note);
    }

    #[test]
    fn probe_skips_local_endpoints() {
        let r = probe("http://127.0.0.1:11434/v1", "", "llama3");
        assert!(!r.ok);
        assert_eq!(r.note, "probe skipped");
    }

    #[test]
    fn cache_roundtrips_through_disk() {
        // `CLOSE_CODE_HOME` is read on every `config_root()` call, unlike
        // `HOME` which is memoised in a `OnceLock`. Pointing the former at a
        // temp dir keeps the test hermetic even when other tests ran first.
        let _guard = env_lock().lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("CLOSE_CODE_HOME").ok();
        std::env::set_var("CLOSE_CODE_HOME", tmp.path());
        clear();
        let r = ProbeReport {
            ok: true,
            wire: "openai".into(),
            efforts: vec!["low".into(), "high".into()],
            models: vec![],
            note: "x".into(),
            at: now_secs(),
            weak_evidence: false,
        };
        remember("https://api.example.com/v1", "m1", &r);
        // Drop memory cache by clearing it, keep disk.
        if let Ok(mut g) = mem_cache().lock() {
            g.clear();
        }
        let back = cached("https://api.example.com/v1", "m1", 60).expect("disk cache hit");
        assert_eq!(back.wire, "openai");
        assert_eq!(efforts_for("https://api.example.com/v1", "m1"), vec!["low", "high"]);
        clear();
        match prev {
            Some(h) => std::env::set_var("CLOSE_CODE_HOME", h),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
    }
}


#[cfg(test)]
mod v311_p1_tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn p1_33_first_party_shortcut_is_weak_evidence() {
        let r = probe("https://api.deepseek.com/v1", "k", "deepseek-chat");
        assert!(!r.ok);
        assert!(
            r.weak_evidence,
            "a first-party static shortcut is 'not probed', not a negative verdict: {r:?}"
        );
    }

    #[test]
    fn p1_33_rate_limited_probe_is_weak_and_not_persisted() {
        use std::io::{Read, Write};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming().take(8) {
                let Ok(mut s) = stream else { break };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let body = r#"{"error":{"message":"rate limited"}}"#;
                let resp = format!(
                    "HTTP/1.1 429 X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        let base = format!("http://{}", addr);
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("CLOSE_CODE_HOME").ok();
        std::env::set_var("CLOSE_CODE_HOME", tmp.path());
        let r = probe_forced(&base, "", "m-p1-33");
        assert!(!r.ok);
        assert!(r.weak_evidence, "a 429 proves nothing: {r:?}");
        remember(&base, "m-p1-33", &r);
        let disk = std::fs::read_to_string(cache_path()).unwrap_or_default();
        let key = key_for(&base, "m-p1-33");
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        assert!(
            !disk.contains(&key),
            "a weak negative must not be written to the 7-day disk cache"
        );
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// P2-55: the scheme was stripped case-sensitively, so an upper-case
    /// scheme left the host as "https:" and collided with every other one.
    #[test]
    fn p2_55_cache_key_normalises_scheme_case() {
        assert_eq!(
            key_for("HTTPS://A.EXAMPLE/v1", "M"),
            key_for("https://a.example/v1", "m")
        );
        assert_eq!(key_for("HTTP://Relay.Example:8080/v1", "M"), "relay.example:8080|m");
    }

    /// P2-54: one effort tier answered 500 (inconclusive). The report must be
    /// marked weak and must not be pinned in the 7-day disk cache as if the
    /// remaining list were complete.
    #[test]
    fn p2_54_inconclusive_effort_tier_marks_weak_and_is_not_persisted() {
        let _g = env_lock().lock().unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming().take(24) {
                let Ok(mut s) = stream else { break };
                let mut data: Vec<u8> = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            data.extend_from_slice(&buf[..n]);
                            let text = String::from_utf8_lossy(&data);
                            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                                let clen: usize = head
                                    .lines()
                                    .find_map(|l| {
                                        let lower = l.to_ascii_lowercase();
                                        lower
                                            .strip_prefix("content-length:")
                                            .map(|v| v.trim().parse().unwrap_or(0))
                                    })
                                    .unwrap_or(0);
                                if body.len() >= clen {
                                    break;
                                }
                            }
                        }
                    }
                }
                let req = String::from_utf8_lossy(&data).to_string();
                let is_models = req.starts_with("GET /models");
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let (code, payload) = if is_models {
                    (200u16, json!({"data": [{"id": "m-partial"}]}))
                } else if body.contains("\"reasoning_effort\":\"medium\"") {
                    (500, json!({"error": {"message": "overloaded"}}))
                } else {
                    (200, json!({"choices": [{"message": {"content": "ok"}}]}))
                };
                let resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.to_string().len(),
                    payload
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        let base = format!("http://{addr}/v1");
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("CLOSE_CODE_HOME").ok();
        std::env::set_var("CLOSE_CODE_HOME", tmp.path());
        clear();
        let r = probe_forced(&base, "", "m-partial");
        assert!(r.ok, "the dialect itself was accepted: {r:?}");
        assert_eq!(r.efforts, vec!["low", "high", "max"]);
        assert!(r.weak_evidence, "an inconclusive tier makes the effort list incomplete: {r:?}");
        remember(&base, "m-partial", &r);
        let disk = std::fs::read_to_string(cache_path()).unwrap_or_default();
        let key = key_for(&base, "m-partial");
        clear();
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        assert!(!disk.contains(&key), "a partial report must not be cached for 7 days: {disk}");
    }
}

