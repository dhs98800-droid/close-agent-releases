//! v1.0.117 (M1) — protocol-level tests for the native Anthropic wire.
//!
//! Why a real HTTP server instead of a mocked transport: the M1 acceptance is
//! about the JSON that actually crosses the socket (`cache_control` markers,
//! cached usage counters). Asserting on `build_body` alone would let a
//! serialization regression pass while every real request stays uncached.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use close_core::provider::{ChatMessage, ChatRequest, ModelProvider};
use close_core::providers::anthropic::AnthropicProvider;
use close_core::tool::ToolSpec;
use serde_json::{json, Value};

/// A one-shot-per-connection Anthropic stub that records every request body.
struct FakeAnthropic {
    base: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

type Responder = dyn Fn(&Value) -> (u16, String) + Send + 'static;

impl FakeAnthropic {
    fn start(responder: Box<Responder>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake anthropic");
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let sink = bodies.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let (head, body) = read_http(&mut s);
                if head.is_empty() {
                    continue;
                }
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                sink.lock().unwrap().push(v.clone());
                let (status, payload) = responder(&v);
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        Self { base: format!("http://127.0.0.1:{port}"), bodies }
    }

    fn provider(&self) -> AnthropicProvider {
        AnthropicProvider::new(
            "fake".into(),
            self.base.clone(),
            Some("sk-test".into()),
            "claude-sonnet-5".into(),
            30,
            0,
        )
        .unwrap()
    }

    fn bodies(&self) -> Vec<Value> {
        self.bodies.lock().unwrap().clone()
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_http(s: &mut impl Read) -> (String, String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = s.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            let start = pos + 4;
            while buf.len() < start + len {
                let n = s.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let end = (start + len).min(buf.len());
            return (head, String::from_utf8_lossy(&buf[start..end]).to_string());
        }
    }
    (String::new(), String::new())
}

fn count_markers(v: &Value) -> usize {
    match v {
        Value::Object(o) => {
            usize::from(o.contains_key("cache_control"))
                + o.values().map(count_markers).sum::<usize>()
        }
        Value::Array(a) => a.iter().map(count_markers).sum(),
        _ => 0,
    }
}

fn request(messages: Vec<ChatMessage>, tools: Vec<ToolSpec>) -> ChatRequest {
    ChatRequest {
        model: "claude-sonnet-5".into(),
        messages,
        tools,
        max_tokens: Some(2048),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: "test tool".into(),
        parameters: json!({"type":"object","properties":{"x":{"type":"string"}}}),
    }
}

/// M1 acceptance #1: the markers must exist ON THE WIRE, on exactly the four
/// legal positions (tools + system + two tail messages).
#[test]
fn wire_request_carries_four_cache_breakpoints() {
    let fake = FakeAnthropic::start(Box::new(|_| {
        (
            200,
            json!({
                "content": [{"type": "text", "text": "ok"}],
                "usage": {"input_tokens": 10, "output_tokens": 1}
            })
            .to_string(),
        )
    }));
    let p = fake.provider();
    let resp = p
        .chat(request(
            vec![
                ChatMessage::system("long system rules"),
                ChatMessage::user("one"),
                ChatMessage::assistant("two"),
                ChatMessage::user("three"),
            ],
            vec![tool("read_file"), tool("write_file")],
        ))
        .expect("response");
    assert_eq!(resp.content, "ok");

    let bodies = fake.bodies();
    assert_eq!(bodies.len(), 1, "one request expected");
    let body = &bodies[0];
    assert_eq!(count_markers(body), 4, "four breakpoints: {body}");
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(
        body["tools"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
        "ephemeral",
        "the LAST tool carries the block breakpoint"
    );
    let msgs = body["messages"].as_array().unwrap();
    assert!(msgs[msgs.len() - 1]["content"][0]["cache_control"].is_object());
    assert!(msgs[msgs.len() - 2]["content"][0]["cache_control"].is_object());
}

/// M1 acceptance #1 (second half): cache counters reported by the endpoint must
/// reach `TokenUsage` unchanged — this is the number the acceptance reads.
#[test]
fn wire_usage_carries_cache_counters() {
    let fake = FakeAnthropic::start(Box::new(|_| {
        (
            200,
            json!({
                "content": [{"type": "text", "text": "ok"}],
                "usage": {
                    "input_tokens": 2407,
                    "output_tokens": 38,
                    "cache_read_input_tokens": 17559,
                    "cache_creation_input_tokens": 0
                }
            })
            .to_string(),
        )
    }));
    let p = fake.provider();
    let resp = p
        .chat(request(vec![ChatMessage::system("s"), ChatMessage::user("u")], Vec::new()))
        .expect("response");
    let u = resp.usage.expect("usage");
    assert_eq!(u.cache_read_tokens, 17_559);
    assert_eq!(u.cache_creation_tokens, 0);
    assert!(u.cache_hit(), "cache_hit must be true when the endpoint reports a read");
}

/// A gateway that does not implement caching reports no cache fields at all.
/// That must degrade to zero, never to an error or a bogus hit.
#[test]
fn wire_without_cache_fields_degrades_to_zero() {
    let fake = FakeAnthropic::start(Box::new(|_| {
        (
            200,
            json!({
                "content": [{"type": "text", "text": "ok"}],
                "usage": {"input_tokens": 5, "output_tokens": 1}
            })
            .to_string(),
        )
    }));
    let p = fake.provider();
    let u = p
        .chat(request(vec![ChatMessage::user("u")], Vec::new()))
        .expect("response")
        .usage
        .expect("usage");
    assert_eq!(u.cache_read_tokens, 0);
    assert!(!u.cache_hit());
}
