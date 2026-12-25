//! v3.0 R14-B (D-08) — one auth decision, both request paths.
//!
//! R8 pinned "a 401 is sent exactly once" on the non-streaming path and passed.
//! QA then measured the SAME payload sent twice, 1 ms apart, on the path the
//! product actually uses: the streaming one, where every non-2xx degraded to a
//! fresh non-streaming request. Neither layer was wrong on its own, which is why
//! the decision now lives in one function (`classify_http_status`) that both
//! paths call — and why this file counts real connections on both.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use close_core::openai_provider::{classify_http_status, HttpRetry, OpenAIConfig, OpenAIProvider};
use close_core::provider::{ChatMessage, ChatRequest, ModelProvider};

/// Serves `expect` connections with one status, recording when each arrived.
fn fake_endpoint(status: u16, expect: usize) -> (String, Arc<Mutex<Vec<Instant>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stamps = seen.clone();
    std::thread::spawn(move || {
        for _ in 0..expect {
            let Ok((mut sock, _)) = listener.accept() else { break };
            stamps.lock().unwrap().push(Instant::now());
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let body = r#"{"error":{"message":"nope"}}"#;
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
        api_key: Some("sk-fake-r14b".to_string()),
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

/// THE defect: the streaming path re-sent an auth refusal.
#[test]
fn a_streaming_auth_refusal_is_sent_exactly_once() {
    for status in [401u16, 403] {
        let (base, seen) = fake_endpoint(status, 6);
        let p = provider(&base, 3);
        let err = p.chat_stream(request()).expect_err("an auth refusal is an error");
        std::thread::sleep(Duration::from_millis(300));
        let n = seen.lock().unwrap().len();
        assert_eq!(
            n, 1,
            "{status} must be sent once on the streaming path, sent {n} times"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("401") || msg.contains("403"),
            "the error must name the status, got {msg:?}"
        );
        assert!(
            !msg.to_lowercase().contains("empty chat response"),
            "an auth refusal must not be reported as an empty answer: {msg:?}"
        );
    }
}

/// The R8 rule, on the same classifier: the non-streaming path is unchanged,
/// and it agrees with the streaming one.
#[test]
fn a_non_streaming_auth_refusal_is_sent_exactly_once() {
    for status in [401u16, 403] {
        let (base, seen) = fake_endpoint(status, 6);
        let p = provider(&base, 3);
        let _ = p.chat(request()).expect_err("an auth refusal is an error");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seen.lock().unwrap().len(), 1, "{status} must be sent once");
    }
}

/// A transient status on the streaming path still gets the full budget — the
/// SSE open counts as the first attempt, so the total is max_retries + 1, not
/// one more than that.
#[test]
fn a_streaming_server_error_keeps_max_retries_plus_one_requests() {
    let (base, seen) = fake_endpoint(500, 8);
    let p = provider(&base, 3);
    let _ = p.chat_stream(request());
    std::thread::sleep(Duration::from_millis(200));
    let stamps = seen.lock().unwrap().clone();
    assert_eq!(
        stamps.len(),
        4,
        "max_retries = 3 means the streaming attempt plus three retries, got {}",
        stamps.len()
    );
    let gaps: Vec<Duration> = stamps.windows(2).map(|w| w[1].duration_since(w[0])).collect();
    assert!(
        gaps[0] >= Duration::from_millis(550),
        "the first backoff has a floor: {gaps:?}"
    );
    assert!(
        gaps[1] > gaps[0],
        "the backoff grows: {gaps:?}"
    );
    assert!(
        gaps[2] > gaps[1],
        "and keeps growing: {gaps:?}"
    );
    assert!(
        gaps[2] < Duration::from_millis(6000),
        "and is capped, so a storm cannot run forever: {gaps:?}"
    );
}

/// 429 is the same class as 5xx for this budget.
#[test]
fn a_streaming_rate_limit_keeps_max_retries_plus_one_requests() {
    let (base, seen) = fake_endpoint(429, 8);
    let p = provider(&base, 2);
    let _ = p.chat_stream(request());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        seen.lock().unwrap().len(),
        3,
        "max_retries = 2 means one streaming attempt plus two retries"
    );
}

/// The single decision point itself: this is the thing both paths call.
#[test]
fn the_shared_classifier_says_what_each_status_means() {
    assert_eq!(classify_http_status(200), HttpRetry::Accept);
    assert_eq!(classify_http_status(204), HttpRetry::Accept);
    assert_eq!(classify_http_status(401), HttpRetry::Fatal);
    assert_eq!(classify_http_status(403), HttpRetry::Fatal);
    assert_eq!(classify_http_status(400), HttpRetry::Fatal);
    assert_eq!(classify_http_status(404), HttpRetry::Fatal);
    assert_eq!(classify_http_status(429), HttpRetry::Retry);
    assert_eq!(classify_http_status(500), HttpRetry::Retry);
    assert_eq!(classify_http_status(502), HttpRetry::Retry);
    assert_eq!(classify_http_status(599), HttpRetry::Retry);
    assert_eq!(
        classify_http_status(302),
        HttpRetry::Fatal,
        "an unhandled redirect is not worth re-sending blindly"
    );
}