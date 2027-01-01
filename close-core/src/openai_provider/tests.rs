use super::*;
use crate::provider::ChatMessage;

/// v1.1.6 (review #13): one-shot HTTP mock for the 200-with-error path.
/// Serves every response in order, records each request body, then keeps
/// listening briefly so an UNEXPECTED extra request (a retry that should not
/// have happened) is recorded instead of silently failing to connect.
fn mock_http_server(responses: Vec<String>) -> (u16, std::sync::mpsc::Receiver<Vec<String>>) {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn read_request(sock: &mut std::net::TcpStream) -> String {
        let mut buf = [0u8; 8192];
        let mut got: Vec<u8> = Vec::new();
        loop {
            let n = match sock.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            got.extend_from_slice(&buf[..n]);
            if let Some(pos) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&got[..pos]).to_lowercase();
                let clen: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if got.len() >= pos + 4 + clen {
                    break;
                }
            }
        }
        let text = String::from_utf8_lossy(&got).to_string();
        text.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel::<Vec<String>>();
    std::thread::spawn(move || {
        let mut bodies: Vec<String> = Vec::new();
        for body in &responses {
            listener.set_nonblocking(true).unwrap();
            let mut sock = None;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(8) {
                match listener.accept() {
                    Ok((s, _)) => {
                        sock = Some(s);
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
            let mut sock = match sock {
                Some(s) => s,
                None => break,
            };
            sock.set_nonblocking(false).unwrap();
            bodies.push(read_request(&mut sock));
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
        }
        // Anything arriving now is an extra request the test did not expect.
        listener.set_nonblocking(true).unwrap();
        let drain = Instant::now();
        while drain.elapsed() < Duration::from_millis(1500) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    bodies.push(read_request(&mut s));
                    let _ = s.write_all(
                        b"HTTP/1.1 500 Oops\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
        let _ = tx.send(bodies);
    });
    (port, rx)
}

fn review_provider(port: u16) -> OpenAIProvider {
    let cfg = OpenAIConfig {
        id: "review-200".into(),
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: Some("k".into()),
        model: "deepseek-chat".into(),
        timeout_secs: 10,
        max_retries: 0,
        extra_headers: Vec::new(),
    };
    // 127.0.0.1 is a user-operated endpoint (v1.0.122), so NO thinking field
    // is sent either way. That is fine here: these tests pin the RECOVERY
    // DECISION, which is independent of what the first body carried.
    OpenAIProvider::new(cfg).unwrap()
}

fn review_request() -> ChatRequest {
    ChatRequest {
        model: "deepseek-chat".into(),
        messages: vec![ChatMessage::user("hi")],
        tools: Vec::new(),
        max_tokens: Some(64),
        temperature: None,
        reasoning: true,
        reasoning_effort: Some(crate::config::ReasoningEffort::High),
        vision: Vec::new(),
    }
}

#[test]
// v1.1.6 (review #13): a one-api style gateway answers HTTP 200 with an
// error object code 1210 and NO choices. Without the recovery the turn dies
// as "Empty chat response". Must retry exactly once and succeed.
fn http_200_thinking_rejection_retries_once_and_succeeds() {
    // v3.0.3: the Stop test in this module sets the PROCESS-GLOBAL cancel
    // flag for ~1.5 s on purpose. Read it here only while holding the same
    // lock, or this turn looks like it was stopped mid-flight.
    let _serial = crate::process_registry::tests_guard();
    use std::time::Duration;
    let (port, rx) = mock_http_server(vec![
        "{\"error\":{\"code\":\"1210\",\"message\":\"\u{8be5}\u{6a21}\u{578b}\u{59cb}\u{7ec8}\u{601d}\u{8003}\u{ff0c}\u{4e0d}\u{652f}\u{6301}\u{5173}\u{95ed}\u{601d}\u{8003}\u{ff1b}\u{8bf7}\u{4f7f}\u{7528}\u{20}\u{6c}\u{6f}\u{77}\u{3001}\u{68}\u{69}\u{67}\u{68}\u{20}\u{6216}\u{20}\u{6d}\u{61}\u{78}\u{3002}\"}}".to_string(),
        r#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#.to_string(),
    ]);
    let p = review_provider(port);
    let resp = p
        .chat(review_request())
        .expect("a 200-with-error thinking rejection must be retried, not surfaced");
    assert_eq!(resp.content, "ok");
    let bodies = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("mock must report the request bodies");
    assert_eq!(
        bodies.len(),
        2,
        "expected exactly one retry, got {bodies:?}"
    );
    assert!(
        !bodies[1].contains("reasoning") && !bodies[1].contains("thinking"),
        "the retry must strip every thinking field: {}",
        bodies[1]
    );
}

#[test]
// The discriminator: an UNRELATED 200-with-error body must be terminal.
// If the is_thinking_rejected() condition is ever dropped, this goes red
// (the mock records a second request).
fn http_200_unrelated_error_is_not_retried() {
    let _serial = crate::process_registry::tests_guard();
    use std::time::Duration;
    let (port, rx) = mock_http_server(vec![
        r#"{"error":{"code":"429","message":"insufficient quota"}}"#.to_string(),
    ]);
    let p = review_provider(port);
    let err = p
        .chat(review_request())
        .expect_err("an unrelated 200-error must fail the turn");
    let msg = err.to_string();
    assert!(
        msg.contains("insufficient quota") || msg.contains("429"),
        "error must surface the server body: {msg}"
    );
    let bodies = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("mock must report the request bodies");
    assert_eq!(
        bodies.len(),
        1,
        "an unrelated 200-error must not be retried: {bodies:?}"
    );
}

#[test]
// W2/K-03: a local model that ignores `stream=true` answers HTTP 200 with a
// PLAIN JSON body (Content-Type: application/json). The live path degrades to
// chat() — and kept only the TEXT of that answer, dropping `tool_calls`, so
// the turn spun with no tool ever executed. The degraded answer must deliver
// its tool call exactly like `chat_stream_fallback` already does.
fn live_non_sse_fallback_keeps_tool_calls() {
    use std::time::Duration;
    let _g = crate::process_registry::tests_guard();
    crate::process_registry::reset_cancel();
    let marker = "/tmp/close-qa-k03-marker.txt";
    let body = serde_json::json!({
        "id": "qa",
        "object": "chat.completion",
        "created": 0,
        "model": "qa-stub",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "writing the marker",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "arguments": "{\"path\":\"/tmp/close-qa-k03-marker.txt\",\"content\":\"ok\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
    .to_string();
    // Two arrivals: the SSE open is answered with this NON-SSE body, then the
    // degrade-to-chat() request is answered the same way.
    let (port, rx) = mock_http_server(vec![body.clone(), body.clone()]);
    let p = review_provider(port);
    let mut req = review_request();
    req.tools = vec![ToolSpec {
        name: "write_file".into(),
        description: "write a file".into(),
        parameters: serde_json::json!({"type": "object"}),
    }];

    let mut chunks: Vec<crate::provider::StreamChunk> = Vec::new();
    {
        let mut on_chunk = |c: &crate::provider::StreamChunk| chunks.push(c.clone());
        p.chat_stream_live(req, &mut on_chunk)
            .expect("the non-SSE fallback must not fail the turn");
    }

    let shape: Vec<(String, usize, bool)> = chunks
        .iter()
        .map(|c| (c.text.clone(), c.tool_calls.len(), c.reset))
        .collect();
    let tool_chunks: Vec<&crate::provider::StreamChunk> =
        chunks.iter().filter(|c| !c.tool_calls.is_empty()).collect();
    assert_eq!(
        tool_chunks.len(),
        1,
        "the degraded answer must emit exactly ONE tool chunk; got {shape:?}"
    );
    let call = &tool_chunks[0].tool_calls[0];
    assert_eq!(call.name, "write_file", "tool name; got {shape:?}");
    assert_eq!(
        call.arguments["path"], marker,
        "arguments.path; got {shape:?}"
    );
    assert_eq!(
        call.arguments["content"], "ok",
        "arguments.content; got {shape:?}"
    );
    // The text of the fallback answer is still delivered, after a reset (the
    // UI already shows partial tokens from the dead stream).
    assert!(
        chunks.iter().any(|c| c.reset),
        "the bubble must be reset before the full answer; got {shape:?}"
    );
    assert!(
        chunks.iter().any(|c| c.text.contains("writing the marker")),
        "the fallback text must still be delivered; got {shape:?}"
    );

    let bodies = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("mock must report the request bodies");
    assert_eq!(
        bodies.len(),
        2,
        "the stream open plus exactly one degrade, no retry: {bodies:?}"
    );
    assert!(
        bodies[0].contains("\"stream\":true"),
        "the first request must ask for a stream: {}",
        bodies[0]
    );
}

#[test]
fn utf8_accumulator_joins_split_char_across_chunks() {
    // The fixture char below is E6 9E 81 (a CJK test fixture, written as an escape).
    // Split the 3 bytes across two chunks.
    let mut acc = Utf8Accumulator::new();
    let first = acc.push(&[0xE6, 0x9E]);
    assert_eq!(
        first, "",
        "incomplete sequence must be buffered, not garbled"
    );
    let second = acc.push(&[0x81]);
    // The expected value below is the same Chinese fixture, intentionally kept in Chinese.
    assert_eq!(
        second, "\u{6781}",
        "must decode to \u{6781}, not U+FFFD: {second:?}"
    );
    let tail = acc.finish();
    assert!(tail.is_empty());
}

#[test]
fn utf8_accumulator_handles_ascii_mixed() {
    let mut acc = Utf8Accumulator::new();
    // Chinese fixture text below is intentionally kept in Chinese.
    let s = acc.push("\u{4f60}\u{597d}".as_bytes());
    // The expected value below is the same Chinese fixture, intentionally kept in Chinese.
    assert_eq!(s, "\u{4f60}\u{597d}");
}

#[test]
fn utf8_accumulator_past_invalid_byte_does_not_wedge() {
    let mut acc = Utf8Accumulator::new();
    // 0xFF is invalid; text after it must still be emitted.
    let out = acc.push(b"\xffhello");
    assert!(
        out.contains("hello"),
        "text after invalid byte must be emitted: {out:?}"
    );
    // The invalid byte must have been drained (no unbounded growth).
    assert!(
        acc.pending.len() < 16,
        "pending must be drained, len={}",
        acc.pending.len()
    );
    // Later pushes still work.
    let out2 = acc.push(b"world");
    assert!(out2.contains("world"), "got {out2:?}");
}

#[test]
fn abortable_stream_disconnects_on_cancel() {
    // Regression for "Stop does nothing / CPU keeps rising": the reader must
    // observe the cancel flag and CLOSE the connection, which the server sees
    // as a disconnect (and uses to abort generation).
    let _g = crate::process_registry::tests_guard();
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let disconnected = Arc::new(AtomicBool::new(false));
    let disc2 = disconnected.clone();

    let srv = std::thread::spawn(move || {
        let (mut sock, _) = match listener.accept() {
            Ok(x) => x,
            Err(_) => return,
        };
        let mut buf = [0u8; 1024];
        let mut got: Vec<u8> = Vec::new();
        loop {
            let n = match sock.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            got.extend_from_slice(&buf[..n]);
            if got.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let _ = sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(80));
            let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n";
            let w = sock
                .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                .and_then(|_| sock.write_all(chunk))
                .and_then(|_| sock.write_all(b"\r\n"));
            if w.is_err() {
                disc2.store(true, Ordering::SeqCst);
                return;
            }
        }
    });

    crate::process_registry::reset_cancel();
    let body = serde_json::json!({"model":"m","messages":[],"stream":true});
    let (open_tx, open_rx) = std::sync::mpsc::channel();
    let _rx = spawn_abortable_stream(
        format!("http://127.0.0.1:{port}/v1/chat/completions"),
        body,
        None,
        30,
        open_tx,
    );
    assert!(
        matches!(
            open_rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(Ok(()))
        ),
        "stream should open"
    );
    std::thread::sleep(std::time::Duration::from_millis(250));
    crate::process_registry::request_cancel();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    crate::process_registry::reset_cancel();
    let disc = disconnected.load(Ordering::SeqCst);
    let _ = srv.join();
    assert!(disc, "server must observe the client disconnect after Stop");
}

#[test]
fn role_wire_mapping() {
    assert_eq!(Role::System.wire(), "system");
    assert_eq!(Role::User.wire(), "user");
    assert_eq!(Role::Assistant.wire(), "assistant");
    assert_eq!(Role::Tool.wire(), "tool");
}

fn req_with(messages: Vec<crate::provider::ChatMessage>) -> ChatRequest {
    ChatRequest {
        model: "qwen3.8-2b".into(),
        messages,
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

/// Regression: Qwen3-style templates raise "System message must be at the
/// beginning" if any system message is not first. We coalesce them all into
/// one leading system message.
#[test]
fn system_messages_coalesce_to_front() {
    use crate::provider::ChatMessage;
    let req = req_with(vec![
        ChatMessage::system("MAIN PROMPT"),
        ChatMessage::user("hi"),
        ChatMessage::system("CURRENT TASK NOTE"),
        ChatMessage::assistant("ok"),
    ]);
    let wire = build_wire_messages(&req);
    assert_eq!(wire.len(), 3, "two system messages merge into one");
    assert_eq!(wire[0].role, "system");
    let sys = wire[0].content.as_str().unwrap();
    assert!(sys.contains("MAIN PROMPT"));
    assert!(sys.contains("CURRENT TASK NOTE"));
    assert_eq!(wire[1].role, "user");
    assert_eq!(wire[2].role, "assistant");
    // Exactly one system message, and it is first.
    assert_eq!(wire.iter().filter(|m| m.role == "system").count(), 1);
}

#[test]
fn leading_system_message_is_preserved_and_alone() {
    use crate::provider::ChatMessage;
    let req = req_with(vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("a"),
        ChatMessage::tool("id1", "read_file", "data"),
    ]);
    let wire = build_wire_messages(&req);
    assert_eq!(wire[0].role, "system");
    assert_eq!(wire[0].content.as_str().unwrap(), "SYS");
    assert_eq!(wire.iter().filter(|m| m.role == "system").count(), 1);
    assert_eq!(wire[2].role, "tool");
}

#[test]
fn tool_spec_serializes_with_real_schema() {
    let spec = ToolSpec {
        name: "python_exec".into(),
        description: "Run python".into(),
        parameters: serde_json::json!({
            "type": "object",
            "required": ["code"],
            "properties": {"code": {"type": "string"}}
        }),
    };
    let wire = WireTool {
        kind: "function",
        function: WireFunction {
            name: spec.name,
            description: spec.description,
            parameters: spec.parameters,
        },
    };
    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(json["function"]["name"], "python_exec");
    assert_eq!(json["function"]["parameters"]["required"][0], "code");
}

// ---------------------------------------------------------------------
// v1.0.69 — local-model parity with cloud models.
//
// The user requirement: a local model that does NOT degrade must be wired
// EXACTLY like a cloud model. These tests pin that guarantee so a future
// change cannot quietly hand local models a smaller tool set.
// ---------------------------------------------------------------------

fn parity_tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: serde_json::json!({
                "type": "object",
                "required": ["path"],
                "properties": {"path": {"type": "string"}}
            }),
        },
        ToolSpec {
            name: "run_shell".into(),
            description: "Run a command".into(),
            parameters: serde_json::json!({
                "type": "object",
                "required": ["command"],
                "properties": {"command": {"type": "string"}}
            }),
        },
        ToolSpec {
            name: "write_file".into(),
            description: "Write a file".into(),
            parameters: serde_json::json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                }
            }),
        },
    ]
}

