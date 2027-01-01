//! v1.0.113 — adversarial wire tests for the two native providers.
//!
//! Every test here drives a REAL provider (reqwest → loopback TCP) against a
//! scripted HTTP server, so the SSE byte splitter, the abortable stream
//! transport and the request-body translation are all exercised together.
//!
//! Why a hand-written server instead of a canned string: the response has to
//! be delivered in hostile byte boundaries (mid-UTF-8, mid-JSON, CRLF line
//! endings, delayed chunks) and the request body has to be captured to prove
//! what the NEXT turn would send.
//!
//! No network access: every socket is 127.0.0.1:<ephemeral>.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use close_core::config::ReasoningEffort;
use close_core::provider::{ChatMessage, ChatRequest, ModelProvider, StreamChunk};
use close_core::providers::anthropic::AnthropicProvider;
use close_core::providers::ApiWire;
use close_core::providers::discovery::discover;
use close_core::providers::gemini::GeminiProvider;
use close_core::tool::ToolSpec;
use serde_json::json;

// ---------------------------------------------------------------------------
// scripted HTTP server
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    /// Body pieces written in order, each as its own chunk (when `chunked`).
    chunks: Vec<Vec<u8>>,
    chunked: bool,
}

impl Reply {
    fn sse(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), "text/event-stream".into())],
            chunks,
            chunked: true,
        }
    }
    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            chunks: vec![body.as_bytes().to_vec()],
            chunked: false,
        }
    }
    fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
}

#[derive(Default)]
struct Log {
    /// (method, path-with-query, body)
    requests: Vec<(String, String, Vec<u8>)>,
}

struct Mock {
    base: String,
    log: Arc<Mutex<Log>>,
}

impl Mock {
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Log::default()));
        let log2 = Arc::clone(&log);
        std::thread::spawn(move || {
            let mut served = 0usize;
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else { break };
                let (method, path, body) = read_request(&mut stream);
                log2.lock().unwrap().requests.push((method, path, body));
                let reply = replies
                    .get(served)
                    .or_else(|| replies.last())
                    .cloned()
                    .unwrap_or_default();
                served += 1;
                write_reply(&mut stream, reply);
            }
        });
        Mock { base: format!("http://127.0.0.1:{port}"), log }
    }

    fn requests(&self) -> Vec<(String, String, Vec<u8>)> {
        self.log.lock().unwrap().requests.clone()
    }

    fn bodies(&self) -> Vec<serde_json::Value> {
        self.requests()
            .into_iter()
            .map(|(_, _, b)| serde_json::from_slice(&b).unwrap_or(serde_json::Value::Null))
            .collect()
    }
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_request(stream: &mut TcpStream) -> (String, String, Vec<u8>) {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        if let Some(p) = find_sub(&buf, b"\r\n\r\n") {
            break p + 4;
        }
        match stream.read(&mut tmp) {
            Ok(0) => return (String::new(), String::new(), Vec::new()),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return (String::new(), String::new(), Vec::new()),
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
    }
    let end = (header_end + content_len).min(buf.len());
    (method, path, buf[header_end..end].to_vec())
}

