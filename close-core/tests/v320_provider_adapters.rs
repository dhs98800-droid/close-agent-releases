//! v3.2 provider adapter tests: the generic custom gateway and the unified
//! credentials seam. Every provider (OpenAI-compatible, Anthropic, Gemini)
//! and every vendor built on those wires goes through the same generic path;
//! there is no cloud-vendor or provider-exclusive adapter.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use close_core::config::{Config, GatewayConfig, ModelProfile, ReasoningEffort, ReasoningMode};
use close_core::providers::{build_provider, build_provider_with};
use close_core::provider::{ChatMessage, ChatRequest};

fn profile(name: &str, wire: &str, base_url: &str, model: &str) -> ModelProfile {
    ModelProfile {
        name: name.into(),
        vendor: String::new(),
        base_url: base_url.into(),
        api_key: String::new(),
        api_key_ref: None,
        model: model.into(),
        vision: false,
        reasoning: ReasoningMode::Auto,
        effort: ReasoningEffort::High,
        context_window: 0,
        thinking_wire: String::new(),
        wire_api: wire.into(),
        ..Default::default()
    }
}

/// One-shot loopback HTTP server. Returns (base_url, captured request receiver).
fn serve_once(status: u16, body: &'static str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(1) {
            let Ok(mut s) = stream else { continue };
            let req = read_request(&mut s);
            let _ = tx.send(req);
            let resp = format!(
                "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (format!("http://127.0.0.1:{port}"), rx)
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let Ok(n) = stream.read(&mut tmp) else { break };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    let l = l.to_ascii_lowercase();
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let start = pos + 4;
            while buf.len() < start + len {
                let Ok(n) = stream.read(&mut tmp) else { break };
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            return String::from_utf8_lossy(&buf).to_string();
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

fn chat_req(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        messages: vec![ChatMessage::system("sys prompt"), ChatMessage::user("hi")],
        tools: Vec::new(),
        max_tokens: Some(2048),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

fn header_block(req: &str) -> String {
    req.split("\r\n\r\n").next().unwrap_or("").to_string()
}

#[test]
fn custom_gateway_uses_configured_path_headers_and_key_env() {
    let body = r#"{"id":"c","object":"chat.completion","created":1,"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"gw-ok"},"finish_reason":"stop"}]}"#;
    let (base, rx) = serve_once(200, body);
    let key_var = "CLOSE_TEST_GATEWAY_KEY_V320";
    let tenant_var = "CLOSE_TEST_GATEWAY_TENANT_V320";
    std::env::set_var(key_var, "gw-secret");
    std::env::set_var(tenant_var, "acme-co");
    let mut cfg = Config::default();
    cfg.gateways.push(GatewayConfig {
        name: "acme".into(),
        base_url: format!("{base}/gw"),
        path: "/v2/chat/completions".into(),
        auth_header: "X-Api-Key".into(),
        auth_prefix: String::new(),
        api_key_env: key_var.into(),
        headers: BTreeMap::from([("X-Tenant".to_string(), "${CLOSE_TEST_GATEWAY_TENANT_V320}".to_string())]),
        models_path: "/v2/models".into(),
    });
    let mut p = profile("gw", "gateway", "", "gw-model");
    p.vendor = "acme".into();
    let provider = build_provider_with(Some(&cfg), &p, "gw".into(), 30, 0, None, true, "").expect("build gateway");
    let resp = provider.chat(chat_req("gw-model")).expect("chat");
    assert_eq!(resp.content, "gw-ok");
    let raw = rx.recv_timeout(Duration::from_secs(3)).expect("request");
    let head = header_block(&raw);
    assert!(head.starts_with("POST /gw/v2/chat/completions "), "gateway path: {head}");
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("x-api-key: gw-secret"), "{head}");
    assert!(!lower.contains("authorization:"), "{head}");
    assert!(lower.contains("x-tenant: acme-co"), "template must expand: {head}");
    assert!(!head.contains("gw-secret") || lower.contains("x-api-key"), "sanity");
    std::env::remove_var(key_var);
    std::env::remove_var(tenant_var);
}

#[test]
fn config_resolves_env_and_file_references_through_credentials_seam() {
    let dir = std::env::temp_dir().join(format!("close-cfg-cred-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let token_file = dir.join("tok");
    std::fs::write(&token_file, "file-key-777\n").unwrap();
    let var = "CLOSE_TEST_CONFIG_ENV_KEY_V320";
    std::env::set_var(var, "env-key-888");
    let raw = format!(
        r#"providers = []
[model]
provider = "custom"
base_url = "https://example.invalid/v1"
model_name = "generic-model"
api_key_ref = "env:{var}"
[[profiles]]
name = "f"
base_url = "https://example.com/v1"
model = "m"
api_key_ref = "file:{}"
[kernel]
max_tasks = 10
mem_limit_mb = 64
[runtime]
log_level = "info"
cache_dir = "/tmp/close-cache"
workers = 2
[plugins]
builtin_paths = []
user_paths = []
auto_load = false
"#,
        token_file.display().to_string().replace('\\', "\\\\")
    );
    let cfg_path = dir.join("config.toml");
    std::fs::write(&cfg_path, raw).unwrap();
    let mut cfg = Config::load(&cfg_path).expect("load config");
    cfg.resolve_key_refs();
    assert_eq!(cfg.model.as_ref().unwrap().api_key, "env-key-888");
    assert_eq!(cfg.profiles[0].api_key, "file-key-777");
    assert!(cfg.key_errors.is_empty(), "key errors: {:?}", cfg.key_errors);
    std::env::remove_var(var);
    let _ = std::fs::remove_dir_all(&dir);
}
