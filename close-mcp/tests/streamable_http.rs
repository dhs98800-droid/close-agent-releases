//! v1.0.125 (P2-3): Streamable HTTP transport.
//!
//! A real loopback HTTP server is used on purpose: the transport's job is to
//! speak the documented wire (one endpoint, `Accept: application/json,
//! text/event-stream`, `Mcp-Session-Id` echo, `MCP-Protocol-Version`), and a
//! mock transport would test nothing but itself.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use close_mcp::client::{McpClient, StreamableHttpTransport, Transport};

/// One scripted HTTP reply.
#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
    session: Option<String>,
}

impl Reply {
    fn json(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: body.to_string(),
            session: None,
        }
    }
    fn sse(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: body.to_string(),
            session: None,
        }
    }
    fn accepted() -> Self {
        Self {
            status: 202,
            content_type: "text/plain",
            body: String::new(),
            session: None,
        }
    }
    fn with_session(mut self, id: &str) -> Self {
        self.session = Some(id.to_string());
        self
    }
}

#[derive(Debug, Clone, Default)]
struct Seen {
    method: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Serve `replies` in order, one connection each, recording what arrived.
fn spawn_server(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            // Read headers.
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => return,
                }
            }
            let head_end = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(raw.len());
            let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
            let mut lines = head.lines();
            let method = lines
                .next()
                .and_then(|l| l.split_whitespace().next())
                .unwrap_or("")
                .to_string();
            let mut headers = Vec::new();
            let mut content_length = 0usize;
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    let k = k.trim().to_string();
                    let v = v.trim().to_string();
                    if k.eq_ignore_ascii_case("content-length") {
                        content_length = v.parse().unwrap_or(0);
                    }
                    headers.push((k, v));
                }
            }
            // Read the body.
            while raw.len() < head_end + content_length {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
            }
            let body = String::from_utf8_lossy(&raw[head_end..]).to_string();
            log.lock().unwrap().push(Seen { method, headers, body });

            let mut out = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                reply.status,
                if reply.status == 200 { "OK" } else { "Accepted" },
                reply.content_type,
                reply.body.len()
            );
            if let Some(sid) = &reply.session {
                out.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
            }
            out.push_str("\r\n");
            out.push_str(&reply.body);
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/mcp"), seen)
}

fn initialize_reply() -> Reply {
    Reply::json(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#)
        .with_session("sess-abc")
}

fn tools_reply() -> Reply {
    Reply::json(
        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","description":"d","inputSchema":{"type":"object"}}]}}"#,
    )
}

#[test]
fn handshake_over_plain_json_replies() {
    let (url, seen) = spawn_server(vec![
        initialize_reply(),
        Reply::accepted(), // notifications/initialized → 202, no body
        tools_reply(),
    ]);
    let transport = StreamableHttpTransport::connect(&url).unwrap();
    let mut client = McpClient::new(Box::new(transport), "modern");
    client.initialize().unwrap();
    let tools = client.list_tools().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "read");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "initialize + notification + tools/list");
    assert_eq!(seen[0].method, "POST", "every call is one POST to the endpoint");
    assert!(seen[0].body.contains("\"initialize\""), "{}", seen[0].body);
    assert!(
        seen[0].header("accept").unwrap_or("").contains("text/event-stream"),
        "the spec requires the client to accept both shapes"
    );
    // The session id comes back on initialize and must be echoed afterwards.
    assert!(
        seen[0].header("mcp-session-id").is_none(),
        "the first request has no session yet"
    );
    assert_eq!(seen[1].header("mcp-session-id"), Some("sess-abc"));
    assert_eq!(seen[2].header("mcp-session-id"), Some("sess-abc"));
    assert_eq!(seen[2].header("mcp-protocol-version"), Some("2025-06-18"));
}

#[test]
fn handshake_over_server_sent_events() {
    // The same exchange, but every reply is an SSE stream — which is what a
    // server that has to keep the connection open does.
    let sse = |body: &str| {
        Reply::sse(&format!("event: message\ndata: {body}\n\n"))
    };
    let (url, seen) = spawn_server(vec![
        sse(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#)
            .with_session("sse-1"),
        Reply::accepted(),
        sse(r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"e","inputSchema":{"type":"object"}}]}}"#),
    ]);
    let transport = StreamableHttpTransport::connect(&url).unwrap();
    let mut client = McpClient::new(Box::new(transport), "sse-style");
    client.initialize().unwrap();
    let tools = client.list_tools().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn an_http_error_is_reported_not_swallowed() {
    let (url, _seen) = spawn_server(vec![Reply {
        status: 500,
        content_type: "text/plain",
        body: "boom".into(),
        session: None,
    }]);
    let mut transport = StreamableHttpTransport::connect(&url).unwrap();
    let err = close_mcp::client::Transport::send_line(&mut transport, "{}")
        .unwrap_err()
        .to_string();
    assert!(err.contains("500"), "status must be visible: {err}");
    assert!(err.contains("boom"), "body must be visible: {err}");
}

#[test]
fn an_sse_reply_may_carry_a_progress_notification_before_the_result() {
    // Streamable HTTP lets a server upgrade a reply to a stream and emit progress
    // notifications on it. The notification has no id and must not be mistaken
    // for the answer.
    let body = format!(
        "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#
    );
    let (url, _seen) = spawn_server(vec![Reply::sse(&body), Reply::accepted()]);
    let transport = StreamableHttpTransport::connect(&url).unwrap();
    let mut client = McpClient::new(Box::new(transport), "streaming");
    client
        .initialize()
        .expect("the progress frame must not be taken for the initialize result");
    assert_eq!(client.negotiated_version(), Some("2025-06-18"));
}

#[test]
fn an_expired_session_is_reported_and_forgotten() {
    // A 404 for a request that carried `Mcp-Session-Id` means the server forgot
    // the session; that is a different failure from a plain 404 and must say so.
    let (url, seen) = spawn_server(vec![
        initialize_reply(),
        Reply {
            status: 404,
            content_type: "text/plain",
            body: "session gone".into(),
            session: None,
        },
    ]);
    let mut transport = StreamableHttpTransport::connect(&url).unwrap();
    transport
        .send_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .unwrap();
    transport.recv_line().unwrap().expect("initialize reply");
    assert_eq!(transport.session_id(), Some("sess-abc".to_string()));

    let err = transport
        .send_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
        .unwrap_err()
        .to_string();
    assert!(err.contains("session expired"), "{err}");
    assert!(err.contains("initialize again"), "the fix must be stated: {err}");
    assert_eq!(transport.session_id(), None, "the dead session id is forgotten");

    let seen = seen.lock().unwrap();
    assert_eq!(seen[1].header("mcp-session-id"), Some("sess-abc"), "the id was echoed");
}
