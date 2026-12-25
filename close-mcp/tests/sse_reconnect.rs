//! SSE transport: the `endpoint` event, a dropped stream that must be
//! reconnected, and the reconnection budget running out.
//!
//! The mock is a raw TCP server rather than an HTTP framework: the properties
//! under test are "the server closes the stream mid-session" and "the endpoint
//! moves", and a raw socket is the only way to control those exactly. Each GET
//! consumes one scripted [`Behavior`] — endpoint path, the frames to answer
//! successive POSTs with, and after how many POSTs to drop the connection.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use close_mcp::client::{SseTransport, Transport};
use close_mcp::transport::ReconnectPolicy;

const INIT_REPLY: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#;
const CALL_REPLY: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"ok"}],"isError":false}}"#;

/// What one accepted GET event stream does.
#[derive(Clone)]
struct Behavior {
    /// The `data:` of the `endpoint` event, exactly as the server sends it.
    endpoint: &'static str,
    /// Frames written to the stream, one per POST, in order.
    replies: Vec<&'static str>,
    /// Drop the stream once this many POSTs have been answered (0 = at once).
    close_after_posts: usize,
}

struct Shared {
    behaviors: Mutex<VecDeque<Behavior>>,
    /// Every POST the server received: (path with query, body).
    posts: Mutex<Vec<(String, String)>>,
    connects: AtomicUsize,
    /// Lets a POST handler nudge the stream that is waiting for it.
    poke: Mutex<Option<Sender<()>>>,
}

struct Mock {
    base: String,
    shared: Arc<Shared>,
}

impl Mock {
    fn new(behaviors: Vec<Behavior>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let shared = Arc::new(Shared {
            behaviors: Mutex::new(behaviors.into()),
            posts: Mutex::new(Vec::new()),
            connects: AtomicUsize::new(0),
            poke: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else { return };
                let shared = Arc::clone(&worker);
                std::thread::spawn(move || serve(stream, shared));
            }
        });
        Self { base: format!("http://{addr}"), shared }
    }

    fn url(&self) -> String {
        format!("{}/sse", self.base)
    }

    fn posts(&self) -> Vec<(String, String)> {
        self.shared.posts.lock().unwrap().clone()
    }

    fn connects(&self) -> usize {
        self.shared.connects.load(Ordering::SeqCst)
    }
}

fn serve(mut stream: TcpStream, shared: Arc<Shared>) {
    let Ok(read_side) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read_side);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();

    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let line = line.trim_end().to_string();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }

    if method == "POST" {
        let mut body = vec![0u8; length];
        let _ = reader.read_exact(&mut body);
        shared
            .posts
            .lock()
            .unwrap()
            .push((path, String::from_utf8_lossy(&body).to_string()));
        let _ = stream
            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = stream.flush();
        if let Some(poke) = shared.poke.lock().unwrap().as_ref() {
            let _ = poke.send(());
        }
        return;
    }

    // GET: this is the event stream.
    shared.connects.fetch_add(1, Ordering::SeqCst);
    let behavior = shared
        .behaviors
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or(Behavior {
            endpoint: "/messages?s=exhausted",
            replies: Vec::new(),
            close_after_posts: 0,
        });

    // Register the nudge channel BEFORE announcing the endpoint: the client POSTs
    // as soon as it has the endpoint, and a POST that found no channel would
    // never be answered.
    let poke = if behavior.close_after_posts > 0 {
        let (tx, rx) = channel();
        *shared.poke.lock().unwrap() = Some(tx);
        Some(rx)
    } else {
        None
    };

    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
    );
    let _ = write!(stream, "event: endpoint\ndata: {}\n\n", behavior.endpoint);
    let _ = stream.flush();

    let Some(poke) = poke else { return };
    let mut served = 0usize;
    while served < behavior.close_after_posts {
        if poke.recv_timeout(Duration::from_secs(5)).is_err() {
            return;
        }
        if let Some(reply) = behavior.replies.get(served) {
            let _ = write!(stream, "event: message\ndata: {}\n\n", reply);
            let _ = stream.flush();
        }
        served += 1;
    }
}