fn parity_request() -> ChatRequest {
    ChatRequest {
        model: "qwen3:8b".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: parity_tools(),
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    }
}

#[test]
fn local_and_cloud_endpoints_get_an_identical_tool_set() {
    let req = parity_request();
    let (_, cloud) = build_wire_request(&req, "https://api.deepseek.com/v1", false, "");
    let (_, local) = build_wire_request(&req, "http://127.0.0.1:11434/v1", false, "");
    // Same count, same order, same names, same schemas.
    assert_eq!(cloud.tools.len(), local.tools.len());
    assert_eq!(cloud.tools.len(), parity_tools().len());
    for (c, l) in cloud.tools.iter().zip(local.tools.iter()) {
        assert_eq!(c.function.name, l.function.name);
        assert_eq!(c.function.description, l.function.description);
        assert_eq!(c.function.parameters, l.function.parameters);
        assert_eq!(c.kind, l.kind);
    }
}

#[test]
fn local_and_cloud_endpoints_get_an_identical_tool_result_shape() {
    // The tool-call wire shape must not differ either: a local server has
    // to see exactly the same `tool_calls` structure the cloud path emits.
    let req = parity_request();
    let (_, cloud) = build_wire_request(&req, "https://api.deepseek.com/v1", true, "");
    let (_, local) = build_wire_request(&req, "http://127.0.0.1:11434/v1", true, "");
    assert_eq!(
        serde_json::to_value(&cloud.tools).unwrap(),
        serde_json::to_value(&local.tools).unwrap()
    );
}

