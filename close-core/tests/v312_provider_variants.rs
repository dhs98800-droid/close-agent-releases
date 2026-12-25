//! v3.1.2 — generic local-first provider configuration: extra gateway
//! headers, the unified credentials seam wired through build_provider, and
//! vendor-neutral wire handling (no cloud-vendor exclusive channels).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{mpsc, Mutex};

use close_core::config::ModelProfile;
use close_core::provider::{ChatMessage, ChatRequest};
use close_core::providers::build_provider;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn spawn_400() -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if header_end.is_none() {
                            header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
                            if let Some(end) = header_end {
                                let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
                                content_len = head
                                    .lines()
                                    .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                    .unwrap_or(0);
                            }
                        }
                        if let Some(end) = header_end {
                            if raw.len() >= end + content_len {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&raw).to_string());
            let body = "{\"error\":{\"message\":\"mock probe\"}}";
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (format!("http://127.0.0.1:{}", addr.port()), rx)
}

fn profile(wire: &str, base: &str, model: &str) -> ModelProfile {
    ModelProfile {
        name: "variant".into(),
        base_url: base.into(),
        model: model.into(),
        wire_api: wire.into(),
        ..Default::default()
    }
}

fn request_for(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        messages: vec![ChatMessage::user("hi")],
        tools: Vec::new(),
        max_tokens: Some(32),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

#[test]
fn gateway_profile_sends_custom_headers_and_uses_stored_credential_ref() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (base, rx) = spawn_400();
    let dir = tempfile::tempdir().unwrap();
    let cred_path = dir.path().join("credentials.json");
    std::env::set_var("CLOSE_CODE_CREDENTIALS_FILE", &cred_path);
    std::env::set_var("CLOSE_TEST_GW_KEY", "env-key-should-lose");
    let store = close_core::credentials::CredentialStore::global();
    store.set_ref("CLOSE_TEST_GW_KEY", "stored-gw-secret").unwrap();

    let mut p = profile("openai", &format!("{base}/gw/v1"), "gw-model");
    p.api_key_env = Some("CLOSE_TEST_GW_KEY".into());
    p.headers.insert("X-Gateway-Tenant".into(), "acme".into());
    p.headers.insert("X-Trace".into(), "trace-1".into());
    let provider = build_provider(&p, "gw".into(), 10, 0, None, true, "").expect("build");
    let _ = provider.chat(request_for("gw-model"));
    let raw = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("request captured");
    let first = raw.lines().next().unwrap_or("");
    assert!(first.starts_with("POST /gw/v1/chat/completions "), "gateway path prefix lost: {first}");
    let lower = raw.to_ascii_lowercase();
    assert!(lower.contains("\r\nx-gateway-tenant: acme\r\n"), "custom header missing: {raw}");
    assert!(lower.contains("\r\nx-trace: trace-1\r\n"), "custom header missing: {raw}");
    assert!(
        lower.contains("\r\nauthorization: bearer stored-gw-secret\r\n"),
        "stored credential must outrank env: {raw}"
    );
    assert!(!lower.contains("env-key-should-lose"));

    // Unsetting the stored key falls back to the environment value.
    store.unset_ref("CLOSE_TEST_GW_KEY").unwrap();
    let (base2, rx2) = spawn_400();
    let mut p2 = p.clone();
    p2.base_url = format!("{base2}/gw/v1");
    let provider2 = build_provider(&p2, "gw".into(), 10, 0, None, true, "").expect("build");
    let _ = provider2.chat(request_for("gw-model"));
    let raw2 = rx2.recv_timeout(std::time::Duration::from_secs(5)).expect("request captured");
    assert!(raw2.to_ascii_lowercase().contains("\r\nauthorization: bearer env-key-should-lose\r\n"), "{raw2}");
    std::env::remove_var("CLOSE_CODE_CREDENTIALS_FILE");
    std::env::remove_var("CLOSE_TEST_GW_KEY");
}

