//! v3.0 R8-H5: retries must be boring. Two failures decide the contract:
//! an authentication refusal is NEVER retried, and a server error is retried a
//! bounded number of times with a growing wait.
//!
//! Both are measured against a real socket: the test server counts the
//! connections it accepts and stamps when each arrived.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::{ChatMessage, ChatRequest, ModelProvider};

/// A one-shot HTTP server: answers `status` to `expect` connections, recording
/// the arrival time of each.
fn fake_endpoint(status: u16, body: &str, expect: usize) -> (String, Arc<Mutex<Vec<Instant>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stamps = seen.clone();
    let body = body.to_string();
    std::thread::spawn(move || {
        for _ in 0..expect {
            let Ok((mut sock, _)) = listener.accept() else { break };
            stamps.lock().unwrap().push(Instant::now());
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let response = format!(
                "HTTP/1.1 {status} Nope\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), seen)
}

fn provider(base_url: &str, max_retries: u32) -> OpenAIProvider {
    OpenAIProvider::new(OpenAIConfig {
        id: "fake".to_string(),
        base_url: base_url.to_string(),
        api_key: Some("sk-fake-r8".to_string()),
        model: "m".to_string(),
        timeout_secs: 10,
        max_retries, extra_headers: Vec::new() })
    .expect("provider")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "m".to_string(),
        messages: vec![ChatMessage::user("hello")],
        tools: Vec::new(),
        max_tokens: Some(32),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

#[test]
fn an_auth_refusal_is_sent_exactly_once() {
    let (base, seen) = fake_endpoint(401, r#"{"error":{"message":"bad key"}}"#, 4);
    let p = provider(&base, 3);
    let _ = p.chat(request());
    // The server thread keeps listening for stragglers; give it a moment to
    // record anything a retry would have sent.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a 401 is an authentication refusal: retrying it only burns time"
    );
}

#[test]
fn a_server_error_is_retried_max_retries_plus_one_with_growing_waits() {
    let (base, seen) = fake_endpoint(500, r#"{"error":{"message":"boom"}}"#, 4);
    let p = provider(&base, 2);
    let _ = p.chat(request());
    std::thread::sleep(Duration::from_millis(200));
    let stamps = seen.lock().unwrap().clone();
    assert_eq!(
        stamps.len(),
        3,
        "max_retries = 2 means one attempt plus two retries"
    );
    let first_gap = stamps[1].duration_since(stamps[0]);
    let second_gap = stamps[2].duration_since(stamps[1]);
    assert!(first_gap >= Duration::from_millis(550), "the first backoff has a floor: {first_gap:?}");
    assert!(
        second_gap >= Duration::from_millis(1150),
        "the backoff grows (600ms then 1200ms plus jitter): {second_gap:?}"
    );
    assert!(
        second_gap < Duration::from_millis(4000),
        "and it is capped, so a storm cannot run forever: {second_gap:?}"
    );
}
