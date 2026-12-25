//! v3.0.6 transport edges (MCP-002, MCP-004, MCP-005, MCP-007).
//!
//! These live outside the crate so the same file can be run against the
//! pre-fix sources: every assertion below failed before the fix and passes
//! after it, which is the evidence the audit asks for.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use close_mcp::client::McpClient;
use close_mcp::session::{McpSession, ServerTimeouts};
use close_mcp::transport::{Transport, TransportError};
use serde_json::{json, Value};

/// A transport whose server side is driven by the test.
struct Script {
    out: Receiver<String>,
    sent: Sender<String>,
    /// (1-based write number, reason) for one write that must fail.
    fail_at: Option<(usize, String)>,
    writes: usize,
}

impl Script {
    /// Returns the transport, the sender that plays the server, and the
    /// receiver that sees what the client wrote.
    fn pair(fail_at: Option<(usize, String)>) -> (Self, Sender<String>, Receiver<String>) {
        let (to_client, from_server) = channel();
        let (to_server, from_client) = channel();
        (Self { out: from_server, sent: to_server, fail_at, writes: 0 }, to_client, from_client)
    }
}

impl Transport for Script {
    fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
        self.writes += 1;
        if let Some((at, reason)) = &self.fail_at {
            if self.writes == *at {
                return Err(anyhow::anyhow!("{reason}"));
            }
        }
        let _ = self.sent.send(line.to_string());
        Ok(())
    }

    fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
        self.recv_line_timeout(Duration::from_secs(5))
    }

    fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
        match self.out.recv_timeout(timeout) {
            Ok(line) => Ok(Some(line)),
            Err(RecvTimeoutError::Timeout) => Err(TransportError::timeout(timeout).into()),
            Err(RecvTimeoutError::Disconnected) => Ok(None),
        }
    }
}

fn id_of(frame: &str) -> i64 {
    serde_json::from_str::<Value>(frame).expect("a frame")["id"].as_i64().expect("an id")
}

fn timeouts() -> ServerTimeouts {
    ServerTimeouts { handshake: Duration::from_secs(2), request: Duration::from_secs(2) }
}