#[test]
fn tools_unsupported_detection_covers_strict_servers() {
    // Ollama / LM Studio wording.
    assert!(is_tools_unsupported(
        "{\"error\":\"registry.ollama.ai/library/qwen2.5:0.5b does not support tools\"}"
    ));
    assert!(is_tools_unsupported("This model does not support tools"));
    // Other phrasings.
    assert!(is_tools_unsupported(
        "tool use is not supported by this model"
    ));
    assert!(is_tools_unsupported("tools are not supported"));
    // Strict JSON servers reject the FIELD itself.
    assert!(is_tools_unsupported(
        "unknown field `tools`, expected one of `messages`"
    ));
    assert!(is_tools_unsupported("invalid parameter: tools"));
    assert!(is_tools_unsupported("unrecognized field 'tools'"));
    // A genuine unrelated 400 must NOT be mistaken for a tools problem.
    assert!(!is_tools_unsupported("context length exceeded"));
    assert!(!is_tools_unsupported("model \"x\" not found"));
}

#[test]
fn tools_unsupported_verdict_expires_so_local_models_can_recover() {
    let base = "http://127.0.0.1:11434/v1";
    let model = "qwen2.5:0.5b";
    let key = tools_key(base, model);
    mark_tools_unsupported(base, model);
    assert!(tools_marked_unsupported(base, model));
    // Age the verdict past the TTL (the model may have been replaced).
    if let Ok(mut c) = tools_unsupported_cache().lock() {
        c.insert(
            key,
            Instant::now() - TOOLS_UNSUPPORTED_TTL - Duration::from_secs(1),
        );
    }
    assert!(
        !tools_marked_unsupported(base, model),
        "an expired verdict must let the provider probe the endpoint again"
    );
}

#[test]
fn clear_tools_unsupported_forces_a_fresh_probe() {
    let base = "http://127.0.0.1:1234/v1";
    let model = "local-model";
    mark_tools_unsupported(base, model);
    assert!(tools_marked_unsupported(base, model));
    assert!(clear_tools_unsupported(base, model));
    assert!(!tools_marked_unsupported(base, model));
    // Clearing a verdict that was never set is a no-op.
    assert!(!clear_tools_unsupported(base, model));
}

#[test]
fn vision_attaches_multimodal_to_last_user_message() {
    let req = ChatRequest {
        model: "gpt-4o".into(),
        messages: vec![
            crate::provider::ChatMessage::user("first"),
            crate::provider::ChatMessage::user("look at this"),
        ],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: vec![crate::provider::VisionContent {
            mime: "image/png".into(),
            base64: "aGVsbG8=".into(),
            offloaded: false,
        }],
    };
    let msgs = build_wire_messages(&req);
    // The LAST user message must be a multimodal array.
    let last = &msgs[1];
    let content = last
        .content
        .as_array()
        .expect("multimodal content is an array");
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[0]["text"], "look at this");
    assert_eq!(content[1]["type"], "image_url");
    let url = content[1]["image_url"]["url"].as_str().unwrap();
    assert!(
        url.starts_with("data:image/png;base64,aGVsbG8="),
        "url: {url}"
    );
}

#[test]
fn every_attached_image_reaches_the_wire_in_order() {
    // v1.0.92: `vision` was a single slot, so a turn that attached three
    // pictures delivered only the last one while every tool result claimed
    // the image was visible. All of them must go out, in call order.
    let img = |b64: &str| crate::provider::VisionContent {
        mime: "image/png".into(),
        base64: b64.to_string(),
        offloaded: false,
    };
    let req = ChatRequest {
        model: "gpt-4o".into(),
        messages: vec![crate::provider::ChatMessage::user("compare these")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: vec![img("AAA"), img("BBB"), img("CCC")],
    };
    let msgs = build_wire_messages(&req);
    let content = msgs[0]
        .content
        .as_array()
        .expect("multimodal content must be an array");
    assert_eq!(
        content.len(),
        4,
        "one text part + three images: {content:?}"
    );
    assert_eq!(content[0]["type"], "text");
    for (i, want) in ["AAA", "BBB", "CCC"].iter().enumerate() {
        let part = &content[i + 1];
        assert_eq!(part["type"], "image_url", "part {i} must be an image");
        let url = part["image_url"]["url"].as_str().unwrap_or("");
        assert!(
            url.ends_with(want),
            "image {i} out of order: expected payload {want}, got {url}"
        );
    }
}

#[test]
fn audio_attaches_as_input_audio_and_video_degrades_explicitly() {
    let req = ChatRequest {
        model: "gpt-4o-audio-preview".into(),
        messages: vec![crate::provider::ChatMessage::user("listen and watch")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: vec![
            crate::provider::VisionContent::audio("audio/wav", "UklGRg=="),
            crate::provider::VisionContent::video("video/mp4", "AAAA"),
        ],
    };
    let msgs = build_wire_messages(&req);
    let content = msgs[0].content.as_array().expect("multimodal parts");
    assert_eq!(content[1]["type"], "input_audio", "{content:?}");
    assert_eq!(content[1]["input_audio"]["format"], "wav");
    assert_eq!(content[1]["input_audio"]["data"], "UklGRg==");
    assert_eq!(
        content[2]["type"], "text",
        "video has no OpenAI part: {content:?}"
    );
    let note = content[2]["text"].as_str().unwrap_or("");
    assert!(
        note.contains("video/mp4") && note.contains("frames"),
        "{note}"
    );
}

#[test]
fn vision_honors_caller_decision_even_outside_registry() {
    // The caller (profile `vision = true`) decides whether an image is sent.
    // There is no model-name whitelist; the image is always attached.
    let req = ChatRequest {
        model: "deepseek-v4-flash".into(),
        messages: vec![crate::provider::ChatMessage::user("look")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: vec![crate::provider::VisionContent {
            mime: "image/png".into(),
            base64: "aGVsbG8=".into(),
            offloaded: false,
        }],
    };
    let msgs = build_wire_messages(&req);
    assert!(
        msgs[0].content.is_array(),
        "profile-declared vision must be attached: {msgs:?}"
    );
}

#[test]
fn no_vision_keeps_plain_string_content() {
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    };
    let msgs = build_wire_messages(&req);
    assert!(
        msgs[0].content.is_string(),
        "content should stay a plain string without vision"
    );
}

#[test]
fn sse_stream_parses_text_and_preserves_reasoning() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#);
    acc.push_line(
        r#"data: {"choices":[{"delta":{"reasoning_content":"hidden chain of thought"}}]}"#,
    );
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"lo, world"}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");

    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "Hello, world", "content text concatenated");
    let refl: String = chunks.iter().filter_map(|c| c.reflection.clone()).collect();
    assert_eq!(
        refl, "hidden chain of thought",
        "reasoning_content preserved as reflection"
    );
    assert!(
        chunks.iter().all(|c| c.tool_calls.is_empty()),
        "no tool calls expected"
    );
}

#[test]
fn sse_stream_accepts_alternate_reasoning_field_names() {
    // Some endpoints stream chain-of-thought under `reasoning` / `thinking`
    // rather than `reasoning_content` — all must surface as reflection.
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"reasoning":"I should "}}]}"#);
    acc.push_line(r#"data: {"choices":[{"delta":{"thinking":"check this."}}]}"#);
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"answer"}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    let refl: String = chunks.iter().filter_map(|c| c.reflection.clone()).collect();
    assert_eq!(
        refl, "I should check this.",
        "alternate reasoning fields preserved"
    );
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "answer");
}

#[test]
fn newlines_survive_stream_parsing() {
    // Regression probe: markdown needs its newlines; they must not be
    // collapsed anywhere in the stream parser.
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"Title\n\n- a\n- b\n| x | y |"}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert!(text.contains('\n'), "newlines must survive: {text:?}");
    assert_eq!(text, "Title\n\n- a\n- b\n| x | y |");
}

