//! Connection test for the first-run wizard (v3.1.1, G04).
//!
//! "Test connection" must answer one question: will the chat request the app
//! is about to make actually work? For an OpenAI-compatible endpoint that
//! means a real 1-token /chat/completions call with the same base URL, key and
//! model the runtime will use — not just a TCP ping and not a fabricated
//! catalog. Every failure is classified into a stable machine code plus one
//! short English sentence; the GUI maps the code to its own localized text, so
//! a raw reqwest error never reaches the user as a wall of English.

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::providers::ApiWire;

/// Result of one connection test. Serialized straight to the HTTP response.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectionVerdict {
    pub success: bool,
    /// Stable machine code: ok | invalid_base_url | unreachable | timeout |
    /// auth_failed | not_found | model_not_found | bad_request | rate_limited |
    /// server_error | http_error | bad_response | no_models.
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// One short English sentence (the GUI localizes by code).
    pub message: String,
    /// Model ids discovered when the test ran a model-list lookup.
    #[serde(default)]
    pub models: Vec<String>,
    pub wire_api: String,
    pub base_url: String,
    pub latency_ms: u64,
}

const MSG_UNREACHABLE: &str =
    "Cannot reach the endpoint. Check the address and that the server is running.";
const MSG_NO_MODELS: &str = "The endpoint answered but listed no models.";
const MSG_BAD_RESPONSE: &str =
    "The endpoint answered, but not with a valid API response. Check the base URL.";

fn verdict(
    started: Instant,
    wire: ApiWire,
    base_url: &str,
    success: bool,
    code: &str,
    status: Option<u16>,
    message: impl Into<String>,
    models: Vec<String>,
) -> ConnectionVerdict {
    ConnectionVerdict {
        success,
        code: code.to_string(),
        status,
        message: message.into(),
        models,
        wire_api: wire.as_str().to_string(),
        base_url: base_url.to_string(),
        latency_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
    }
}

/// Shorten an error body for the one-line message. Control chars collapse to
/// spaces and the result is capped, so a proxy HTML error page cannot flood
/// the UI.
fn snippet(body: &str) -> String {
    let flat: String = body
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out: String = flat.chars().take(160).collect();
    if flat.chars().count() > 160 {
        out.push('…');
    }
    out
}

fn classify_status(status: u16, body: &str) -> (&'static str, String) {
    match status {
        401 | 403 => (
            "auth_failed",
            format!("The endpoint rejected the API key (HTTP {status})."),
        ),
        404 => (
            "not_found",
            format!("The endpoint answered HTTP 404: check the base URL and the model name."),
        ),
        400 | 422 => {
            let detail = snippet(body);
            if detail.is_empty() {
                ("bad_request", format!("The endpoint rejected the request (HTTP {status})."))
            } else {
                (
                    "bad_request",
                    format!("The endpoint rejected the request (HTTP {status}): {detail}"),
                )
            }
        }
        429 => (
            "rate_limited",
            "The endpoint is rate limiting requests (HTTP 429). Wait a moment and retry.".to_string(),
        ),
        500..=599 => (
            "server_error",
            format!("The endpoint reported a server error (HTTP {status})."),
        ),
        _ => ("http_error", format!("The endpoint answered HTTP {status}.")),
    }
}

fn extract_status(msg: &str) -> Option<u16> {
    let after = msg.split("HTTP ").nth(1)?;
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok()
}

fn classify_discovery_error(msg: &str) -> (&'static str, Option<u16>, String) {
    if let Some(status) = extract_status(msg) {
        let (code, message) = classify_status(status, msg);
        return (code, Some(status), message);
    }
    if msg.contains("listed no models") {
        return ("no_models", None, MSG_NO_MODELS.to_string());
    }
    if msg.contains("bad JSON") {
        return ("bad_response", None, MSG_BAD_RESPONSE.to_string());
    }
    if msg.contains("cannot reach")
        || msg.contains("timed out")
        || msg.contains("timeout")
        || msg.contains("connection")
        || msg.contains("dns")
        || msg.contains("refused")
    {
        return ("unreachable", None, MSG_UNREACHABLE.to_string());
    }
    ("bad_response", None, MSG_BAD_RESPONSE.to_string())
}

