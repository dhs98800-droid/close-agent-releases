//! R24-C: the 400 that killed a turn, reproduced - and the evidence that
//! names it.
//!
//! The reported symptom: a tool call failed, and then the next request came
//! back 400. The app's own log has the server's real words:
//!
//! ```text
//! HTTP 400 An assistant message with 'tool_calls' must be followed by tool
//! messages responding to each 'tool_call_id'. (insufficient tool messages
//! following tool_calls message)
//! ```
//!
//! The cause was the ORDER. When a tool failed three times in a row the loop
//! pushed a "<system-reminder>" USER message between the assistant that
//! declared the call and the tool message that answered it. DeepSeek reads
//! the tool messages that follow an assistant's tool_calls - a user message
//! in between means the answers do not follow, and the whole request is
//! rejected.
//!
//! The server below enforces the rule DeepSeek enforces (the answers must
//! be the NEXT messages, in order, with nothing in between) and answers with
//! DeepSeek's own error, so the negative case is real.
//!
//! Three things are pinned here:
//!   * the broken shape is rejected with the provider's words;
//!   * the shape the loop builds now is accepted;
//!   * the repair in `wire_messages` turns a transcript that is already
//!     broken into an acceptable one instead of a 400.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use close_core::agent::wire_messages;
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::{ChatMessage, ChatRequest, ModelProvider, ModelToolCall};
use serde_json::{json, Value};

/// DeepSeek's own words, copied from the app's log.
const DEEPSEEK_400: &str = "An assistant message with 'tool_calls' must be followed by tool \n
messages responding to each 'tool_call_id'. (insufficient tool messages following tool_calls \n
message)";