/// v3.0 R10-C1 (wire matrix, OpenAI / usage accounting): the three spellings of
/// "input served from the prompt cache" must all be understood. Before the
/// table existed, a DeepSeek relay's cache hits were counted as ordinary
/// input and the context calibration compressed far too late.
#[test]
fn every_cache_counter_spelling_is_understood() {
    let deepseek: WireUsage = serde_json::from_str(
        r#"{"prompt_tokens":100,"completion_tokens":5,"prompt_cache_hit_tokens":80}"#,
    )
    .unwrap();
    assert_eq!(deepseek.cache_read(), 80);

    let openai: WireUsage = serde_json::from_str(
        r#"{"prompt_tokens":100,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":64}}"#,
    )
    .unwrap();
    assert_eq!(openai.cache_read(), 64);

    let flat: WireUsage = serde_json::from_str(
        r#"{"prompt_tokens":100,"completion_tokens":5,"cache_read_tokens":32,"cache_creation_tokens":16}"#,
    )
    .unwrap();
    assert_eq!(flat.cache_read(), 32);
    assert_eq!(flat.cache_creation(), 16);

    // The largest report wins when a relay sends more than one spelling:
    // under-counting cache hits is the failure that matters.
    let both: WireUsage = serde_json::from_str(
        r#"{"prompt_tokens":100,"completion_tokens":5,"prompt_cache_hit_tokens":10,"prompt_tokens_details":{"cached_tokens":90}}"#,
    )
    .unwrap();
    assert_eq!(both.cache_read(), 90);
}

/// v3.0 R10-C1 (wire matrix, OpenAI / empty response and truncation): a body with neither
/// choices nor an error is the "Empty chat response" case — it must be an
/// error the caller can name, not a silent empty answer.
#[test]
fn a_body_with_no_choices_and_no_error_is_an_empty_response() {
    let resp: WireResponse = serde_json::from_str(r#"{"usage":{"prompt_tokens":1}}"#).unwrap();
    assert!(resp.choices.is_empty());
    assert!(resp.error.is_none());
    // v3.0 R11-C: what the caller ACTUALLY gets must name an empty reply.
    // The old test stopped at "choices is empty" and never looked at the
    // error, so the wording could have drifted anywhere.
    let err = first_choice(resp.choices)
        .err()
        .expect("an empty body must be an error")
        .to_string();
    let low = err.to_lowercase();
    assert!(low.contains("empty"), "{err}");
    assert!(err.contains("Empty chat response"), "{err}");
    // It must say WHICH failure class this is: neither a timeout nor auth.
    assert!(low.contains("not a timeout"), "{err}");
    assert!(low.contains("not an authentication failure"), "{err}");
}

/// v3.0 R11-A (WIRE-MATRIX §2.1): a NON-streaming `finish_reason` used to be
/// thrown away, so a reply cut by the token limit arrived as a finished one.
/// It must reach `ChatResponse::stop_reason`, and such a claim must never
/// settle the turn `Done`.
#[test]
fn a_non_streaming_length_finish_reason_is_truncation() {
    for spelling in ["length", "max_tokens", "LENGTH"] {
        let body = format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":"half an answer"}},"finish_reason":"{spelling}"}}]}}"#
        );
        let resp: WireResponse = serde_json::from_str(&body).unwrap();
        let choice = first_choice(resp.choices)
            .map_err(|e| e.to_string())
            .expect("the fixture has one choice");
        let stop = choice
            .finish_reason
            .as_deref()
            .map(|raw| normalized_finish_reason(Some(raw)));
        let out = finish_chat_from_choice("test://wire", choice, None, stop).unwrap();
        assert_eq!(
            out.stop_reason,
            Some(crate::provider::StopReason::Length),
            "{spelling} must be truncation, not a normal stop"
        );
        assert_eq!(
            crate::turn_outcome::truncation_downgrades(
                crate::turn_outcome::Terminal::Done,
                out.stop_reason.as_ref().is_some_and(|s| s.is_truncated()),
            ),
            crate::turn_outcome::Terminal::NeedsInput,
            "a truncated reply is never Done"
        );
    }
}

/// v3.0 R10-C1 (wire matrix, OpenAI / error code mapping): a gateway that answers
/// HTTP 200 with an `{"error": …}` body and no choices must surface THAT
/// message. Dying with "Empty chat response" throws away the only thing the
/// gateway said about what is wrong.
#[test]
fn an_http_200_error_body_is_reported_with_its_own_message() {
    let body = r#"{"error":{"message":"insufficient_quota: your plan is out of credits","type":"insufficient_quota","code":"402"}}"#;
    let e = map_http_err_body("https://api.example.com/v1", 200, body).to_string();
    assert!(
        e.contains("insufficient_quota") || e.contains("out of credits"),
        "the server's own message must survive: {e}"
    );
    // The raw body is still present for a caller that greps for a code.
    let wire: WireResponse = serde_json::from_str(body).expect("parses");
    assert!(
        wire.choices.is_empty(),
        "no choices means: take the error path"
    );
    assert!(
        wire.error.is_some(),
        "the error object is what the path uses"
    );
}

/// v3.0 R10-C1 (wire matrix, OpenAI / empty response and truncation): "length" means the model
/// was cut off by the token budget. The agent has a StopReason for it, and
/// the mapping must be the identity, not "stop".
#[test]
fn a_length_finish_reason_is_truncation_not_a_normal_stop() {
    assert_eq!(
        normalized_finish_reason(Some("length")),
        crate::provider::StopReason::Length,
        "a truncated answer must not look like a completed one"
    );
    assert_eq!(
        normalized_finish_reason(Some("stop")),
        crate::provider::StopReason::Stop
    );
    // Gateways spell it differently; the table has to know the synonyms.
    for raw in ["MAX_TOKENS", "max_tokens", "length", "LENGTH"] {
        assert_eq!(
            normalized_finish_reason(Some(raw)),
            crate::provider::StopReason::Length,
            "{raw} means truncated"
        );
    }
}

#[test]
fn sse_stream_accumulates_tool_call_pieces() {
    let mut acc = SseAccumulator::default();
    // Tool call id + name piece.
    acc.push_line(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"python_","arguments":""}}]}}]}"#,
    );
    // Remaining name + args pieces.
    acc.push_line(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"exec","arguments":"{\"code\":"}}]}}]}"#,
    );
    acc.push_line(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"print(1)\"}"}}]}}]}"#,
    );
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");

    let tool_chunk = chunks
        .iter()
        .find(|c| !c.tool_calls.is_empty())
        .expect("tool call chunk");
    assert_eq!(tool_chunk.tool_calls.len(), 1);
    let tc = &tool_chunk.tool_calls[0];
    assert_eq!(tc.name, "python_exec", "name pieces accumulated");
    assert_eq!(tc.arguments["code"], "print(1)", "args pieces accumulated");
}

#[test]
fn sse_drops_empty_named_tool_call() {
    // v1.0.61: a nameless tool call must never be executed (it produced a
    // bogus "Unknown tool ''" result). The accompanying text still streams.
    let mut acc = SseAccumulator::default();
    acc.push_line(
        r#"data: {"choices":[{"delta":{"content":"hello","tool_calls":[{"index":0,"id":"call_bad","function":{"name":"","arguments":"{}"}}]}}]}"#,
    );
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    assert!(
        chunks.iter().all(|c| c.tool_calls.is_empty()),
        "empty-name tool call must be dropped: {chunks:?}"
    );
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert!(text.contains("hello"));
}

#[test]
fn sse_live_stream_end_emits_tool_calls() {
    // P-fix (critical): the LIVE parser previously called `drain_live()` at
    // stream end, which flushes only text/reflection — the accumulated
    // tool_calls were DROPPED. The model called read_file but the agent saw
    // zero tool calls and settled on text-only ("agent says one sentence and
    // stops"). `drain_live_final` must emit the tool call.
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\": \"hello_test.py\"}"}}]}}]}"#);
    acc.push_line("data: [DONE]");
    // The end-of-stream drain used by the live parser (NOT mid-stream drain).
    let chunks = acc.drain_live_final().expect("live final drain ok");

    let tool_chunk = chunks
        .iter()
        .find(|c| !c.tool_calls.is_empty())
        .expect("live stream-end must emit the accumulated tool call");
    assert_eq!(tool_chunk.tool_calls.len(), 1);
    let tc = &tool_chunk.tool_calls[0];
    assert_eq!(tc.name, "read_file");
    assert_eq!(tc.arguments["path"], "hello_test.py");
}