/// Strip a chat/models suffix the user may have pasted, so the test posts to
/// the same endpoint the runtime will dial.
fn openai_chat_base(base: &str) -> String {
    let mut b = base.trim().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/completions", "/models"] {
        if let Some(rest) = b.strip_suffix(suffix) {
            b = rest.trim_end_matches('/').to_string();
            break;
        }
    }
    b
}

fn test_openai_chat(
    started: Instant,
    wire: ApiWire,
    base_url: &str,
    base: &str,
    key: &str,
    model: &str,
) -> ConnectionVerdict {
    let url = format!("{}/chat/completions", openai_chat_base(base));
    let client = match crate::net::blocking_builder_for("provider:test", base)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return verdict(
                started,
                wire,
                base_url,
                false,
                "unreachable",
                None,
                format!("{MSG_UNREACHABLE} ({e})"),
                Vec::new(),
            )
        }
    };
    let body = serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": "ping" }],
        "max_tokens": 1,
        "stream": false,
    });
    let mut rb = client.post(&url).json(&body);
    if !key.is_empty() {
        rb = rb.header("Authorization", format!("Bearer {key}"));
    }
    match rb.send() {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().unwrap_or_default();
            if (200..300).contains(&status) {
                verdict(
                    started,
                    wire,
                    base_url,
                    true,
                    "ok",
                    Some(status),
                    "Connected. The endpoint accepted the model.",
                    Vec::new(),
                )
            } else {
                let (code, message) = classify_status(status, &text);
                verdict(started, wire, base_url, false, code, Some(status), message, Vec::new())
            }
        }
        Err(e) => {
            let (code, message) = if e.is_timeout() {
                ("timeout", "The endpoint did not answer in time. Check the address and retry.".to_string())
            } else {
                ("unreachable", MSG_UNREACHABLE.to_string())
            };
            verdict(started, wire, base_url, false, code, None, message, Vec::new())
        }
    }
}

fn test_model_list(
    started: Instant,
    wire: ApiWire,
    base_url: &str,
    key: &str,
    model: &str,
    path_prefix: &str,
) -> ConnectionVerdict {
    match crate::providers::discovery::discover_live_with_prefix(
        wire,
        base_url,
        key,
        path_prefix,
    ) {
        Ok(entries) => {
            let ids: Vec<String> = entries.into_iter().map(|m| m.id).collect();
            if !model.is_empty()
                && !ids.is_empty()
                && !ids.iter().any(|id| id.eq_ignore_ascii_case(model))
            {
                return verdict(
                    started,
                    wire,
                    base_url,
                    false,
                    "model_not_found",
                    None,
                    format!("The model '{model}' was not found on this endpoint."),
                    ids,
                );
            }
            let n = ids.len();
            verdict(
                started,
                wire,
                base_url,
                true,
                "ok",
                Some(200),
                format!("Connected. Found {n} models on this endpoint."),
                ids,
            )
        }
        Err(e) => {
            let (code, status, message) = classify_discovery_error(&e.to_string());
            verdict(started, wire, base_url, false, code, status, message, Vec::new())
        }
    }
}

