//! Endpoint probing — "what models does this base URL serve?"
//!
//! v1.0.122: this replaces the old `local` module. Close no longer has any
//! notion of a "local" provider: an endpoint is just an endpoint. Whether it
//! runs on 127.0.0.1 or in a datacentre, the only thing that matters is the wire
//! it speaks (OpenAI / Anthropic / Gemini) and the model ids it lists.
//!
//! The probe is deliberately shape-agnostic: it tries the two URL forms people
//! actually paste (`…/v1` and a bare root) and accepts the three response
//! envelopes that exist in the wild (`data[].id`, `models[].name`,
//! `models[].id`). No provider-specific branch, no port guesswork.

use std::time::Duration;

use serde::Serialize;

/// One endpoint's advertised model ids, plus whether it answered at all.
///
/// `online == false` is normal (a cloud endpoint needs a key we do not send
/// here), so callers treat it as "unknown", never as an error.
pub fn probe_models(base_url: &str) -> (bool, Vec<String>) {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return (false, Vec::new());
    }
    let client = match crate::net::blocking_builder_for("provider:probe", &base)
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (false, Vec::new()),
    };
    // `…/v1/models` and `…/models` are the two spellings in use. The first is
    // tried as-is when the user already included `/v1`.
    let mut urls: Vec<String> = Vec::new();
    if base.ends_with("/v1") {
        urls.push(format!("{base}/models"));
    } else {
        urls.push(format!("{base}/v1/models"));
        urls.push(format!("{base}/models"));
    }
    // v3.1.1 (G04): Ollama's native tag list answers even on versions whose
    // OpenAI-compatible /v1/models is absent or empty. `model_ids` already
    // reads `models[].name`, so the same parser covers both shapes.
    let origin = base.strip_suffix("/v1").unwrap_or(&base);
    urls.push(format!("{origin}/api/tags"));
    for url in urls {
        let Ok(resp) = client.get(&url).send() else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<serde_json::Value>() else { continue };
        let ids = model_ids(&json);
        // An empty list still proves the endpoint answered; report it as online
        // so the UI can say "reachable, no models" instead of "offline".
        return (true, ids);
    }
    (false, Vec::new())
}

/// One local runtime's probe result, as the first-run wizard consumes it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LocalProbe {
    /// Vendor id (`ollama`, `lmstudio`, ...).
    pub vendor: String,
    pub label: String,
    pub base_url: String,
    /// True when the server answered its model list at all.
    pub online: bool,
    /// Model ids the server advertised (empty when offline or none loaded).
    pub models: Vec<String>,
}