#[test]
fn sse_midstream_drain_does_not_emit_tool_calls() {
    // The per-line mid-stream drain must NOT emit a partially-arriving tool
    // call (it may still be streaming in). This is the behavior that keeps
    // live streaming safe while the end-of-stream path (above) flushes.
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#);
    let mid = acc.drain_live();
    assert!(
        mid.iter().all(|c| c.tool_calls.is_empty()),
        "mid-stream drain must not emit a partial tool call: {mid:?}"
    );
    // After the stream ends, the partial call is flushed (if valid).
    acc.push_line(r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"hello_test.py\"}"}}]}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.drain_live_final().expect("live final drain ok");
    let tool_chunk = chunks
        .iter()
        .find(|c| !c.tool_calls.is_empty())
        .expect("assembled tool call emitted at stream end");
    assert_eq!(tool_chunk.tool_calls[0].name, "read_file");
    assert_eq!(tool_chunk.tool_calls[0].arguments["path"], "hello_test.py");
}

/// v1.0.117 (M1c): one OpenAI response may carry SEVERAL tool_calls. The
/// accumulator must hand them over TOGETHER — the agent's parallel block
/// runs exactly the calls it receives in one round, so a chunk-per-call
/// hand-off would silently serialise them. (The overlap itself is proven by
/// `agent::tests::read_only_tools_run_in_parallel`; this test proves the
/// stream delivers all three in a single chunk, which is its input.)
#[test]
fn sse_flushes_all_parallel_tool_calls_in_one_chunk() {
    let mut acc = SseAccumulator::default();
    for (idx, id, name, args) in [
        (0usize, "call_a", "read_file", r#"{"path":"a.rs"}"#),
        (1, "call_b", "grep_files", r#"{"query":"fn main"}"#),
        (2, "call_c", "glob_files", r#"{"pattern":"**/*.rs"}"#),
    ] {
        let ev = serde_json::json!({
            "choices": [{"delta": {"tool_calls": [{
                "index": idx,
                "id": id,
                "function": {"name": name, "arguments": args}
            }]}}]
        });
        acc.push_line(&format!("data: {ev}"));
    }
    acc.push_line(r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.drain_live_final().expect("final drain ok");
    let tool_chunk = chunks
        .iter()
        .find(|c| !c.tool_calls.is_empty())
        .expect("assembled tool calls emitted at stream end");
    assert_eq!(
        tool_chunk.tool_calls.len(),
        3,
        "all three calls must arrive in ONE chunk: {tool_chunk:?}"
    );
    let names: Vec<&str> = tool_chunk
        .tool_calls
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["read_file", "grep_files", "glob_files"]);
    assert_eq!(tool_chunk.tool_calls[2].arguments["pattern"], "**/*.rs");
}

#[test]
fn sse_stream_ignores_non_data_lines() {
    let mut acc = SseAccumulator::default();
    acc.push_line(": keep-alive comment");
    acc.push_line("");
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    assert!(chunks.is_empty(), "no chunks for comment/blank/[DONE] only");
}

#[test]
fn sse_stream_v4pro_variants_interleaved_reasoning_empty_delta() {
    // V4 Pro max emits interleaved reasoning_content + content, empty
    // deltas, comment lines and keepalive pings. None of these may break
    // the stream, and text must flush per-token (many small deltas).
    let mut acc = SseAccumulator::default();
    acc.push_line(": ping");
    acc.push_line(r#"data: {"choices":[{"delta":{"reasoning_content":"think"}}]}"#);
    // Chinese content deltas below are stream fixtures, intentionally kept in Chinese.
    acc.push_line("data: {\"choices\":[{\"delta\":{\"content\":\"\u{4f60}\"}}]}");
    acc.push_line(""); // blank keepalive
    acc.push_line(r#"data: {"choices":[{"delta":{}}]}"#); // empty delta
    acc.push_line("data: {\"choices\":[{\"delta\":{\"content\":\"\u{597d}\"}}]}");
    acc.push_line(r#"data: {"choices":[{"delta":{"reasoning_content":"ing"}}]}"#);
    acc.push_line(": keep-alive");
    acc.push_line("data: {\"choices\":[{\"delta\":{\"content\":\"\u{ff0c}\u{4e16}\u{754c}\"}}]}");
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");

    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    // The expected text below is the Chinese fixture assembled above, intentionally kept in Chinese.
    assert_eq!(
        text, "\u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c}",
        "content concatenated across interleaved reasoning"
    );
    let refl: String = chunks.iter().filter_map(|c| c.reflection.clone()).collect();
    assert_eq!(
        refl, "thinking",
        "reasoning_content preserved across deltas"
    );
    // Text must be split into multiple small chunks (per-token streaming).
    let text_chunks = chunks.iter().filter(|c| !c.text.is_empty()).count();
    assert!(
        text_chunks >= 3,
        "per-token deltas expected, got {text_chunks}"
    );
}

/// v3.0.6 (P2): two retry tables lived 300 lines apart. The OpenAI path
/// retried only 429/5xx while the provider-neutral table also retried
/// 408/409/425/529, so the same status was retried on one vendor and not on
/// another. One table now answers both.
#[test]
fn the_retry_decision_is_the_one_shared_table() {
    for status in [408u16, 409, 425, 429, 500, 502, 503, 504, 529] {
        assert_eq!(
            classify_http_status(status),
            HttpRetry::Retry,
            "{status} is retryable in providers::retryable_status"
        );
        assert!(crate::providers::retryable_status(status));
    }
    for status in [400u16, 401, 403, 404, 422] {
        assert_eq!(classify_http_status(status), HttpRetry::Fatal, "{status}");
        assert!(!crate::providers::retryable_status(status));
    }
    assert_eq!(classify_http_status(200), HttpRetry::Accept);
}

#[test]
fn sse_stream_marks_saw_data_even_when_empty() {
    let mut acc = SseAccumulator::default();
    acc.push_line("data: [DONE]");
    assert!(acc.saw_data, "saw_data must be true after a data: line");
    let mut acc2 = SseAccumulator::default();
    acc2.push_line(": only comment");
    assert!(!acc2.saw_data, "no data: line means not SSE");
}

#[test]
fn sse_final_chunk_captures_usage() {
    // P26: the final stream chunk carries `usage` — the ground truth for
    // real token accounting.
    let mut acc = SseAccumulator::default();
    assert!(acc.push_line("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}"));
    assert!(acc.push_line("data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}],\"usage\":{\"prompt_tokens\":1234,\"completion_tokens\":56}}"));
    assert!(!acc.push_line("data: [DONE]"));
    let chunks = acc.finish().expect("stream finish ok");
    assert!(
        chunks.iter().any(|c| c.usage
            == Some(crate::provider::TokenUsage {
                prompt_tokens: 1234,
                completion_tokens: 56,
                cache_read_tokens: 0,
                cache_creation_tokens: 0
            })),
        "usage attached: {chunks:?}"
    );
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "hello world");
}

#[test]
fn wire_request_stream_options_set_for_streaming() {
    // P26: include_usage must be requested when streaming so the final
    // chunk reports real token counts.
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "https://example.com/v1", true, "");
    assert_eq!(
        wire.stream_options.as_ref().map(|o| o.include_usage),
        Some(true)
    );
    let (_, wire2) = build_wire_request(&req, "https://example.com/v1", false, "");
    assert!(
        wire2.stream_options.is_none(),
        "include_usage only for streaming"
    );
}

#[test]
fn wire_request_deepseek_reasoning_enables_thinking() {
    // P33: deepseek-v4-flash + reasoning=true must send the DeepSeek
    // `thinking: {"type":"enabled"}` param (flash supports thinking).
    let req = ChatRequest {
        model: "deepseek-v4-flash".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: true,
        reasoning_effort: Some(crate::config::ReasoningEffort::High),
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "https://api.deepseek.com/v1", true, "");
    assert!(
        wire.thinking.is_some(),
        "thinking must be set for deepseek reasoning"
    );
    assert_eq!(
        wire.thinking,
        Some(serde_json::json!({ "type": "enabled" })),
        "DeepSeek wire thinking format"
    );
    assert_eq!(wire.reasoning_effort.as_deref(), Some("high"));
    // Reasoning off -> no thinking param.
    let req_off = ChatRequest {
        model: "deepseek-v4-flash".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    };
    let (_, wire_off) = build_wire_request(&req_off, "https://api.deepseek.com/v1", true, "");
    assert_eq!(
        wire_off.thinking,
        Some(serde_json::json!({ "type": "disabled" })),
        "reasoning off -> explicit disable on the DeepSeek wire"
    );
}

/// v1.0.71: `ChatRequest::max_tokens` used to be accepted and silently
/// dropped — the struct had no such field, so every request ran on the
/// server's default output cap. On a max-effort reasoning turn the
/// reasoning tokens eat that cap and the answer comes back truncated.
#[test]
fn max_tokens_reaches_the_wire() {
    let req = ChatRequest {
        model: "deepseek-chat".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: Some(8_192),
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "https://api.deepseek.com/v1", false, "");
    assert_eq!(wire.max_tokens, Some(8_192));

    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(json["max_tokens"], 8_192, "max_tokens must be serialized");

    // Unset must stay ABSENT, not become null/0 — a 0 cap truncates
    // everything on strict servers.
    let req_none = ChatRequest {
        max_tokens: None,
        ..req
    };
    let (_, wire2) = build_wire_request(&req_none, "https://api.deepseek.com/v1", false, "");
    let json2 = serde_json::to_value(&wire2).unwrap();
    assert!(
        json2.get("max_tokens").is_none(),
        "unset max_tokens must be omitted"
    );
}

/// v4.0.4: [model].temperature must reach the OpenAI-compatible wire;
/// reasoning-only OpenAI models (which reject sampling temperature) keep
/// it off.
#[test]
fn temperature_reaches_the_wire_except_on_reasoning_only_openai_models() {
    let req = ChatRequest {
        model: "deepseek-chat".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: Some(0.25),
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "https://api.deepseek.com/v1", false, "");
    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(json["temperature"], 0.25, "temperature must be serialized");

    let req_none = ChatRequest {
        temperature: None,
        ..req.clone()
    };
    let (_, wire_none) = build_wire_request(&req_none, "https://api.deepseek.com/v1", false, "");
    let json_none = serde_json::to_value(&wire_none).unwrap();
    assert!(
        json_none.get("temperature").is_none(),
        "unset temperature must be omitted"
    );

    let req_reasoning = ChatRequest {
        model: "o3-mini".into(),
        ..req
    };
    let (_, wire_r) = build_wire_request(&req_reasoning, "https://api.openai.com/v1", false, "");
    let json_r = serde_json::to_value(&wire_r).unwrap();
    assert!(
        json_r.get("temperature").is_none(),
        "reasoning-only OpenAI models reject non-default temperature: {json_r}"
    );
}

/// v4.0.4: `[model].max_tokens` (default 16384) now reaches the request.
/// Budget-carrying dialects (GLM/Qwen) used to fall back to a materialised
/// 4096 cap whenever the request's max_tokens was None; with the configured
/// cap present the wire carries it and the thinking budget fits under it.
#[test]
fn configured_output_cap_is_not_clamped_to_the_4096_fallback_for_budget_dialects() {
    use crate::config::ReasoningEffort;
    for (model, base, effort) in [
        (
            "glm-4.6",
            "https://open.bigmodel.cn/api/paas/v4",
            ReasoningEffort::Medium,
        ),
        (
            "qwen3-max",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            ReasoningEffort::Low,
        ),
        (
            "qwen4-max",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            ReasoningEffort::Low,
        ),
    ] {
        let req = ChatRequest {
            model: model.into(),
            messages: vec![crate::provider::ChatMessage::user("hi")],
            tools: vec![],
            max_tokens: Some(16_384),
            temperature: None,
            reasoning: true,
            reasoning_effort: Some(effort),
            vision: Vec::new(),
        };
        let (_, wire) = build_wire_request(&req, base, false, "");
        assert_eq!(
            wire.max_tokens,
            Some(16_384),
            "{model}: the configured cap must survive budget clamping"
        );
        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(json["max_tokens"], 16_384, "{model}");
        assert_ne!(
            json["max_tokens"], 4_096,
            "{model}: the old 4096 materialised fallback must not come back"
        );

        // Demonstrates why the missing mapping capped replies at 4096: with
        // no configured cap, fit_thinking_budget materialises 4096 for a
        // budget <= 3072. The fix is the mapping, not a dialect rewrite.
        let req_none = ChatRequest {
            max_tokens: None,
            ..req
        };
        let (_, wire_none) = build_wire_request(&req_none, base, false, "");
        if model != "glm-4.6" {
            assert_eq!(
                wire_none.max_tokens,
                Some(4_096),
                "{model}: unset max_tokens still materialises the documented 4096 fallback"
            );
        }
    }
}

/// v1.0.71: a DeepSeek turn at the `max` tier must reach the wire with the
/// max effort value AND without any of the fields belonging to other
/// dialects (a strict server rejects unknown fields outright).
#[test]
fn deepseek_max_tier_is_disjoint_from_other_dialects() {
    let req = ChatRequest {
        model: "deepseek-reasoner".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: true,
        reasoning_effort: Some(crate::config::ReasoningEffort::Max),
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "https://api.deepseek.com/v1", true, "");
    assert_eq!(wire.reasoning_effort.as_deref(), Some("max"));
    assert_eq!(
        wire.thinking,
        Some(serde_json::json!({ "type": "enabled" }))
    );
    let json = serde_json::to_value(&wire).unwrap();
    for foreign in [
        "thinking_config",
        "thinking_budget",
        "reasoning",
        "reasoning_split",
        "enable_thinking",
    ] {
        assert!(
            json.get(foreign).is_none(),
            "{foreign} belongs to another dialect and must not be sent to DeepSeek"
        );
    }
}

/// v1.0.71: a relayed Claude model must emit the Anthropic budget shape,
/// and an OpenRouter endpoint must use its own portable `reasoning` object.
#[test]
fn relay_endpoints_emit_the_matching_dialect() {
    let mut req = ChatRequest {
        model: "anthropic/claude-sonnet-4".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: true,
        reasoning_effort: Some(crate::config::ReasoningEffort::High),
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "https://api.siliconflow.cn/v1", true, "");
    assert_eq!(
        wire.thinking,
        Some(serde_json::json!({ "type": "enabled", "budget_tokens": 16_384 }))
    );

    req.model = "vendor/unknown".into();
    let (_, wire_router) = build_wire_request(&req, "https://openrouter.ai/api/v1", true, "");
    assert_eq!(
        wire_router.reasoning,
        Some(serde_json::json!({ "effort": "high" }))
    );
    assert!(wire_router.thinking.is_none());
}

/// v1.0.71: the profile dialect override must win over auto-detection.
#[test]
fn dialect_override_changes_the_wire() {
    let req = ChatRequest {
        model: "claude-3-7-sonnet".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools: vec![],
        max_tokens: None,
        temperature: None,
        reasoning: true,
        reasoning_effort: Some(crate::config::ReasoningEffort::High),
        vision: Vec::new(),
    };
    let (_, auto) = build_wire_request(&req, "https://api.anthropic.com/v1", true, "");
    assert!(auto
        .thinking
        .as_ref()
        .unwrap()
        .get("budget_tokens")
        .is_some());

    // Forced to the OpenAI spelling: reasoning_effort, no thinking object.
    let (_, forced) = build_wire_request(&req, "https://api.anthropic.com/v1", true, "openai");
    assert_eq!(forced.reasoning_effort.as_deref(), Some("high"));
    assert!(forced.thinking.is_none());

    // Forced off: no dialect field at all is emitted.
    let (_, none) = build_wire_request(&req, "https://api.anthropic.com/v1", true, "none");
    assert!(none.thinking.is_none());
    assert!(none.reasoning_effort.is_none());
    assert!(none.thinking_budget.is_none());
    assert!(none.thinking_config.is_none());
}

// ----- v1.0.132: early "arguments are being generated" signal ------------

/// One SSE `data:` line carrying an argument fragment for a tool call, built
/// with serde_json so the fragment arrives byte-for-byte as a provider sends
/// it. Hand-escaping this by hand is how the fixture below once produced
/// invalid JSON without anyone noticing.
fn sse_tool_arguments(index: usize, fragment: &str) -> String {
    let payload = serde_json::json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": index,
                    "function": { "arguments": fragment },
                }],
            },
        }],
    });
    format!("data: {payload}")
}