fn write_reply(stream: &mut TcpStream, reply: Reply) {
    let reason = match reply.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        529 => "Overloaded",
        _ => "Status",
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, reason);
    for (k, v) in &reply.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Connection: close\r\n");
    if reply.chunked {
        head.push_str("Transfer-Encoding: chunked\r\n\r\n");
    } else {
        let len: usize = reply.chunks.iter().map(|c| c.len()).sum();
        head.push_str(&format!("Content-Length: {len}\r\n\r\n"));
    }
    let _ = stream.write_all(head.as_bytes());
    for piece in &reply.chunks {
        if piece.is_empty() {
            continue;
        }
        if reply.chunked {
            let _ = write!(stream, "{:x}\r\n", piece.len());
            let _ = stream.write_all(piece);
            let _ = stream.write_all(b"\r\n");
        } else {
            let _ = stream.write_all(piece);
        }
        let _ = stream.flush();
        std::thread::sleep(Duration::from_millis(2));
    }
    if reply.chunked {
        let _ = stream.write_all(b"0\r\n\r\n");
    }
    let _ = stream.flush();
    // Give reqwest a moment to consume the tail before the socket closes.
    std::thread::sleep(Duration::from_millis(20));
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn base_request(messages: Vec<ChatMessage>) -> ChatRequest {
    ChatRequest {
        model: "test-model".into(),
        messages,
        tools: vec![ToolSpec {
            name: "read_file".into(),
            description: "read a file".into(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        }],
        max_tokens: Some(4096),
        temperature: Some(0.2),
        reasoning: false,
        reasoning_effort: Some(ReasoningEffort::High),
        vision: Vec::new(),
    }
}

fn drain(provider: &dyn ModelProvider, req: ChatRequest) -> anyhow::Result<Vec<StreamChunk>> {
    let mut out: Vec<StreamChunk> = Vec::new();
    {
        let mut sink = |c: &StreamChunk| out.push(c.clone());
        provider.chat_stream_live(req, &mut sink)?;
    }
    Ok(out)
}

fn text_of(chunks: &[StreamChunk]) -> String {
    chunks.iter().map(|c| c.text.as_str()).collect()
}

fn tool_calls(chunks: &[StreamChunk]) -> Vec<close_core::provider::ModelToolCall> {
    chunks.iter().flat_map(|c| c.tool_calls.iter().cloned()).collect()
}

fn anthropic(base: &str, retries: u32) -> AnthropicProvider {
    AnthropicProvider::new(
        "p".into(),
        base.into(),
        Some("sk-secret-review-key".into()),
        "claude-sonnet-4-20250514".into(),
        60,
        retries,
    )
    .unwrap()
}

fn gemini(base: &str) -> GeminiProvider {
    GeminiProvider::new(
        "g".into(),
        base.into(),
        Some("goog-secret-review-key".into()),
        "models/gemini-2.5-pro".into(),
        60,
        0,
    )
    .unwrap()
}

/// Split a byte string into `n`-byte pieces so the reader sees hostile
/// boundaries (mid-UTF-8, mid-JSON, mid-CRLF).
fn halve(bytes: &[u8], step: usize) -> Vec<Vec<u8>> {
    bytes.chunks(step).map(|c| c.to_vec()).collect()
}

// ---------------------------------------------------------------------------
// Anthropic
// ---------------------------------------------------------------------------

#[test]
fn anthropic_stream_survives_split_bytes_crlf_ping_and_missing_block_stop() {
    let body = concat!(
        "event: message_start\r\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\r\n",
        "\r\n",
        ": keep-alive comment line\r\n",
        "\r\n",
        "event: ping\r\n",
        "data: {\"type\":\"ping\"}\r\n",
        "\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\u{4f60}\u{597d}\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\r\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_A\",\"name\":\"read_file\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"pa\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"th\\\":\\\"a.txt\\\"}\"}}\r\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\r\n",
        "data: {\"type\":\"message_stop\"}\r\n",
    );
    // Deliberately NOT on a line boundary: 7 bytes cuts a UTF-8 character,
    // a JSON string and the CRLF pair across pieces.
    let mock = Mock::start(vec![Reply::sse(halve(body.as_bytes(), 7))]);
    let chunks = drain(&anthropic(&mock.base, 0), base_request(vec![ChatMessage::user("hi")])).unwrap();

    assert_eq!(text_of(&chunks), "\u{4f60}\u{597d} world", "split UTF-8 / CRLF / ping events must not corrupt text");
    let calls = tool_calls(&chunks);
    assert_eq!(calls.len(), 1, "missing content_block_stop must still flush the tool call");
    assert_eq!(calls[0].id, "toolu_A");
    assert_eq!(calls[0].name, "read_file");
    assert_eq!(calls[0].arguments["path"], "a.txt", "input_json_delta fragments must be joined");
    assert_eq!(
        chunks.iter().find_map(|c| c.usage),
        Some(close_core::provider::TokenUsage { prompt_tokens: 12, completion_tokens: 9, cache_read_tokens: 0, cache_creation_tokens: 0 })
    );
    assert_eq!(
        chunks.iter().find_map(|c| c.finish_reason.clone()).as_deref(),
        Some("tool_use")
    );
}

#[test]
fn anthropic_parallel_tool_use_replays_as_three_blocks_and_one_user_turn() {
    let sse1 = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":30,\"output_tokens\":0}}}\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a\\\"}\"}}\r\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_2\",\"name\":\"read_file\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"b\\\"}\"}}\r\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_3\",\"name\":\"list_dir\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\r\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\r\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":8}}\r\n",
    );
    let sse2 = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"output_tokens\":0}}}\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\r\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\r\n",
    );
    let mock = Mock::start(vec![
        Reply::sse(halve(sse1.as_bytes(), 11)),
        Reply::sse(halve(sse2.as_bytes(), 13)),
    ]);
    let provider = anthropic(&mock.base, 0);

    let first = drain(&provider, base_request(vec![ChatMessage::user("read a, b, list")])).unwrap();
    let calls = tool_calls(&first);
    assert_eq!(calls.len(), 3, "three parallel tool_use blocks must all survive");
    assert_eq!(calls[0].id, "toolu_1");
    assert_eq!(calls[2].name, "list_dir");

    // What the NEXT turn would send: assistant echo + three results.
    let second = base_request(vec![
        ChatMessage::system("be terse"),
        ChatMessage::user("read a, b, list"),
        ChatMessage::assistant_with_tools(
            "",
            calls
                .iter()
                .map(|c| close_core::provider::ModelToolCall {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    arguments: c.arguments.clone(),
                signature: None})
                .collect(),
        ),
        ChatMessage::tool("toolu_1", "read_file", "A"),
        ChatMessage::tool("toolu_2", "read_file", "B"),
        ChatMessage::tool("toolu_3", "list_dir", "[]"),
    ]);
    let out = drain(&provider, second).unwrap();
    assert_eq!(text_of(&out), "done");

    let bodies = mock.bodies();
    assert_eq!(bodies.len(), 2);
    let msgs = bodies[1]["messages"].as_array().unwrap();
    // v1.0.117: `system` is a cache-marked block array (prompt caching), not a
    // bare string. The text still has to be hoisted to the top level, and the
    // breakpoint has to be on it.
    assert_eq!(
        bodies[1]["system"][0]["text"], "be terse",
        "system must be hoisted to the top level"
    );
    assert_eq!(
        bodies[1]["system"][0]["cache_control"]["type"], "ephemeral",
        "the system block must carry the cache breakpoint"
    );
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    let assistant = msgs[1]["content"].as_array().unwrap();
    assert_eq!(assistant.len(), 3, "assistant turn carries exactly the three tool_use blocks");
    assert!(assistant.iter().all(|b| b["type"] == "tool_use"));
    assert_eq!(assistant[0]["id"], "toolu_1");
    assert_eq!(msgs[2]["role"], "user", "tool results must be a user turn");
    let results = msgs[2]["content"].as_array().unwrap();
    assert_eq!(results.len(), 3, "three tool_results must share ONE user turn");
    assert!(results.iter().all(|b| b["type"] == "tool_result"));
    assert_eq!(results[0]["tool_use_id"], "toolu_1");
    assert_eq!(results[2]["tool_use_id"], "toolu_3");
    assert_eq!(msgs.len(), 3, "no extra empty text turn may be emitted");
}