/// Probe every known local runtime in parallel.
///
/// v3.1.1 (G04): one thread per runtime, each with its own 3 s request
/// budget, so a machine with no local server answers in well under a second
/// (closed loopback ports refuse immediately) instead of waiting 8 × 3 s in
/// sequence. Order is the registry's display order. Never fails: an offline
/// runtime is reported with `online: false`.
pub fn probe_local_runtimes() -> Vec<LocalProbe> {
    let runtimes = crate::vendors::local_runtimes();
    std::thread::scope(|scope| {
        let handles: Vec<_> = runtimes
            .iter()
            .map(|rt| {
                scope.spawn(move || {
                    let (online, models) = probe_models(rt.base_url);
                    LocalProbe {
                        vendor: rt.vendor.to_string(),
                        label: rt.label.to_string(),
                        base_url: rt.base_url.to_string(),
                        online,
                        models,
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    })
}

/// Does the USER operate the server behind `base_url`?
///
/// Loopback, RFC1918, link-local, `*.local` and `host.docker.internal` all mean
/// "this is somebody's own inference server". We talk to it, but we do not set
/// its context size, its thinking budget or its effort tier — those are launch
/// flags of the process the user started (`ollama serve --ctx`,
/// `vllm --max-model-len`, `mlx_lm.server --max-tokens`, an LM Studio slider).
///
/// Parses the HOST, not the whole URL: a substring test would call a cloud URL
/// with "localhost" in its path local, and would miss a LAN box entirely.
pub fn is_user_operated(base_url: &str) -> bool {
    let raw = base_url.trim().to_lowercase();
    let without_scheme = raw.split("://").nth(1).unwrap_or(&raw);
    let authority = without_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or(host_port).trim_start_matches('[').to_string()
    } else {
        host_port.split(':').next().unwrap_or("").to_string()
    };
    // A trailing dot is a legal FQDN spelling ("localhost." == "localhost").
    let host = host.trim_end_matches('.').to_string();
    if host.is_empty() {
        return false;
    }
    if matches!(
        host.as_str(),
        "localhost" | "::1" | "0.0.0.0" | "host.docker.internal"
    ) || host.ends_with(".local")
    {
        return true;
    }

    // IPv6: parse it properly. `0:0:0:0:0:0:0:1` is loopback even though it is
    // not spelled "::1", and `::ffff:127.0.0.1` is a v4-mapped loopback.
    if host.contains(':') {
        if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
            if v6.is_loopback() {
                return true;
            }
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
        }
        return false;
    }

    // v4 (or a name that merely STARTS with four numbers).
    //
    // v1.0.122 (review P1-3): `filter_map(parse).len() == 4` accepted
    // "127.0.0.1.evil.com" — a hostname, not a loopback — because the parser
    // silently dropped the trailing labels. Require the host to be EXACTLY four
    // numeric segments.
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let mut octets = [0u8; 4];
    for (i, p) in parts.iter().enumerate() {
        match p.parse::<u8>() {
            Ok(v) => octets[i] = v,
            Err(_) => return false,
        }
    }
    let addr = std::net::Ipv4Addr::from(octets);
    is_private_v4(addr)
}

/// Loopback / RFC1918 / link-local IPv4.
fn is_private_v4(v4: std::net::Ipv4Addr) -> bool {
    v4.is_loopback() || v4.is_private() || v4.is_link_local()
}

/// Pull model ids out of any of the three envelopes we accept.
pub fn model_ids(json: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |v: Option<&serde_json::Value>| {
        if let Some(s) = v.and_then(|s| s.as_str()) {
            if !s.trim().is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        }
    };
    // OpenAI / LM Studio / vLLM / mlx_lm.server: {"data":[{"id":…}]}
    if let Some(items) = json.get("data").and_then(|v| v.as_array()) {
        for item in items {
            push(item.get("id"));
        }
    }
    // Gemini: {"models":[{"name":"models/gemini-…"}]}
    if let Some(items) = json.get("models").and_then(|v| v.as_array()) {
        for item in items {
            // `name` carries a "models/" prefix in Gemini; strip it so the id is
            // directly usable in a chat request.
            if let Some(s) = item.get("name").and_then(|v| v.as_str()) {
                let clean = s.trim_start_matches("models/");
                push(Some(&serde_json::Value::String(clean.to_string())));
            }
            push(item.get("id"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_openai_shape() {
        let j = serde_json::json!({ "data": [ {"id": "a"}, {"id": "b"}, {"id": "a"} ] });
        assert_eq!(model_ids(&j), vec!["a", "b"]);
    }

    #[test]
    fn reads_gemini_shape_and_strips_prefix() {
        let j = serde_json::json!({ "models": [ {"name": "models/gemini-2.0-flash"} ] });
        assert_eq!(model_ids(&j), vec!["gemini-2.0-flash"]);
    }

    #[test]
    fn empty_or_unknown_shape_yields_nothing() {
        assert!(model_ids(&serde_json::json!({})).is_empty());
        assert!(model_ids(&serde_json::json!({ "error": { "message": "no key" } })).is_empty());
    }

    #[test]
    fn user_operated_detection_covers_loopback_and_lans() {
        for local in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:1234/v1",
            "http://192.168.1.20:8080/v1",
            "http://10.0.0.5/v1",
            "http://172.16.4.9:8000/v1",
            "http://mac-mini.local:11434/v1",
            "http://host.docker.internal:11434/v1",
            "http://[::1]:11434/v1",
        ] {
            assert!(is_user_operated(local), "{local} must count as user-operated");
        }
        for cloud in [
            "https://api.deepseek.com/v1",
            "https://api.openai.com/v1",
            "https://generativelanguage.googleapis.com/v1beta",
            // "localhost" in a PATH must not make a cloud endpoint local.
            "https://relay.example.com/localhost/v1",
        ] {
            assert!(!is_user_operated(cloud), "{cloud} must stay cloud");
        }
    }

    #[test]
    fn hostname_that_merely_starts_with_an_ip_is_not_local() {
        // Review round 2, P1-3: these are DNS names, not loopback.
        for cloud in [
            "http://127.0.0.1.evil.com/v1",
            "http://192.168.1.1.example.com/v1",
            "http://foo.127.0.0.1/v1",
        ] {
            assert!(!is_user_operated(cloud), "{cloud} must stay remote");
        }
    }

    #[test]
    fn trailing_dot_and_ipv6_spellings_are_recognised() {
        for local in [
            "http://localhost./v1",
            "http://mac-mini.local.:11434/v1",
            "http://[0:0:0:0:0:0:0:1]:11434/v1",
            "http://[::ffff:127.0.0.1]:11434/v1",
        ] {
            assert!(is_user_operated(local), "{local} must count as user-operated");
        }
    }

    #[test]
    fn probe_reads_ollama_native_tags_when_openai_models_are_missing() {
        // v3.1.1 (G04): an Ollama whose /v1/models 404s must still be found
        // through its native /api/tags list. Answer 404 for the two OpenAI
        // spellings and 200 for /api/tags, then assert the probe falls back.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = req.lines().next().unwrap_or("");
                let (status, body) = if line.contains("/api/tags ") {
                    ("200 OK", r#"{"models":[{"name":"llama3:8b"},{"name":"qwen2.5:7b"}]}"#)
                } else {
                    ("404 Not Found", r#"{"error":"not found"}"#)
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let (online, ids) = probe_models(&format!("http://{addr}"));
        assert!(online, "the native tag list must count as online");
        assert_eq!(ids, vec!["llama3:8b", "qwen2.5:7b"]);
    }

    #[test]
    fn probe_of_an_unreachable_port_is_offline_not_panic() {
        let (online, ids) = probe_models("http://127.0.0.1:1/v1");
        assert!(!online);
        assert!(ids.is_empty());
    }
}