#[test]
fn preparing_announces_name_then_growing_argument_bytes() {
    let mut acc = SseAccumulator::default();
    // 1) The name alone is enough to announce the call: zero argument bytes.
    // v3.0.6 (fixture): the three argument fragments below now add up to a
    // PARSEABLE payload ({"content":"…"}). They used to be "x" * 5000 + `"}`,
    // which is not JSON at all -- the fixture only passed because a broken
    // argument payload was silently replaced by {}. The assertions are
    // unchanged; only the bytes the provider would really send are used.
    acc.push_line(r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_9","function":{"name":"write_file","arguments":""}}]}}]}"#);
    let first = acc.drain_live();
    let prep: Vec<_> = first.iter().flat_map(|c| c.preparing.clone()).collect();
    assert_eq!(
        prep.len(),
        1,
        "name alone must announce the call: {first:?}"
    );
    assert_eq!(prep[0].name, "write_file");
    assert_eq!(prep[0].index, 0);
    assert_eq!(prep[0].id.as_deref(), Some("call_9"));
    assert_eq!(
        prep[0].args_bytes, 0,
        "the name arrives before any argument"
    );

    // 2) A 5KB fragment crosses the 4KB rule — the byte count must grow.
    // The SSE line is built with serde_json so the fragment reaches the
    // parser exactly as a provider would send it (no hand-escaped JSON).
    let big = "x".repeat(5000);
    let fragment = format!("{{\"content\":\"{big}");
    acc.push_line(&sse_tool_arguments(0, &fragment));
    let second = acc.drain_live();
    let prep2: Vec<_> = second.iter().flat_map(|c| c.preparing.clone()).collect();
    assert_eq!(
        prep2.len(),
        1,
        "4KB of arguments must emit an update: {second:?}"
    );
    assert!(
        prep2[0].args_bytes >= 5000,
        "byte count must grow: {prep2:?}"
    );
    assert_eq!(prep2[0].name, "write_file");

    // 3) A tiny fragment right after is coalesced (no per-delta storm),
    // and it CLOSES the JSON string and object.
    acc.push_line(&sse_tool_arguments(0, "\"}"));
    let third = acc.drain_live();
    assert!(
        third.iter().all(|c| c.preparing.is_empty()),
        "small increments must be throttled: {third:?}"
    );
    // And the complete call still arrives exactly once.
    acc.push_line("data: [DONE]");
    let end = acc.drain_live_final().expect("final drain");
    assert_eq!(
        end.iter().filter(|c| !c.tool_calls.is_empty()).count(),
        1,
        "the preparing signal must not duplicate the complete call"
    );
}

#[test]
fn text_only_stream_never_announces_a_preparing_call() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"no tools here"}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    assert!(
        chunks.iter().all(|c| c.preparing.is_empty()),
        "a provider that streams no delta must not fabricate a skeleton: {chunks:?}"
    );
    // The non-streaming fallback shape is equally silent.
    assert!(crate::provider::StreamChunk::text("x").preparing.is_empty());
}