#[test]
fn anthropic_gateway_keeps_extra_headers() {
    let (base, rx) = spawn_400();
    let mut p = profile("anthropic", &base, "claude-test");
    p.api_key = "ak".into();
    p.headers.insert("X-Gateway".into(), "gw-9".into());
    let provider = build_provider(&p, "anth".into(), 10, 0, None, true, "").expect("build");
    let _ = provider.chat(request_for("claude-test"));
    let raw = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("request captured");
    let first = raw.lines().next().unwrap_or("");
    assert!(first.starts_with("POST /v1/messages "), "{first}");
    let lower = raw.to_ascii_lowercase();
    assert!(lower.contains("\r\nx-api-key: ak\r\n"), "{raw}");
    assert!(lower.contains("\r\nx-gateway: gw-9\r\n"), "{raw}");
    assert!(lower.contains("\r\nanthropic-version: 2023-06-01\r\n"), "{raw}");
}

#[test]
fn gemini_gateway_keeps_extra_headers_and_native_path() {
    let (base, rx) = spawn_400();
    let mut p = profile("gemini", &base, "gemini-2.5-pro");
    p.api_key = "gk".into();
    p.headers.insert("X-Gateway".into(), "gw-g".into());
    let provider = build_provider(&p, "gem".into(), 10, 0, None, true, "").expect("build");
    let _ = provider.chat(request_for("gemini-2.5-pro"));
    let raw = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("request captured");
    let first = raw.lines().next().unwrap_or("");
    assert!(first.starts_with("POST /v1beta/models/gemini-2.5-pro:generateContent "), "{first}");
    let lower = raw.to_ascii_lowercase();
    assert!(lower.contains("\r\nx-goog-api-key: gk\r\n"), "{raw}");
    assert!(lower.contains("\r\nx-gateway: gw-g\r\n"), "{raw}");
}

#[test]
fn profile_fields_round_trip_through_config_toml() {
    let mut cfg = close_core::config::Config::default();
    let mut p = profile("openai", "http://127.0.0.1:8080/gw/v1", "local-model");
    p.api_key_env = Some("LOCAL_GATEWAY_KEY".into());
    p.headers.insert("X-Tenant".into(), "t1".into());
    cfg.profiles.push(p);
    let raw = toml::to_string_pretty(&cfg).expect("serialize");
    let back: close_core::config::Config = toml::from_str(&raw).expect("parse");
    let p = &back.profiles[0];
    assert_eq!(p.api_key_env.as_deref(), Some("LOCAL_GATEWAY_KEY"));
    assert_eq!(p.headers.get("X-Tenant").map(String::as_str), Some("t1"));
}

#[test]
fn wire_api_is_vendor_neutral_and_cloud_exclusive_wires_are_absent() {
    use close_core::providers::ApiWire;
    // v4.0.0: the generic custom-gateway wire (reference-entry-protocol) is part of
    // the neutral set; the cloud-exclusive wires below stay absent.
    assert_eq!(
        ApiWire::all(),
        [ApiWire::OpenAi, ApiWire::Anthropic, ApiWire::Gemini, ApiWire::Gateway]
    );
    assert_eq!(ApiWire::parse_strict("azure"), None);
    assert_eq!(ApiWire::parse_strict("azure-openai"), None);
    assert_eq!(ApiWire::parse_strict("azure-openai-responses"), None);
    assert_eq!(ApiWire::parse_strict("vertex"), None);
    assert_eq!(ApiWire::parse_strict("google-vertex"), None);
    assert_eq!(ApiWire::normalize("azure-openai"), "azure-openai");
    assert_eq!(ApiWire::normalize("google-vertex"), "google-vertex");
    assert_eq!(ApiWire::from_parts("", "https://x.openai.azure.com"), ApiWire::OpenAi);
    assert_eq!(
        ApiWire::from_parts("", "https://us-central1-aiplatform.googleapis.com"),
        ApiWire::OpenAi
    );
    assert_eq!(ApiWire::from_parts("", "https://api.deepseek.com/v1"), ApiWire::OpenAi);
    assert_eq!(ApiWire::parse_strict("deepseek"), None);
    assert_eq!(ApiWire::parse_strict("openai"), Some(ApiWire::OpenAi));
    assert_eq!(ApiWire::parse_strict("anthropic"), Some(ApiWire::Anthropic));
    assert_eq!(ApiWire::parse_strict("gemini"), Some(ApiWire::Gemini));
}
