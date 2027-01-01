//! v1.1.10 — a tool pair that was cut in half must never reach the wire.
//!
//! The reported symptom is a request that dies before the model ever answers:
//!
//! ```text
//! ✗ Request rejected (400). An assistant message with 'tool_calls' must be
//!   followed by tool messages responding to each 'tool_call_id'.
//!   (insufficient tool messages following tool_calls message)
//! ```
//!
//! The cause is a turn stopped while its tool loop is running: the assistant
//! message keeps `tool_calls` it declared but never answered, and the user's
//! next message re-sends that history. It is sticky — nothing else removes the
//! broken pair — so one Stop can poison the rest of the session.
//!
//! `close-core/src/agent.rs::wire_messages` is where the repair runs.
//!
//! The server below is not a canned reply: it PARSES the request body and
//! answers with DeepSeek's exact error when a call is unanswered. That makes the
//! negative case real — if the repair ever stops running, this file fails with
//! the provider's own words instead of an assertion of ours.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use close_core::agent::{sanitize_tool_pairing, wire_messages};
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::{ChatMessage, ChatRequest, ModelProvider, ModelToolCall};
use serde_json::{json, Value};

const DEEPSEEK_400: &str = "An assistant message with 'tool_calls' must be followed by tool \
messages responding to each 'tool_call_id'. (insufficient tool messages following tool_calls \
message)";

/// True when every declared `tool_call_id` is answered, and every `role=tool`
/// message answers something that was declared.
fn pairs_are_whole(body: &Value) -> bool {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let declared: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| m["tool_calls"].as_array().cloned().unwrap_or_default())
        .map(|c| c["id"].as_str().unwrap_or_default().to_string())
        .collect();
    let answered: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["tool_call_id"].as_str().unwrap_or_default().to_string())
        .collect();
    let every_call_answered = declared.iter().all(|id| answered.iter().any(|a| a == id));
    let every_reply_declared = answered.iter().all(|id| declared.iter().any(|d| d == id));
    every_call_answered && every_reply_declared
}

/// Loopback OpenAI-compatible server that enforces the pairing rule.
struct Strict {
    base: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Strict {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else { break };
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                // Read headers, then exactly Content-Length bytes.
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..pos]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if raw.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let body: Value = serde_json::from_slice(
                    &raw[raw
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4)
                        .unwrap_or(0)..],
                )
                .unwrap_or(Value::Null);
                seen.lock().unwrap().push(body.clone());

                let (status, payload) = if pairs_are_whole(&body) {
                    (
                        200u16,
                        json!({
                            "id": "chatcmpl-test",
                            "object": "chat.completion",
                            "created": 0,
                            "model": "deepseek-chat",
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "ok"},
                                "finish_reason": "stop"
                            }],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                        })
                        .to_string(),
                    )
                } else {
                    (
                        400u16,
                        json!({"error": {"message": DEEPSEEK_400, "type": "invalid_request_error"}})
                            .to_string(),
                    )
                };
                let head = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.flush();
            }
        });
        Strict { base: format!("http://127.0.0.1:{port}"), bodies }
    }

    fn provider(&self) -> OpenAIProvider {
        OpenAIProvider::new(OpenAIConfig {
            id: "deepseek".into(),
            base_url: self.base.clone(),
            api_key: Some("test-key".to_string()),
            model: "deepseek-chat".into(),
            timeout_secs: 20,
            max_retries: 0, extra_headers: Vec::new() })
        .expect("provider")
    }

    fn last_body(&self) -> Value {
        self.bodies.lock().unwrap().last().cloned().unwrap_or(Value::Null)
    }

    fn count(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }
}

fn call(id: &str, name: &str) -> ModelToolCall {
    ModelToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: json!({"path": "notes.txt"}),
        signature: None,
    }
}

