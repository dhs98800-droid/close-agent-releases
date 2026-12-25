//! v1.0.113 — does Stop actually tear down a live native-protocol stream?
//!
//! This lives in its own integration-test binary on purpose: it sets the
//! process-global cancel flag, which every provider polls. One test, one
//! process, no cross-test interference.
//!
//! The mock server writes ONE SSE delta, then holds the connection open for
//! 2.5 s. If Stop works, the client must return well before that AND close the
//! socket (proving local inference would be aborted, not merely ignored).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use close_core::config::ReasoningEffort;
use close_core::provider::{ChatMessage, ChatRequest, ModelProvider, StreamChunk};
use close_core::providers::anthropic::AnthropicProvider;
use close_core::tool::ToolSpec;
use serde_json::json;

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => return Vec::new(),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let len = head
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
    while buf.len() < header_end + len {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
    buf
}

#[test]
fn stop_aborts_a_live_anthropic_stream_and_closes_the_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer_closed = Arc::new(AtomicBool::new(false));
    let closed = Arc::clone(&peer_closed);

    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else { return };
        let _ = read_request(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        let first = b"data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\r\n";
        let _ = write!(stream, "{:x}\r\n", first.len());
        let _ = stream.write_all(first);
        let _ = stream.write_all(b"\r\n");
        let _ = stream.flush();

        // Hold the connection so a non-aborting client would sit here.
        std::thread::sleep(Duration::from_millis(2500));

        // A closed peer makes a read return 0 immediately.
        stream.set_read_timeout(Some(Duration::from_millis(300))).ok();
        let mut probe = [0u8; 32];
        match stream.read(&mut probe) {
            Ok(0) => closed.store(true, Ordering::SeqCst),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                closed.store(true, Ordering::SeqCst)
            }
            _ => {}
        }
    });

    let provider = AnthropicProvider::new(
        "p".into(),
        format!("http://127.0.0.1:{port}"),
        Some("sk-stop-test".into()),
        "claude-sonnet-4-20250514".into(),
        60,
        0,
    )
    .unwrap();
    let req = ChatRequest {
        model: "claude-sonnet-4-20250514".into(),
        messages: vec![ChatMessage::user("hi")],
        tools: vec![ToolSpec { name: "read_file".into(), description: "r".into(), parameters: json!({"type":"object","properties":{}}) }],
        max_tokens: Some(64),
        temperature: None,
        reasoning: false,
        reasoning_effort: Some(ReasoningEffort::High),
        vision: Vec::new(),
    };

    // Global Stop 400 ms in — the same flag the GUI's Stop button sets.
    let stopper = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(400));
        close_core::process_registry::request_cancel();
    });

    let mut out: Vec<StreamChunk> = Vec::new();
    let started = Instant::now();
    {
        let mut sink = |c: &StreamChunk| out.push(c.clone());
        provider.chat_stream_live(req, &mut sink).unwrap();
    }
    let elapsed = started.elapsed();
    stopper.join().unwrap();
    close_core::process_registry::reset_cancel();

    let text: String = out.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(text, "partial", "text received before Stop must survive");
    assert!(
        elapsed < Duration::from_millis(1500),
        "Stop must end the stream promptly, took {elapsed:?} (server holds 2500 ms)"
    );

    // The mock only probes the peer AFTER its 2.5 s hold, so give it that long.
    let deadline = Instant::now() + Duration::from_millis(3500);
    while Instant::now() < deadline && !peer_closed.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        peer_closed.load(Ordering::SeqCst),
        "the HTTP connection must be closed on Stop, otherwise local inference keeps running"
    );
}
