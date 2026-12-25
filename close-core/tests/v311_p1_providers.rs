//! v3.0.11 P1-20 / P1-21: a degraded stream open (retryable HTTP status) falls
//! back to the non-streaming call, and that answer's stop_reason must reach the
//! caller as a finish chunk (max_tokens -> "length" / MAX_TOKENS -> "length").

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use close_core::provider::{ChatMessage, ChatRequest, ModelProvider, StreamChunk};
use close_core::providers::anthropic::AnthropicProvider;
use close_core::providers::gemini::GeminiProvider;
use serde_json::{json, Value};

fn spawn_mock(reply: impl Fn(&str, &Value) -> (u16, Value) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().unwrap();
    let reply = Arc::new(reply);
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { break };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&raw[..pos]).to_lowercase();
                            let clen: usize = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse().ok())
                                .unwrap_or(0);
                            if raw.len() >= pos + 4 + clen {
                                break;
                            }
                        }
                    }
                }
            }
            let text = String::from_utf8_lossy(&raw).to_string();
            let (req_line, rest) = text.split_once("\r\n").unwrap_or((text.as_str(), ""));
            let request_line = req_line.to_string();
            let body: Value = rest
                .split_once("\r\n\r\n")
                .and_then(|(_, b)| serde_json::from_str(b).ok())
                .unwrap_or(Value::Null);
            let (status, payload) = reply(&request_line, &body);
            let body_str = payload.to_string();
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_str.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body_str.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{}", addr)
}

fn req() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: vec![ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: Some(16),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: vec![],
    }
}

fn drive(p: &dyn ModelProvider) -> Vec<StreamChunk> {
    let seen: Arc<Mutex<Vec<StreamChunk>>> = Arc::new(Mutex::new(Vec::new()));
    let seen2 = Arc::clone(&seen);
    p.chat_stream_live(req(), &mut move |c| seen2.lock().unwrap().push(c.clone()))
        .expect("chat_stream_live succeeds via degraded fallback");
    let out = seen.lock().unwrap().clone();
    out
}

#[test]
fn p1_20_anthropic_stream_fallback_replays_max_tokens_finish() {
    let base = spawn_mock(|_line, body| {
        if body.get("stream").and_then(|v| v.as_bool()) == Some(true) {
            (503, json!({"error": {"message": "overloaded"}}))
        } else {
            (
                200,
                json!({
                    "content": [{"type": "text", "text": "half"}],
                    "stop_reason": "max_tokens",
                    "usage": {"input_tokens": 3, "output_tokens": 2}
                }),
            )
        }
    });
    let p = AnthropicProvider::new(
        "anthropic-test".into(),
        base,
        Some("k".into()),
        "claude".into(),
        20,
        0,
    )
    .unwrap();
    let chunks = drive(&p);
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "half");
    assert!(
        chunks.iter().any(|c| c.finish_reason.as_deref() == Some("length")),
        "the degraded Anthropic answer must emit finish_reason=length: {chunks:?}"
    );
}

#[test]
fn p1_21_gemini_stream_fallback_replays_max_tokens_finish() {
    let base = spawn_mock(|line, _body| {
        if line.contains("streamGenerateContent") {
            (503, json!({"error": {"message": "overloaded"}}))
        } else {
            (
                200,
                json!({
                    "candidates": [{
                        "content": {"parts": [{"text": "half"}]},
                        "finishReason": "MAX_TOKENS"
                    }]
                }),
            )
        }
    });
    let p = GeminiProvider::new(
        "gemini-test".into(),
        base,
        Some("k".into()),
        "gemini-2.5-pro".into(),
        20,
        0,
    )
    .unwrap();
    let chunks = drive(&p);
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "half");
    assert!(
        chunks.iter().any(|c| c.finish_reason.as_deref() == Some("length")),
        "the degraded Gemini answer must emit finish_reason=length: {chunks:?}"
    );
}