/// The history a stopped turn leaves behind: two calls declared, one answered.
fn stopped_mid_loop() -> Vec<ChatMessage> {
    vec![
        ChatMessage::system("you are close"),
        ChatMessage::user("\u{8bfb}\u{4e00}\u{4e0b} notes.txt \u{5e76}\u{628a}\u{4e24}\u{6761}\u{547d}\u{4ee4}\u{90fd}\u{8dd1}\u{4e00}\u{904d}"),
        ChatMessage::assistant_with_tools(
            "\u{5148}\u{8bfb}\u{6587}\u{4ef6}\u{ff0c}\u{518d}\u{8dd1}\u{4e24}\u{6761}\u{547d}\u{4ee4}\u{3002}",
            vec![call("call_read", "read_file"), call("call_shell", "run_shell")],
        ),
        ChatMessage::tool("call_read", "read_file", "1. \u{7b2c}\u{4e00}\u{6761}\n2. \u{7b2c}\u{4e8c}\u{6761}"),
    ]
}

fn request(messages: Vec<ChatMessage>) -> ChatRequest {
    ChatRequest {
        model: "deepseek-chat".into(),
        messages,
        tools: Vec::new(),
        max_tokens: Some(16),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

#[test]
fn the_strict_server_really_rejects_a_half_written_pair() {
    // Negative control: if this ever passes silently, the other tests in this
    // file prove nothing. The body is exactly what a stopped turn would send.
    let server = Strict::start();
    let err = server
        .provider()
        .chat(request(stopped_mid_loop()))
        .expect_err("the strict server must reject an unanswered tool_call");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("tool_calls") || msg.contains("400"),
        "expected the provider's 400 to surface, got: {msg}"
    );
    assert_eq!(server.count(), 1);
}

#[test]
fn a_stopped_turn_still_sends_a_whole_pair() {
    let server = Strict::start();
    let sent = wire_messages(stopped_mid_loop(), 0);
    let resp = server
        .provider()
        .chat(request(sent))
        .expect("the repaired history must be accepted");
    assert_eq!(resp.content, "ok");

    let body = server.last_body();
    assert!(
        pairs_are_whole(&body),
        "the wire body must be balanced, got: {body}"
    );
    // The answered call survives; only the unanswered one is dropped.
    let assistant = &body["messages"][2];
    let ids: Vec<&str> = assistant["tool_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["call_read"], "the executed call must be kept");
}

#[test]
fn a_whole_history_is_left_alone() {
    // The repair must be a no-op on a healthy transcript: dropping pairs that
    // are fine would silently delete executed work from the model's view.
    let mut history: Vec<ChatMessage> = vec![ChatMessage::system("you are close")];
    for i in 0..40 {
        history.push(ChatMessage::user(format!("question {i}")));
        history.push(ChatMessage::assistant_with_tools(
            "",
            vec![call(&format!("c{i}"), "read_file")],
        ));
        history.push(ChatMessage::tool(&format!("c{i}"), "read_file", "body"));
    }
    let before = history.clone();
    let sent = wire_messages(history, 0);

    assert_eq!(sent.len(), before.len(), "nothing may be dropped");
    let declared: usize = sent
        .iter()
        .filter(|m| !m.tool_calls.is_empty())
        .map(|m| m.tool_calls.len())
        .sum();
    assert_eq!(declared, 40, "every declared call must survive");

    // Idempotent: running the repair twice is the same as once.
    let again = wire_messages(sent.clone(), 0);
    assert_eq!(sent.len(), again.len());
}

#[test]
fn an_orphan_tool_message_is_dropped() {
    // The opposite cut: the declaration went away, the reply stayed.
    let messages = vec![
        ChatMessage::user("hi"),
        ChatMessage::tool("gone", "read_file", "stale result"),
        ChatMessage::assistant("done"),
    ];
    let out = sanitize_tool_pairing(messages);
    assert_eq!(out.len(), 2, "the orphan tool message must be dropped");
    assert!(out.iter().all(|m| m.tool_call_id.is_none()));
}
