//! v3.1 P1 (D3): a hanging streamable-HTTP POST is bounded by the request
//! deadline (not 300 s), and the timeout error tells the truth about requests
//! already in flight on the same server.

use std::io::Read;
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use close_mcp::client::{McpClient, StreamableHttpTransport};
use close_mcp::session::{McpSession, ServerTimeouts};
use close_mcp::transport::{Transport, TransportError};

struct Mute {
    out: Receiver<String>,
    _sent: Sender<String>,
}

impl Transport for Mute {
    fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
        let _ = line;
        Ok(())
    }
    fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
        match self.out.recv_timeout(timeout) {
            Ok(_) => Ok(Some("{}".to_string())),
            Err(RecvTimeoutError::Timeout) => Err(TransportError::timeout(timeout).into()),
            Err(RecvTimeoutError::Disconnected) => Ok(None),
        }
    }
}

#[test]
fn timeout_message_does_not_claim_same_server_requests_are_unaffected() {
    let (_tx, rx) = channel::<String>();
    let (to_server, from_client) = channel::<String>();
    let session = McpSession::new(
        Box::new(Mute { out: rx, _sent: to_server }),
        "slow",
        ServerTimeouts::from_millis(120),
    )
    .expect("session");
    let err = session
        .request("tools/list", None, Duration::from_millis(120))
        .expect_err("no reply must time out")
        .to_string();
    let _ = from_client;
    assert!(
        !err.contains("other servers and requests are unaffected"),
        "the old message falsely promised same-server isolation: {err}"
    );
    assert!(err.contains("other servers are unaffected"), "{err}");
    assert!(
        err.contains("this server") && (err.contains("share") || err.contains("may also")),
        "the message must say requests in flight on this server can also time out: {err}"
    );
}

#[test]
fn hanging_post_is_bounded_by_the_request_deadline_and_does_not_park_drop() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            std::thread::sleep(Duration::from_secs(6));
        }
    });
    let transport = StreamableHttpTransport::connect(&format!("http://{addr}/mcp")).expect("connect");
    let timeouts = ServerTimeouts {
        handshake: Duration::from_millis(250),
        request: Duration::from_millis(250),
    };
    let mut client = McpClient::with_timeouts(Box::new(transport), "hang", timeouts);
    let started = Instant::now();
    let err = client.initialize().expect_err("a server that never answers must fail").to_string();
    let waited = started.elapsed();
    assert!(waited < Duration::from_secs(2), "the caller timed out after {waited:?}: {err}");

    // The dispatcher owns the transport; if its POST is still parked on the old
    // 300 s timeout, Drop blocks for its full 2 s join budget before detaching.
    let drop_started = Instant::now();
    drop(client);
    let drop_took = drop_started.elapsed();
    assert!(
        drop_took < Duration::from_millis(1200),
        "closing the session waited {drop_took:?} on a dispatcher parked in POST; POST timeout must match the request deadline"
    );
}