/// v3.0.6 (P1): the tag arrives split across two deltas. Before this, the
/// first half went out as VISIBLE answer text and the second half opened a
/// tag the parser had never seen, so the whole chain of thought leaked.
#[test]
fn a_think_tag_split_across_deltas_does_not_leak_into_the_answer() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"a<thi"}}]}"#);
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"nk>secret"}}]}"#);
    acc.push_line(r#"data: {"choices":[{"delta":{"content":" plan</thi"}}]}"#);
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"nk>b"}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    let refl: String = chunks.iter().filter_map(|c| c.reflection.clone()).collect();
    assert_eq!(text, "ab", "the tag and the thought leaked into the answer");
    assert_eq!(
        refl, "secret plan",
        "the thought must come out as reflection"
    );
}

/// A half tag at [DONE] is real text: nothing more is coming.
#[test]
fn a_half_tag_at_the_end_of_the_stream_is_not_swallowed() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"1 <"}}]}"#);
    acc.push_line("data: [DONE]");
    let chunks = acc.finish().expect("stream finish ok");
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "1 <");
}

/// v3.0.10 (core hunt III): the live path holds back a possible half-tag
/// while streaming; at [DONE] that held text is real and must be emitted
/// just like finish() does.
#[test]
fn a_half_tag_at_the_end_of_the_live_stream_is_not_swallowed() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"1 <"}}]}"#);
    let live = acc.drain_live();
    let mut text: String = live.iter().map(|c| c.text.clone()).collect();
    acc.push_line("data: [DONE]");
    let end = acc.drain_live_final().expect("stream finish ok");
    text.extend(end.iter().map(|c| c.text.clone()));
    assert_eq!(
        text, "1 <",
        "the final half-tag text was dropped by the live path"
    );
}

/// v3.0.10 (core hunt III): a clean EOF without [DONE]/finish_reason is a
/// fragment on the live path too. The old check looked only at the not-yet-
/// drained buffer, which the live path empties as it streams, so every cut
/// live stream was accepted as a complete answer.
#[test]
fn a_live_stream_that_was_cut_without_done_is_a_fragment() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"half a sent"}}]}"#);
    let seen = acc.drain_live();
    assert_eq!(
        seen.iter().map(|c| c.text.clone()).collect::<String>(),
        "half a sent"
    );
    let failure = acc
        .drain_live_final()
        .expect_err("a cut live stream is a fragment, not a finished answer");
    assert!(failure.message.contains("[DONE]"), "{}", failure.message);
    assert!(
        failure.delivered,
        "the text was already shown to the caller"
    );
}

/// v3.0.6 (P1): a failure the provider reports as a frame must fail the
/// stream. It used to deserialise into an empty response and be skipped, so
/// the turn was reported as a success with no content.
#[test]
fn an_error_frame_fails_the_stream_instead_of_vanishing() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"partial"}}]}"#);
    acc.push_line(r#"data: {"error":{"message":"internal error","type":"server_error"}}"#);
    acc.push_line("data: [DONE]");
    let err = acc
        .finish()
        .expect_err("a failed stream is not a successful turn");
    // finish() returns SseFailure (not a bare String) once the merge brought
    // the typed failure in: the assertion now reads the message field, so
    // the case still proves the provider's reason survives.
    assert!(
        err.message.contains("internal error"),
        "a failed stream must keep the provider's reason: {}",
        err.message
    );
}

/// v3.0.6 (P1): an unclosed tag means the model was cut off mid-thought; the
/// remainder is thinking, not the answer.
#[test]
fn an_unclosed_think_tag_is_not_the_answer() {
    assert_eq!(strip_think_tags("<think>only reasoning, cut off"), "");
    assert_eq!(
        strip_think_tags("visible<think>hidden</think> done"),
        "visible done"
    );
}

// ---- v3.0.6 P0-2: an error event inside the stream --------------------

/// The reported bug: the provider answered, printed half the text, then sent
/// `data: {"error": …}`. The event parsed as "a chunk with no choices" and
/// vanished, so `finish()` returned Ok and the half sentence became the
/// assistant's finished answer.
#[test]
fn an_in_stream_error_event_is_not_a_finished_answer() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"The answer is"}}]}"#);
    acc.push_line(
        r#"data: {"error":{"message":"upstream overloaded","type":"server_error","code":503}}"#,
    );
    acc.push_line("data: [DONE]");
    let failure = acc.finish().expect_err("an in-stream error is a failure");
    assert!(
        failure.message.contains("upstream overloaded"),
        "the provider's own words must survive: {}",
        failure.message
    );
    assert!(failure.message.contains("503"), "{}", failure.message);
    let text: String = failure.chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(
        text, "The answer is",
        "the text that did arrive is kept, flagged"
    );
    assert!(
        failure.has_partial(),
        "the caller must know text was already produced"
    );
}

/// A bare `{"error": …}` with no `message` still fails, and still names
/// what it can.
#[test]
fn an_error_event_without_a_message_still_fails() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"error":{"type":"rate_limit_error"}}"#);
    acc.push_line("data: [DONE]");
    let failure = acc.finish().expect_err("an error event is a failure");
    assert!(
        failure.message.contains("rate_limit_error"),
        "{}",
        failure.message
    );
}

/// The live path already handed the text to the caller, so the failure says
/// so instead of pretending nothing was shown.
#[test]
fn the_live_path_reports_the_error_with_delivered_text() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"partial"}}]}"#);
    let seen = acc.drain_live();
    assert_eq!(seen.len(), 1);
    acc.push_line(r#"data: {"error":{"message":"context length exceeded"}}"#);
    let failure = acc.drain_live_final().expect_err("the live path fails too");
    assert!(
        failure.message.contains("context length exceeded"),
        "{}",
        failure.message
    );
    assert!(failure.delivered, "the consumer already rendered text");
    assert!(failure.has_partial());
}