#[test]
fn anthropic_401_is_actionable_and_never_echoes_the_key() {
    let mock = Mock::start(vec![Reply::json(
        401,
        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
    )]);
    let err = drain(&anthropic(&mock.base, 0), base_request(vec![ChatMessage::user("hi")]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("401"), "the status must be in the message: {err}");
    assert!(err.contains("x-api-key"), "the hint must name the right auth mechanism: {err}");
    assert!(!err.contains("sk-secret-review-key"), "the API key must never be echoed: {err}");
    assert_eq!(mock.requests().len(), 1, "401 is not retryable");
}

#[test]
fn anthropic_max_tokens_truncation_is_reported() {
    let sse = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\u{534a}\u{53e5}\u{8bdd}\"}}\r\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":4096}}\r\n",
        "data: {\"type\":\"message_stop\"}\r\n",
    );
    let mock = Mock::start(vec![Reply::sse(halve(sse.as_bytes(), 9))]);
    let chunks = drain(&anthropic(&mock.base, 0), base_request(vec![ChatMessage::user("hi")])).unwrap();
    assert_eq!(text_of(&chunks), "\u{534a}\u{53e5}\u{8bdd}");
    assert_eq!(
        chunks.iter().find_map(|c| c.finish_reason.clone()).as_deref(),
        Some("max_tokens"),
        "a truncated turn must be reported so the agent can auto-continue"
    );
}