fn rpc(id: i64, method: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}"}}"#)
}

fn policy(max_attempts: u32) -> ReconnectPolicy {
    ReconnectPolicy {
        max_attempts,
        initial_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(100),
        connect_timeout: Duration::from_secs(5),
    }
}

#[test]
fn the_endpoint_event_becomes_an_absolute_post_url() {
    let mock = Mock::new(vec![Behavior {
        endpoint: "/messages?sessionId=abc",
        replies: Vec::new(),
        close_after_posts: 1,
    }]);
    let transport = SseTransport::connect_with_policy(&mock.url(), policy(2)).expect("connect");
    assert_eq!(
        transport.post_url(),
        Some(format!("{}/messages?sessionId=abc", mock.base)),
        "a relative endpoint must be resolved against the SSE origin"
    );
}

#[test]
fn a_dropped_stream_is_reconnected_and_the_new_endpoint_is_used() {
    let mock = Mock::new(vec![
        // First stream: answers initialize, then drops after the second POST.
        Behavior { endpoint: "/messages?s=1", replies: vec![INIT_REPLY], close_after_posts: 2 },
        // Second stream: a fresh session id, answers the next request.
        Behavior { endpoint: "/messages?s=2", replies: vec![CALL_REPLY], close_after_posts: 1 },
    ]);

    let mut transport = SseTransport::connect_with_policy(&mock.url(), policy(3)).expect("connect");
    assert!(transport.post_url().unwrap().ends_with("/messages?s=1"));

    transport.send_line(&rpc(1, "initialize")).unwrap();
    assert_eq!(transport.recv_line().unwrap().expect("initialize reply"), INIT_REPLY);

    // This second POST is the one that makes the server drop the stream.
    transport
        .send_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && !transport.post_url().as_deref().is_some_and(|u| u.ends_with("/messages?s=2"))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        transport.post_url().as_deref().is_some_and(|u| u.ends_with("/messages?s=2")),
        "the reader did not re-establish the stream: {:?}",
        transport.post_url()
    );

    transport.send_line(&rpc(2, "tools/call")).unwrap();
    assert_eq!(
        transport.recv_line().unwrap().expect("reply on the reconnected stream"),
        CALL_REPLY
    );

    let paths: Vec<String> = mock.posts().into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        paths,
        ["/messages?s=1", "/messages?s=1", "/messages?s=2"],
        "requests before the drop use the old endpoint, later ones the new one"
    );
}

#[test]
fn reconnection_gives_up_after_the_configured_number_of_attempts() {
    let dead = || Behavior { endpoint: "/messages?s=dead", replies: Vec::new(), close_after_posts: 0 };
    let mock = Mock::new(vec![dead(), dead(), dead()]);

    let mut transport = SseTransport::connect_with_policy(&mock.url(), policy(2)).expect("connect");
    let _ = transport.send_line(&rpc(1, "initialize"));

    let err = transport.recv_line().unwrap_err().to_string();
    assert!(err.contains("gave up after 2"), "the exhausted budget must be stated: {err}");
    assert_eq!(mock.connects(), 3, "the first connection plus two reconnection attempts");
}

#[test]
fn a_stream_that_ends_after_the_budget_reports_the_original_reason() {
    let dead = || Behavior { endpoint: "/messages?s=dead", replies: Vec::new(), close_after_posts: 0 };
    let mock = Mock::new(vec![dead()]);

    // max_attempts 0: the very first drop is final.
    let mut transport = SseTransport::connect_with_policy(&mock.url(), policy(0)).expect("connect");
    let err = transport.recv_line().unwrap_err().to_string();
    assert!(err.contains("event stream lost"), "{err}");
    assert!(err.contains("ended"), "the cause must survive: {err}");
    // A later read reports the same loss instead of waiting again.
    assert!(transport.recv_line().is_err());
}