/// MCP-002: a server-initiated request is answered instead of dropped.
#[test]
fn a_server_request_is_answered() {
    let (script, server, from_client) = Script::pair(None);
    let session = McpSession::new(Box::new(script), "t", timeouts()).expect("session");
    let (answer_tx, answer_rx) = channel::<String>();
    std::thread::spawn(move || {
        let request = from_client.recv().expect("the request must arrive");
        let id = id_of(&request);
        server.send(r#"{"jsonrpc":"2.0","id":900,"method":"ping"}"#.into()).ok();
        server.send(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":true}}}}"#)).ok();
        if let Ok(reply) = from_client.recv_timeout(Duration::from_secs(2)) {
            let _ = answer_tx.send(reply);
        }
    });
    let value = session.request("tools/list", None, Duration::from_secs(2)).expect("our own reply still arrives");
    assert_eq!(value["ok"], json!(true));
    let answer = answer_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the ping must be answered (MCP-002) - the pre-fix client dropped it");
    let reply: Value = serde_json::from_str(&answer).expect("a JSON-RPC frame");
    assert_eq!(reply["id"], json!(900), "{reply}");
    assert!(reply.get("result").is_some(), "ping is answered with an empty result: {reply}");
}

/// MCP-004: one failed write fails one request, not the whole server.
#[test]
fn one_failed_write_does_not_kill_the_server() {
    let (script, server, from_client) = Script::pair(Some((1, "the pipe hiccuped".to_string())));
    let session = McpSession::new(Box::new(script), "flaky", timeouts()).expect("session");
    let err = session.request("tools/list", None, Duration::from_secs(2)).expect_err("the failed write must fail its request").to_string();
    assert!(err.contains("hiccuped"), "{err}");
    assert!(
        !session.is_closed(),
        "one failed write is not a dead server (MCP-004): {:?}",
        session.closed_reason()
    );
    std::thread::spawn(move || {
        let frame = from_client.recv().expect("the next request must arrive");
        let id = id_of(&frame);
        server.send(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":1}}}}"#)).ok();
    });
    let second = session.request("tools/list", None, Duration::from_secs(2)).expect("the session still works");
    assert_eq!(second["ok"], json!(1));
}

/// MCP-005: an expired streamable-HTTP session is re-established once for a
/// replay-safe request (`tools/list`), which is retried on the fresh session.
#[test]
fn an_expired_session_is_reestablished() {
    let expired = close_mcp::transport::SESSION_EXPIRED_MARKER;
    let (script, server, from_client) = Script::pair(Some((
        3,
        format!("mcp: the streamable HTTP {expired} (HTTP 404), so the client must initialize again"),
    )));
    let mut client = McpClient::with_timeouts(Box::new(script), "expiring", timeouts());
    std::thread::spawn(move || {
        let mut initializes = 0usize;
        while let Ok(frame) = from_client.recv_timeout(Duration::from_secs(3)) {
            let value: Value = match serde_json::from_str(&frame) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let method = value.get("method").and_then(Value::as_str).unwrap_or("");
            if method == "initialize" {
                initializes += 1;
            }
            let Some(id) = value.get("id").and_then(Value::as_i64) else { continue };
            let result = if method == "initialize" {
                json!({ "protocolVersion": close_mcp::protocol::PROTOCOL_VERSION })
            } else {
                json!({ "tools": [] })
            };
            let _ = server.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
            let _ = initializes;
        }
    });
    client.initialize().expect("the first handshake");
    let tools = client.list_tools().expect("tools/list is retried on a fresh session (MCP-005)");
    assert!(tools.is_empty());
}

/// MCP-009 (parity with SSE): tools/call must NOT be replayed after a session
/// expires — a side-effecting call may already have executed. The client
/// re-initializes and returns an error telling the caller to retry.
#[test]
fn an_expired_session_does_not_replay_tools_call() {
    let expired = close_mcp::transport::SESSION_EXPIRED_MARKER;
    let (script, server, from_client) = Script::pair(Some((
        3,
        format!("mcp: the streamable HTTP {expired} (HTTP 404), so the client must initialize again"),
    )));
    let mut client = McpClient::with_timeouts(Box::new(script), "expiring", timeouts());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_server = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        while let Ok(frame) = from_client.recv_timeout(Duration::from_secs(3)) {
            let value: Value = match serde_json::from_str(&frame) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let method = value.get("method").and_then(Value::as_str).unwrap_or("").to_string();
            seen_server.lock().unwrap().push(method.clone());
            let Some(id) = value.get("id").and_then(Value::as_i64) else { continue };
            let result = if method == "initialize" {
                json!({ "protocolVersion": close_mcp::protocol::PROTOCOL_VERSION })
            } else {
                json!({ "content": [], "isError": false })
            };
            let _ = server.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
        }
    });
    client.initialize().expect("the first handshake");
    let err = client
        .call_tool("write", json!({}))
        .expect_err("tools/call must not be replayed automatically")
        .to_string();
    assert!(err.contains("not replayed"), "{err}");
    // Give any (wrongly) replayed frame a moment to arrive before inspecting.
    std::thread::sleep(Duration::from_millis(100));
    let methods = seen.lock().unwrap().clone();
    assert_eq!(
        methods.iter().filter(|m| m.as_str() == "tools/call").count(),
        0,
        "a side-effecting tools/call must never reach the server twice: {methods:?}"
    );
    assert_eq!(
        methods.iter().filter(|m| m.as_str() == "initialize").count(),
        2,
        "the session is re-initialized exactly once: {methods:?}"
    );
}

/// MCP-007: a child that closed stdout but is still alive must not park the
/// exit observer (nor the kill behind it).
#[cfg(unix)]
#[test]
fn a_live_child_that_closed_stdout_does_not_block_the_observer() {
    let transport = close_mcp::client::StdioTransport::spawn(
        "sh",
        &["-c".to_string(), "exec 1>&-; sleep 30".to_string()],
        &[],
    )
    .expect("spawn sh");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let described = transport.exit_description();
        let _ = tx.send((described, started.elapsed()));
    });
    let (described, waited) = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("exit observation must not hang on a live child (MCP-007)");
    assert!(waited < Duration::from_secs(1), "the observer waited {waited:?}");
    assert!(
        described.contains("still running") || described.contains("closed its stdout"),
        "{described}"
    );
}