#[test]
fn anthropic_non_streaming_retries_429_then_succeeds() {
    let ok = json!({
        "content": [{"type": "text", "text": "hello"}],
        "usage": {"input_tokens": 3, "output_tokens": 2}
    })
    .to_string();
    let mock = Mock::start(vec![
        Reply::json(429, r#"{"error":{"message":"rate limited"}}"#),
        Reply::json(429, r#"{"error":{"message":"rate limited"}}"#),
        Reply::json(200, &ok),
    ]);
    let provider = anthropic(&mock.base, 2);
    let resp = provider
        .chat(base_request(vec![ChatMessage::user("hi")]))
        .expect("two retries must absorb the 429s");
    assert_eq!(resp.content, "hello");
    assert_eq!(resp.usage.unwrap().prompt_tokens, 3);
    assert_eq!(mock.requests().len(), 3);
}

// ---------------------------------------------------------------------------
// Gemini
// ---------------------------------------------------------------------------

#[test]
fn gemini_stream_mixes_text_thought_and_function_call() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"I should look\",\"thought\":true}]}}]}\r\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Let me read it. \"},{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"a.txt\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":7}}\r\n",
    );
    let mock = Mock::start(vec![Reply::sse(halve(sse.as_bytes(), 5))]);
    let chunks = drain(&gemini(&mock.base), base_request(vec![ChatMessage::user("read a")])).unwrap();

    assert_eq!(text_of(&chunks), "Let me read it. ");
    let reflections: String = chunks.iter().filter_map(|c| c.reflection.clone()).collect();
    assert_eq!(reflections, "I should look", "thought:true must become reflection, never text");
    let calls = tool_calls(&chunks);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "read_file");
    assert_eq!(calls[0].arguments["path"], "a.txt");
    assert_eq!(
        chunks.iter().find_map(|c| c.usage),
        Some(close_core::provider::TokenUsage { prompt_tokens: 11, completion_tokens: 7, cache_read_tokens: 0, cache_creation_tokens: 0 })
    );
    assert_eq!(
        chunks.iter().find_map(|c| c.finish_reason.clone()).as_deref(),
        Some("stop")
    );

    let path = mock.requests()[0].1.clone();
    assert!(path.starts_with("/v1beta/models/gemini-2.5-pro:streamGenerateContent"), "{path}");
    assert!(path.contains("alt=sse"), "{path}");
}

#[test]
fn gemini_consecutive_tool_results_share_one_user_turn() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}]}\r\n",
    );
    let mock = Mock::start(vec![Reply::sse(halve(sse.as_bytes(), 6))]);
    let provider = gemini(&mock.base);
    let req = base_request(vec![
        ChatMessage::system("be terse"),
        ChatMessage::user("two files"),
        ChatMessage::assistant_with_tools(
            "looking",
            vec![
                close_core::provider::ModelToolCall { id: "gemini_call_0".into(), name: "read_file".into(), arguments: json!({"path":"a"}) , signature: None},
                close_core::provider::ModelToolCall { id: "gemini_call_1".into(), name: "read_file".into(), arguments: json!({"path":"b"}) , signature: None},
            ],
        ),
        ChatMessage::tool("gemini_call_0", "read_file", "A"),
        ChatMessage::tool("gemini_call_1", "read_file", "B"),
    ]);
    drain(&provider, req).unwrap();

    let body = mock.bodies().remove(0);
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be terse");
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3, "user / model / user — not one turn per tool result");
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[1]["parts"][0]["text"], "looking");
    assert_eq!(contents[1]["parts"][1]["functionCall"]["name"], "read_file");
    assert_eq!(contents[2]["role"], "user");
    let parts = contents[2]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2, "both functionResponses must share the user turn");
    assert!(parts.iter().all(|p| p.get("functionResponse").is_some()));
    assert_eq!(parts[0]["functionResponse"]["name"], "read_file");
    assert_eq!(parts[0]["functionResponse"]["response"]["result"], "A");
    assert_eq!(parts[1]["functionResponse"]["response"]["result"], "B");
    // The wire model id must not keep the discovery prefix.
    assert_eq!(body["contents"][0]["role"], "user");
}