/// Test one endpoint + key (+ model). Never mutates configuration and never
/// includes the key in the URL or in a message.
pub fn test_connection(
    wire: ApiWire,
    base_url: &str,
    api_key: &str,
    model: &str,
    path_prefix: &str,
) -> ConnectionVerdict {
    let started = Instant::now();
    let raw = base_url.trim();
    let model = model.trim();
    let key = api_key.trim();
    let base = crate::providers::discovery::join_prefix(raw, path_prefix)
        .trim_end_matches('/')
        .to_string();
    let lower = base.to_ascii_lowercase();
    if raw.is_empty() || !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return verdict(
            started,
            wire,
            raw,
            false,
            "invalid_base_url",
            None,
            "The base URL must start with http:// or https://.",
            Vec::new(),
        );
    }
    match wire {
        ApiWire::OpenAi if !model.is_empty() => {
            test_openai_chat(started, wire, raw, &base, key, model)
        }
        _ => test_model_list(started, wire, raw, key, model, path_prefix),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// A one-shot HTTP server that answers the next N requests with the given
    /// (status, body) pairs and reports each raw request.
    fn spawn_mock(responses: Vec<(u16, &'static str)>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let addr = listener.local_addr().expect("local addr");
        let (tx, rx) = mpsc::channel();
        let n = responses.len();
        std::thread::spawn(move || {
            let mut idx = 0usize;
            for stream in listener.incoming().take(n) {
                let Ok(mut stream) = stream else { break };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(k) => buf.extend_from_slice(&tmp[..k]),
                        Err(_) => break,
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(pos) = text.find("\r\n\r\n") {
                        let content_len = text[..pos]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if text.len() >= pos + 4 + content_len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                let _ = tx.send(req);
                let (status, body) = responses.get(idx).copied().unwrap_or((500, "{}"));
                idx += 1;
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let reply = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}/v1"), rx)
    }

    #[test]
    fn a_ping_chat_succeeds_and_keeps_the_key_out_of_the_url() {
        let (base, rx) = spawn_mock(vec![(200, r#"{"choices":[{"message":{"content":"pong"}}]}"#)]);
        let v = test_connection(ApiWire::OpenAi, &base, "good-key", "mock-model", "");
        assert!(v.success, "{v:?}");
        assert_eq!(v.code, "ok");
        assert_eq!(v.status, Some(200));
        let req = rx.recv().expect("server saw a request");
        assert!(req.starts_with("POST /v1/chat/completions "), "{req}");
        assert!(req.contains("Bearer good-key"), "{req}");
        let first_line = req.lines().next().unwrap_or("");
        assert!(!first_line.contains("good-key"), "key must never ride the URL: {first_line}");
    }

    #[test]
    fn a_rejected_key_is_auth_failed_not_a_green_check() {
        let (base, _rx) = spawn_mock(vec![(401, r#"{"error":"unauthorized"}"#)]);
        let v = test_connection(ApiWire::OpenAi, &base, "bad-key", "mock-model", "");
        assert!(!v.success, "{v:?}");
        assert_eq!(v.code, "auth_failed");
        assert_eq!(v.status, Some(401));
        assert!(v.message.contains("401"), "{}", v.message);
    }

    #[test]
    fn a_missing_model_or_path_is_classified() {
        let (base, _rx) = spawn_mock(vec![(404, r#"{"error":"no such model"}"#)]);
        let v = test_connection(ApiWire::OpenAi, &base, "k", "missing-model", "");
        assert!(!v.success);
        assert_eq!(v.code, "not_found");
        assert_eq!(v.status, Some(404));

        let (base, _rx) = spawn_mock(vec![(400, r#"{"error":"bad parameter"}"#)]);
        let v = test_connection(ApiWire::OpenAi, &base, "k", "m", "");
        assert!(!v.success);
        assert_eq!(v.code, "bad_request");
        assert!(v.message.contains("bad parameter"), "{}", v.message);
    }

    #[test]
    fn leaving_the_model_empty_checks_the_live_model_list() {
        let (base, rx) = spawn_mock(vec![(200, r#"{"data":[{"id":"m1"},{"id":"m2"}]}"#)]);
        let v = test_connection(ApiWire::OpenAi, &base, "", "", "");
        assert!(v.success, "{v:?}");
        assert_eq!(v.code, "ok");
        assert_eq!(v.models, vec!["m1".to_string(), "m2".to_string()]);
        let req = rx.recv().expect("server saw a request");
        assert!(req.starts_with("GET /v1/models "), "{req}");
    }

    #[test]
    fn an_empty_model_list_is_not_a_success() {
        let (base, _rx) = spawn_mock(vec![(200, r#"{"data":[]}"#)]);
        let v = test_connection(ApiWire::OpenAi, &base, "", "", "");
        assert!(!v.success, "{v:?}");
        assert_eq!(v.code, "no_models");
    }

    #[test]
    fn a_closed_port_is_unreachable_and_bad_url_is_invalid() {
        let v = test_connection(ApiWire::OpenAi, "http://127.0.0.1:1/v1", "", "m", "");
        assert!(!v.success, "{v:?}");
        assert!(
            matches!(v.code.as_str(), "unreachable" | "timeout"),
            "expected unreachable/timeout, got {v:?}"
        );
        let v = test_connection(ApiWire::OpenAi, "api.deepseek.com/v1", "k", "m", "");
        assert!(!v.success);
        assert_eq!(v.code, "invalid_base_url");
    }
}