/// The provider's rule, as the provider applies it: the messages that
/// answer an assistant's tool_calls must be the NEXT messages, in order,
/// with nothing in between.
fn pairs_are_whole(body: &Value) -> bool {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let mut i = 0;
    while i < messages.len() {
        let m = &messages[i];
        if m["role"] == "assistant" {
            let calls = m["tool_calls"].as_array().cloned().unwrap_or_default();
            if !calls.is_empty() {
                let mut j = i + 1;
                for call in &calls {
                    let id = call["id"].as_str().unwrap_or_default();
                    if j >= messages.len() {
                        return false;
                    }
                    if messages[j]["role"] != "tool" {
                        return false;
                    }
                    if messages[j]["tool_call_id"].as_str().unwrap_or_default() != id {
                        return false;
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    true
}

/// A loopback OpenAI-compatible server that enforces the pairing rule.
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
        arguments: json!({"patch": "*** Begin Patch"}),
        signature: None,
    }
}

/// The shape the loop used to build: the reminder lands BETWEEN the
/// assistant that declared the call and the tool message that answered it.
fn reminder_between_the_call_and_its_answer() -> Vec<ChatMessage> {
    vec![
        ChatMessage::user("patch the chapter"),
        ChatMessage::assistant_with_tools("", vec![call("call_patch", "apply_patch")]),
        ChatMessage::user(
            "<system-reminder>The same tool has failed 3 times in a row. Change approach.</system-reminder>",
        ),
        ChatMessage::tool("call_patch", "apply_patch", "error: patch does not apply"),
    ]
}

/// The shape the loop builds now: the answer first, the note after it.
fn the_answer_then_the_note() -> Vec<ChatMessage> {
    vec![
        ChatMessage::user("patch the chapter"),
        ChatMessage::assistant_with_tools("", vec![call("call_patch", "apply_patch")]),
        ChatMessage::tool("call_patch", "apply_patch", "error: patch does not apply"),
        ChatMessage::user(
            "<system-reminder>The same tool has failed 3 times in a row. Change approach.</system-reminder>",
        ),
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

/// The reproducer: the reported 400, with the provider's own words.
#[test]
fn a_note_between_the_call_and_its_answer_is_a_400() {
    let server = Strict::start();
    let err = server
        .provider()
        .chat(request(reminder_between_the_call_and_its_answer()))
        .expect_err("the note must break the pair");
    let msg = format!("{err:#}");
    // The provider's message is wrapped; compare it as one line.
    let flat = msg
        .replace("\\n", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        flat.contains("insufficient tool messages following tool_calls message"),
        "the provider's own words must come back: {msg}"
    );
    assert_eq!(server.count(), 1);
}

/// The fix, as the loop now builds it: the answer first, the note after it.
#[test]
fn the_answer_then_the_note_is_accepted() {
    let server = Strict::start();
    let resp = server
        .provider()
        .chat(request(the_answer_then_the_note()))
        .expect("the note after the answer must be accepted");
    assert_eq!(resp.content, "ok");
    assert!(
        pairs_are_whole(&server.last_body()),
        "the wire body must be balanced"
    );
}

/// The safety net: a transcript that is ALREADY broken (a session written
/// before the fix, or a crash between the two pushes) must not become a 400.
#[test]
fn the_repair_saves_a_transcript_that_is_already_broken() {
    let server = Strict::start();
    let sent = wire_messages(reminder_between_the_call_and_its_answer(), 0);
    let resp = server
        .provider()
        .chat(request(sent))
        .expect("the repaired transcript must be accepted");
    assert_eq!(resp.content, "ok");
    assert!(
        pairs_are_whole(&server.last_body()),
        "the wire body must be balanced"
    );
}

/// The repair must not touch a healthy transcript: dropping pairs that are
/// fine would silently delete executed work from the model's view.
#[test]
fn a_healthy_transcript_is_left_alone() {
    let mut history: Vec<ChatMessage> = vec![ChatMessage::system("you are close")];
    for i in 0..40 {
        history.push(ChatMessage::user(format!("question {i}")));
        history.push(ChatMessage::assistant_with_tools(
            "",
            vec![call(&format!("c{i}"), "read_file")],
        ));
        history.push(ChatMessage::tool(&format!("c{i}"), "read_file", "body"));
    }
    let before = history.len();
    let sent = wire_messages(history, 0);
    assert_eq!(sent.len(), before, "nothing may be dropped");
    let declared: usize = sent
        .iter()
        .filter(|m| !m.tool_calls.is_empty())
        .map(|m| m.tool_calls.len())
        .sum();
    assert_eq!(declared, 40, "every declared call must survive");
}

/// R24-C.1: the evidence a 400 needs - the server's body and the request's
/// shape - captured where the body still is.
#[test]
fn the_evidence_names_the_body_and_the_shape_of_the_request() {
    let body = r#"{"error":{"message":"An assistant message with 'tool_calls' must be followed by tool messages responding to each 'tool_call_id'. (insufficient tool messages following tool_calls message)","type":"invalid_request_error"},"note":"api_key sk-live-0123456789abcdef"}"#;
    let mut messages = vec![ChatMessage::user("go")];
    messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![call("call_patch", "apply_patch")],
    ));
    messages.push(ChatMessage::tool("call_patch", "apply_patch", "error"));
    let req = request(messages);

    let evidence = close_core::openai_provider::http_evidence(
        "openai",
        "https://api.deepseek.com/chat/completions",
        400,
        body,
        &req,
    )
    .expect("a 400 must produce evidence");
    assert!(
        evidence.contains("insufficient tool messages following tool_calls message"),
        "the server's own words must be in the evidence: {evidence}"
    );
    assert!(evidence.contains("messages=3"), "the message count: {evidence}");
    assert!(evidence.contains("tool_calls=1"), "the tool-call count: {evidence}");
    assert!(
        evidence.contains("longest_message_chars="),
        "the longest message length: {evidence}"
    );
    // The key must never reach the log.
    assert!(
        !evidence.contains("sk-live-0123456789abcdef"),
        "the key must be redacted: {evidence}"
    );
    assert!(evidence.contains("REDACTED"), "the redaction is visible: {evidence}");
}

/// A 200 is not a 400: no evidence is written for it.
#[test]
fn a_successful_request_produces_no_evidence() {
    let req = request(vec![ChatMessage::user("go")]);
    assert!(
        close_core::openai_provider::http_evidence("openai", "https://x", 200, "{}", &req).is_none(),
        "only a 400 is evidence"
    );
}