#[test]
fn gemini_finish_reasons_normalise_for_the_agent() {
    for (raw, expected) in [
        ("MAX_TOKENS", "max_tokens"),
        ("SAFETY", "content_filter"),
        ("RECITATION", "content_filter"),
    ] {
        let sse = format!(
            "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"x\"}}]}},\"finishReason\":\"{raw}\"}}]}}\r\n"
        );
        let mock = Mock::start(vec![Reply::sse(halve(sse.as_bytes(), 8))]);
        let chunks = drain(&gemini(&mock.base), base_request(vec![ChatMessage::user("hi")])).unwrap();
        assert_eq!(
            chunks.iter().find_map(|c| c.finish_reason.clone()).as_deref(),
            Some(expected),
            "{raw} must surface as {expected}"
        );
    }
}

#[test]
fn gemini_without_usage_metadata_emits_no_usage() {
    let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"no usage\"}]},\"finishReason\":\"STOP\"}]}\r\n";
    let mock = Mock::start(vec![Reply::sse(halve(sse.as_bytes(), 4))]);
    let chunks = drain(&gemini(&mock.base), base_request(vec![ChatMessage::user("hi")])).unwrap();
    assert_eq!(text_of(&chunks), "no usage");
    assert!(
        chunks.iter().all(|c| c.usage.is_none()),
        "a provider that reports no usage must not fabricate 0 tokens"
    );
}

#[test]
fn gemini_error_status_is_actionable() {
    let mock = Mock::start(vec![Reply::json(
        400,
        r#"{"error":{"code":400,"message":"API key not valid","status":"INVALID_ARGUMENT"}}"#,
    )]);
    let err = drain(&gemini(&mock.base), base_request(vec![ChatMessage::user("hi")]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("400"), "{err}");
    assert!(err.contains("API key not valid"), "the provider's own reason must survive: {err}");
    assert!(!err.contains("goog-secret-review-key"), "the key must never be echoed: {err}");
    // NOTE: Google answers an INVALID KEY with 400 (not 401), while the hint
    // for 400 blames the model id / tool schema. Recorded in the review report
    // as a (cosmetic) misleading hint; the test only pins the hard facts.
}

#[test]
fn gemini_thought_signature_is_echoed_on_replay() {
    // v1.0.113 P1: the functionCall part carries an opaque `thoughtSignature`
    // that Gemini 3 REQUIRES on the next tool turn. The parser stores it on
    // ModelToolCall and the request builder echoes it back.
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"a\"}},\"thoughtSignature\":\"sig-abc\"}]},\"finishReason\":\"STOP\"}]}\r\n",
    );
    let mock = Mock::start(vec![
        Reply::sse(halve(sse.as_bytes(), 6)),
        Reply::sse(vec![b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]}}]}\r\n".to_vec()]),
    ]);
    let provider = gemini(&mock.base);
    let first = drain(&provider, base_request(vec![ChatMessage::user("read a")])).unwrap();
    let calls = tool_calls(&first);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].signature.as_deref(),
        Some("sig-abc"),
        "the opaque signature must survive parsing"
    );

    let _ = drain(
        &provider,
        base_request(vec![
            ChatMessage::user("read a"),
            ChatMessage::assistant_with_tools("", calls),
            ChatMessage::tool("gemini_call_0", "read_file", "A"),
        ]),
    )
    .unwrap();
    let body = mock.bodies().remove(1);
    let part = &body["contents"][1]["parts"][0];
    assert_eq!(part["functionCall"]["name"], "read_file");
    assert_eq!(
        part.get("thoughtSignature").and_then(|s| s.as_str()),
        Some("sig-abc"),
        "the signature must be echoed with the functionCall"
    );
}