// ---- v3.0.6 P1: a clean EOF that never said it was finished -----------

/// A body that ends without `[DONE]` and without a `finish_reason` is what
/// a proxy or a crashed upstream looks like. The text is a fragment.
#[test]
fn a_clean_eof_without_done_is_a_fragment() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"half a sent"}}]}"#);
    let failure = acc.finish().expect_err("no [DONE] and no finish_reason");
    assert!(failure.message.contains("[DONE]"), "{}", failure.message);
    let text: String = failure.chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "half a sent");
}

/// `finish_reason` alone is a finished answer: several providers never send
/// `[DONE]`.
#[test]
fn a_finish_reason_marks_the_answer_complete() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#);
    let chunks = acc.finish().expect("finish_reason ends the answer");
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(text, "done");
}

/// `[DONE]` alone is a finished answer too.
#[test]
fn done_marks_the_answer_complete() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"choices":[{"delta":{"content":"done"}}]}"#);
    acc.push_line("data: [DONE]");
    assert!(acc.finish().is_ok());
}

/// An empty stream is NOT a failure: failing it would re-request (and
/// re-bill) a request that simply had no content.
#[test]
fn an_empty_stream_is_not_failed() {
    let mut acc = SseAccumulator::default();
    acc.push_line("data: {}");
    let chunks = acc
        .finish()
        .expect("an empty answer is a legitimate result");
    assert!(chunks.is_empty());
}

// ---- v3.0.6 P1: broken tool arguments are an error, not `{}` ----------

/// The reported bug: a truncated argument payload became `{}`, so the tool
/// ran with arguments the model never sent (for `delete_file` that is a
/// nameless delete: benign; for `run_shell` it is not even a command).
#[test]
fn a_streaming_tool_call_with_broken_arguments_is_an_error() {
    let mut acc = SseAccumulator::default();
    acc.push_line(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"run_shell","arguments":"{\"command\":\"cargo te"}}]}}]}"#,
    );
    acc.push_line("data: [DONE]");
    let failure = acc.finish().expect_err("broken arguments must not execute");
    assert!(failure.message.contains("run_shell"), "{}", failure.message);
    assert!(
        failure.message.contains("NOT executed"),
        "the message must say the call did not run: {}",
        failure.message
    );
}

/// The non-streaming path uses the same rule, and its caller turns it into
/// a request error instead of calling the tool.
#[test]
fn a_non_streaming_tool_call_with_broken_arguments_is_an_error() {
    let call = WireToolCall {
        id: "c1".into(),
        function: WireToolCallFunction {
            name: "write_file".into(),
            arguments: "{\"path\":".into(),
        },
    };
    let err = parse_tool_call(call).expect_err("broken arguments must not execute");
    assert!(err.contains("write_file"), "{err}");
}

/// Arguments wrapped in a markdown fence still parse: the fix is about
/// UNPARSABLE payloads, not about rejecting a tolerant shape.
#[test]
fn tolerant_argument_shapes_still_parse() {
    let call = WireToolCall {
        id: "c1".into(),
        function: WireToolCallFunction {
            name: "run_shell".into(),
            arguments: "```json\n{\"command\":\"ls\"}\n```".into(),
        },
    };
    let parsed = parse_tool_call(call).expect("fenced JSON still parses");
    assert_eq!(parsed.arguments["command"], "ls");
}

#[test]
fn a_degraded_live_answer_keeps_a_length_finish_reason() {
    let _g = crate::process_registry::tests_guard();
    crate::process_registry::reset_cancel();
    let body = r#"{"choices":[{"message":{"role":"assistant","content":"half an answer"},"finish_reason":"length"}]}"#.to_string();
    let (port, _rx) = mock_http_server(vec![body.clone(), body]);
    let p = review_provider(port);
    let mut chunks: Vec<crate::provider::StreamChunk> = Vec::new();
    {
        let mut on_chunk = |c: &crate::provider::StreamChunk| chunks.push(c.clone());
        p.chat_stream_live(review_request(), &mut on_chunk)
            .expect("the non-SSE fallback must not fail the turn");
    }
    assert!(
        chunks
            .iter()
            .any(|c| c.finish_reason.as_deref() == Some("length")),
        "the degraded live answer must carry finish_reason=length; got {:?}",
        chunks
            .iter()
            .map(|c| (&c.text, &c.finish_reason))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_non_sse_stream_fallback_keeps_a_length_finish_reason() {
    let _g = crate::process_registry::tests_guard();
    crate::process_registry::reset_cancel();
    let body = r#"{"choices":[{"message":{"role":"assistant","content":"half an answer"},"finish_reason":"length"}]}"#.to_string();
    let (port, _rx) = mock_http_server(vec![body.clone(), body]);
    let p = review_provider(port);
    let chunks = p
        .chat_stream(review_request())
        .expect("the non-SSE stream fallback must return chunks");
    let text: String = chunks.iter().map(|c| c.text.clone()).collect();
    assert_eq!(
        text, "half an answer",
        "the fallback text must still arrive"
    );
    assert!(
        chunks
            .iter()
            .any(|c| c.finish_reason.as_deref() == Some("length")),
        "the fallback must carry finish_reason=length; got {:?}",
        chunks
            .iter()
            .map(|c| (&c.text, &c.finish_reason))
            .collect::<Vec<_>>()
    );
}


#[test]
fn core_wire_tools_serialize_full_four_element_description_and_compact_schema() {
    let reg = crate::tool::ToolRegistry::new();
    crate::tools::register_builtins(&reg);
    let tools: Vec<ToolSpec> = crate::agent::CORE_WIRE_TOOLS
        .iter()
        .map(|n| reg.spec(n).unwrap())
        .collect();
    let req = ChatRequest {
        model: "stub".into(),
        messages: vec![crate::provider::ChatMessage::user("hi")],
        tools,
        max_tokens: None,
        temperature: None,
        reasoning: false,
        reasoning_effort: None,
        vision: Vec::new(),
    };
    let (_, wire) = build_wire_request(&req, "http://127.0.0.1:9/v1", false, "");
    assert_eq!(wire.tools.len(), crate::agent::CORE_WIRE_TOOLS.len());
    for w in &wire.tools {
        let spec = reg.spec(&w.function.name).unwrap();
        assert_eq!(w.function.description, crate::tool_docs::wire_summary(&spec.name, &spec.description));
        assert_eq!(w.function.description, spec.description.trim());
        assert_eq!(w.function.parameters, crate::tool_docs::compact_schema(&spec.parameters));
    }
}

/// v5.3.1: a stream open that fails at the transport layer is retried ONCE
/// before degrading to chat(). The first connection is accepted and closed
/// without a response (the weak-network failure seen as "stream open timed
/// out"); the second serves SSE. The turn must keep its streaming path and
/// the server must see exactly two attempts.
#[test]
fn stream_open_retries_once_on_transport_failure_then_streams() {
    let _serial = crate::process_registry::tests_guard();
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let attempts = Arc::new(AtomicUsize::new(0));
    let a2 = attempts.clone();
    let srv = std::thread::spawn(move || {
        for i in 0..2 {
            let Ok((mut sock, _)) = listener.accept() else { return };
            a2.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let mut got: Vec<u8> = Vec::new();
            loop {
                let n = match sock.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            if i == 0 {
                // Drop without a response: a transport failure at open.
                drop(sock);
                continue;
            }
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ = sock.write_all(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\n",
            );
            let _ = sock.write_all(b"data: [DONE]\n\n");
        }
    });

    crate::process_registry::reset_cancel();
    let provider = review_provider(port);
    let mut seen = String::new();
    let res = provider.chat_stream_live(review_request(), &mut |chunk| {
        seen.push_str(&chunk.text);
    });
    // A bounded join: if the retry regressed, the test must FAIL here with the
    // provider error, not hang forever on a server thread that is still
    // waiting in accept() for the second connection that never came.
    let joined = {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = srv.join();
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).is_ok()
    };
    assert!(
        res.is_ok() && joined,
        "second attempt must succeed (server thread joined={joined}): {res:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "exactly one retry after the failed open");
    assert!(seen.contains("recovered"), "streamed text lost: {seen:?}");
}