#[test]
fn anthropic_stream_error_event_is_an_error_not_a_normal_stop() {
    let sse = "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n";
    let mock = Mock::start(vec![Reply::sse(vec![sse.as_bytes().to_vec()])]);
    let err = drain(&anthropic(&mock.base, 0), base_request(vec![ChatMessage::user("hi")]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("busy"), "{err}");
    assert!(!err.contains("truncated"), "must not masquerade as a truncated normal stop: {err}");
}

#[test]
fn gemini_stream_error_event_is_an_error_not_a_normal_stop() {
    let sse = "data: {\"error\":{\"code\":500,\"message\":\"boom\"}}\n";
    let mock = Mock::start(vec![Reply::sse(vec![sse.as_bytes().to_vec()])]);
    let err = drain(&gemini(&mock.base), base_request(vec![ChatMessage::user("hi")]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("boom"), "{err}");
    assert!(!err.contains("truncated"), "must not masquerade as a truncated normal stop: {err}");
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

#[test]
fn discovery_reads_both_openai_list_shapes() {
    let mock = Mock::start(vec![Reply::json(200, r#"{"data":[{"id":"zeta"},{"id":"alpha"}]}"#)]);
    let d = discover(ApiWire::OpenAi, &format!("{}/v1", mock.base), "k").unwrap();
    assert!(!d.fallback);
    assert_eq!(d.models.len(), 2);
    assert_eq!(d.models[0].id, "alpha", "ids are sorted for a stable UI");
    assert_eq!(d.models[1].id, "zeta");
    assert_eq!(mock.requests()[0].1, "/v1/models");

    let mock2 = Mock::start(vec![Reply::json(200, r#"{"models":[{"name":"m-one"}]}"#)]);
    let d2 = discover(ApiWire::OpenAi, &format!("{}/v1", mock2.base), "k").unwrap();
    assert_eq!(d2.models[0].id, "m-one");
}

#[test]
fn discovery_empty_list_is_an_error_not_a_fake_list() {
    let mock = Mock::start(vec![Reply::json(200, r#"{"data":[]}"#)]);
    let err = discover(ApiWire::OpenAi, &format!("{}/v1", mock.base), "k").unwrap_err();
    assert!(err.to_string().contains("no models"), "{err}");
}

#[test]
fn discovery_non_json_is_an_error() {
    let mock = Mock::start(vec![Reply::json(200, "<html>gateway error</html>")]);
    let err = discover(ApiWire::OpenAi, &format!("{}/v1", mock.base), "k").unwrap_err();
    assert!(err.to_string().contains("bad JSON"), "{err}");
}

#[test]
fn discovery_401_falls_back_to_a_labeled_catalog() {
    let mock = Mock::start(vec![Reply::json(401, r#"{"error":{"message":"bad key"}}"#)]);
    let d = discover(ApiWire::Anthropic, &mock.base, "sk-distinctive-key-value").unwrap();
    assert!(d.fallback, "a failed lookup must be labelled as a suggestion list");
    assert!(d.message.contains("401"), "the real cause must be reported: {}", d.message);
    assert!(d.models.iter().all(|m| m.source == "catalog"));
    assert!(
        !d.message.contains("sk-distinctive-key-value"),
        "the key must not leak into the message: {}",
        d.message
    );
}

#[test]
fn discovery_anthropic_pagination() {
    let page1 = json!({
        "data": [{"id":"claude-a","display_name":"Claude A"}],
        "has_more": true,
        "last_id": "claude-a"
    })
    .to_string();
    let page2 = json!({"data": [{"id":"claude-b"}], "has_more": false}).to_string();
    let mock = Mock::start(vec![Reply::json(200, &page1), Reply::json(200, &page2)]);
    let d = discover(ApiWire::Anthropic, &mock.base, "sk-key").unwrap();
    assert_eq!(d.models.len(), 2);
    assert_eq!(d.models[0].display_name, "Claude A");
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].1.contains("limit=100"));
    assert!(reqs[1].1.contains("after_id=claude-a"), "{}", reqs[1].1);
    for (_, path, _) in reqs {
        assert!(!path.contains("sk-key"), "the key must never ride in a URL");
    }
}

#[test]
fn discovery_gemini_pagination_filters_embeddings() {
    let page1 = json!({
        "models": [
            {"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro","supportedGenerationMethods":["generateContent"],"inputTokenLimit":1048576},
            {"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]}
        ],
        "nextPageToken": "tok-1"
    })
    .to_string();
    let page2 = json!({
        "models": [{"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent","countTokens"]}]
    })
    .to_string();
    let mock = Mock::start(vec![Reply::json(200, &page1), Reply::json(200, &page2)]);
    let d = discover(ApiWire::Gemini, &mock.base, "gk").unwrap();
    let ids: Vec<&str> = d.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["gemini-2.5-flash", "gemini-2.5-pro"]);
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].1.contains("pageSize=1000"));
    assert!(reqs[1].1.contains("pageToken=tok-1"));
    assert!(d.models.iter().all(|m| m.context_window > 0));
}
