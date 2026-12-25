//! One MCP session per server: request/response pairing, pending-request
//! bookkeeping, and failure isolation.
//!
//! A transport is a dumb line pipe. Something has to decide which inbound line
//! answers which outbound request, keep track of what is still outstanding, and
//! — the part that matters — make sure nothing stays outstanding forever. That is
//! this module.
//!
//! # Shape
//!
//! A dispatcher thread owns the transport. Callers push a serialized frame into
//! an outbox and wait on their own one-shot channel; the dispatcher reads frames,
//! routes each response to the request that is waiting for its `id`, and drops
//! server notifications on the floor (they carry no `id`).
//!
//! # Nothing hangs
//!
//! Three separate bounds keep a dead or stuck server from parking a caller:
//!
//! * every request has its own deadline ([`ServerTimeouts::request`]), enforced
//!   by the waiting caller, not by the read loop;
//! * a read that returns nothing is just a tick — the loop keeps draining outbox
//!   work, so a slow server never blocks sending;
//! * when the pipe ends (child exited, stream closed, HTTP error) the dispatcher
//!   completes **every** pending request with that reason and marks the session
//!   closed, so later calls fail immediately and identically instead of hanging.
//!
//! # Isolation
//!
//! A session owns exactly one server. Its threads, its timeouts, its id counter
//! and its closed state are all private, so one server timing out or crashing has
//! no effect on any other: callers holding a different `McpSession` see nothing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::jsonrpc::{Request, Response, Wire};
use crate::transport::{is_timeout, Teardown, Transport};

/// Default deadline for the `initialize` exchange (server start-up included).
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default deadline for one request, including `tools/call`.
///
/// Generous on purpose: a tool may legitimately run for a couple of minutes. The
/// bound exists so a *stuck* server is reported rather than waited on forever,
/// not to express impatience.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the dispatcher wakes to check its outbox while a request is in
/// flight. Only paid while something is outstanding; an idle session blocks on
/// the outbox and does not poll at all.
const BUSY_POLL: Duration = Duration::from_millis(5);

/// How long `drop` waits for the dispatcher to finish before detaching it.
///
/// A transport may be blocked in a read whose own deadline is longer (an SSE
/// stream's idle timeout, for instance). Detaching after this bound keeps
/// closing a session from stalling the caller; the dispatcher exits on its own
/// when its read returns.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Per-server deadlines. Each server gets its own, so a slow one cannot borrow
/// another's budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerTimeouts {
    /// Deadline for the `initialize` exchange.
    pub handshake: Duration,
    /// Deadline for one ordinary request.
    pub request: Duration,
}

impl Default for ServerTimeouts {
    fn default() -> Self {
        Self { handshake: DEFAULT_HANDSHAKE_TIMEOUT, request: DEFAULT_REQUEST_TIMEOUT }
    }
}

impl ServerTimeouts {
    /// Use `ms` for both the handshake and ordinary requests.
    ///
    /// Configuring one number is what an operator actually wants
    /// (`"timeout_ms": 5000`); the handshake never needs to be the more generous
    /// of the two in practice, and a single value is easier to reason about.
    pub fn from_millis(ms: u64) -> Self {
        let timeout = Duration::from_millis(ms.max(1));
        Self { handshake: timeout, request: timeout }
    }
}

/// Work handed to the dispatcher thread.
enum Outbound {
    /// One serialized JSON-RPC message, plus the caller's deadline so the
    /// transport can bound a blocking send by the same budget.
    Frame { frame: String, timeout: Duration },
    /// The revision the session settled on; applied to the transport so later
    /// requests state it (`MCP-Protocol-Version`).
    Protocol(String),
    /// The client is closing the session.
    Shutdown,
}

/// Why a session stopped working, shared with the dispatcher.
type Closed = Arc<Mutex<Option<String>>>;
/// Requests waiting for a reply, keyed by JSON-RPC id.
type Pending = Arc<Mutex<HashMap<i64, Sender<anyhow::Result<Value>>>>>;

/// A live MCP connection to one server.
pub struct McpSession {
    name: String,
    timeouts: ServerTimeouts,
    outbox: Mutex<Sender<Outbound>>,
    pending: Pending,
    next_id: AtomicI64,
    closed: Closed,
    teardown: Option<Teardown>,
    dispatcher: Option<JoinHandle<()>>,
}

impl McpSession {
    /// Start a dispatcher over `transport`.
    ///
    /// Returns an error only when the dispatcher thread cannot be created; the
    /// transport's own connect failures surface as errors from
    /// [`McpSession::request`] with the transport's reason.
    pub fn new(
        transport: Box<dyn Transport>,
        server_name: impl Into<String>,
        timeouts: ServerTimeouts,
    ) -> anyhow::Result<Self> {
        let name = server_name.into();
        let teardown = transport.teardown();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let closed: Closed = Arc::new(Mutex::new(None));
        let (outbox, inbox) = channel();
        let dispatcher = {
            let pending = Arc::clone(&pending);
            let closed = Arc::clone(&closed);
            std::thread::Builder::new()
                .name(format!("mcp-dispatch-{name}"))
                .spawn(move || dispatch_loop(transport, inbox, pending, closed))
                .map_err(|e| anyhow::anyhow!("mcp({name}): spawning the dispatcher failed: {e}"))?
        };
        Ok(Self {
            name,
            timeouts,
            outbox: Mutex::new(outbox),
            pending,
            next_id: AtomicI64::new(1),
            closed,
            teardown,
            dispatcher: Some(dispatcher),
        })
    }

    /// The configured server name this session talks to.
    pub fn server_name(&self) -> &str {
        &self.name
    }

    /// This session's deadlines.
    pub fn timeouts(&self) -> ServerTimeouts {
        self.timeouts
    }

    /// Why the session stopped working, or `None` while it is healthy.
    pub fn closed_reason(&self) -> Option<String> {
        lock(&self.closed).clone()
    }

    /// True once the pipe is gone.
    pub fn is_closed(&self) -> bool {
        self.closed_reason().is_some()
    }

    /// How many requests are waiting for a reply right now.
    pub fn in_flight(&self) -> usize {
        lock(&self.pending).len()
    }

    /// Send one request and wait up to `timeout` for its own response.
    ///
    /// Responses to other requests, and server notifications, are routed by the
    /// dispatcher and do not disturb this call. Taking `&self` is deliberate: it
    /// lets a caller issue several requests at once (see
    /// `tests/stdio_transport.rs::every_pending_request_finishes_when_the_child_dies`),
    /// which is exactly the situation where "every pending request must finish"
    /// matters.
    pub fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        if let Some(reason) = self.closed_reason() {
            anyhow::bail!("mcp({}): session is closed — {reason}", self.name);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        lock(&self.pending).insert(id, tx);

        let frame = match serde_json::to_string(&Request::new(id, method, params)) {
            Ok(frame) => frame,
            Err(e) => {
                lock(&self.pending).remove(&id);
                anyhow::bail!("mcp({}): encoding '{method}' failed: {e}", self.name);
            }
        };
        if !self.send(Outbound::Frame { frame, timeout }) {
            lock(&self.pending).remove(&id);
            anyhow::bail!("mcp({}): the session ended before '{method}' could be sent", self.name);
        }

        match rx.recv_timeout(timeout) {
            Ok(Ok(value)) => Ok(value),
            // Flattened on purpose: `to_string()` on a chained error shows only
            // the outermost context, which would hide the server's actual reason
            // from every log line and error message a user sees.
            Ok(Err(e)) => Err(anyhow::anyhow!("mcp({}): '{method}': {e:#}", self.name)),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.pending).remove(&id);
                anyhow::bail!(
                    "mcp({}): no reply to '{method}' within {}ms — the server may be stuck or the reply was lost; other servers are unaffected, but other requests already in flight on this server share its stalled transport and may also time out",
                    self.name,
                    timeout.as_millis()
                )
            }
            Err(RecvTimeoutError::Disconnected) => {
                lock(&self.pending).remove(&id);
                let reason = self
                    .closed_reason()
                    .unwrap_or_else(|| "the dispatcher stopped".to_string());
                anyhow::bail!("mcp({}): '{method}' was abandoned — {reason}", self.name)
            }
        }
    }

    /// Send a notification (no reply expected).
    pub fn notify(&self, method: &str, params: Option<Value>) -> anyhow::Result<()> {
        if let Some(reason) = self.closed_reason() {
            anyhow::bail!("mcp({}): session is closed — {reason}", self.name);
        }
        let frame = serde_json::to_string(&Request::notification(method, params))?;
        if !self.send(Outbound::Frame { frame, timeout: self.timeouts.request }) {
            anyhow::bail!("mcp({}): the session ended before '{method}' could be sent", self.name);
        }
        Ok(())
    }

    /// State the negotiated revision on every later request.
    pub fn set_protocol_version(&self, version: &str) {
        let _ = self.send(Outbound::Protocol(version.to_string()));
    }

    /// Queue one item for the dispatcher. False means the thread is gone.
    fn send(&self, item: Outbound) -> bool {
        lock(&self.outbox).send(item).is_ok()
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        // Unblock the transport first (kill the child / flag the reader), then ask
        // the dispatcher to stop so anything still pending is failed explicitly.
        if let Some(teardown) = self.teardown.take() {
            teardown();
        }
        let _ = lock(&self.outbox).send(Outbound::Shutdown);
        if let Some(handle) = self.dispatcher.take() {
            let deadline = Instant::now() + SHUTDOWN_JOIN_TIMEOUT;
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
            // Otherwise the transport is still inside a read with its own deadline;
            // the thread exits when that read returns. Detaching is better than
            // stalling whoever is closing the session.
        }
    }
}

fn lock<T>(cell: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match cell.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The dispatcher: owns the transport, routes replies, never lets a request hang.
fn dispatch_loop(mut transport: Box<dyn Transport>, inbox: Receiver<Outbound>, pending: Pending, closed: Closed) {
    // Consecutive write failures, reset by every successful write. One failed
    // write is not proof that the pipe is gone (MCP-004); a run of them is.
    let mut send_failures = 0u32;
    loop {
        // Idle: block until there is something to send. No polling at all.
        if lock(&pending).is_empty() {
            match inbox.recv() {
                Ok(Outbound::Frame { frame, timeout }) => {
                    if !deliver(&mut transport, &frame, timeout, &pending, &closed, &mut send_failures) {
                        return;
                    }
                }
                Ok(Outbound::Protocol(version)) => transport.set_protocol_version(&version),
                Ok(Outbound::Shutdown) => {
                    fail_all(&closed, &pending, "the client closed the session".to_string());
                    return;
                }
                Err(_) => {
                    fail_all(&closed, &pending, "the client dropped the session".to_string());
                    return;
                }
            }
        }

        // Busy: at least one request is outstanding. Keep sending and reading
        // until nothing is outstanding, then go back to blocking.
        loop {
            while let Ok(item) = inbox.try_recv() {
                match item {
                    Outbound::Frame { frame, timeout } => {
                        if !deliver(&mut transport, &frame, timeout, &pending, &closed, &mut send_failures) {
                            return;
                        }
                    }
                    Outbound::Protocol(version) => transport.set_protocol_version(&version),
                    Outbound::Shutdown => {
                        fail_all(&closed, &pending, "the client closed the session".to_string());
                        return;
                    }
                }
            }
            if lock(&pending).is_empty() {
                break;
            }
            match transport.recv_line_timeout(BUSY_POLL) {
                Ok(Some(line)) => {
                    if let Some(reply) = route(&line, &pending) {
                        if !deliver(&mut transport, &reply, DEFAULT_REQUEST_TIMEOUT, &pending, &closed, &mut send_failures) {
                            return;
                        }
                    }
                }
                Ok(None) => {
                    fail_all(&closed, &pending, "the server closed the connection".to_string());
                    return;
                }
                Err(e) if is_timeout(&e) => {}
                Err(e) => {
                    fail_all(&closed, &pending, format!("{e}"));
                    return;
                }
            }
        }
    }
}

/// How many frames in a row may fail to send before the session is declared
/// dead. A single failed write is not proof the pipe is gone - a proxy hiccup
/// or a full socket buffer looks the same - but a run of them is (MCP-004).
const MAX_CONSECUTIVE_SEND_FAILURES: u32 = 3;

fn send_frame(transport: &mut Box<dyn Transport>, frame: &str) -> Result<(), String> {
    transport
        .send_line(frame)
        .map_err(|e| format!("sending to the server failed: {e}"))
}

/// Write one frame. Returns false when the session must stop.
///
/// A failed write fails only the request that frame carried: ending the whole
/// server on one bad write made a transient network error look like a dead
/// server (MCP-004). Only a run of consecutive failures is treated as death.
fn deliver(
    transport: &mut Box<dyn Transport>,
    frame: &str,
    timeout: Duration,
    pending: &Pending,
    closed: &Closed,
    send_failures: &mut u32,
) -> bool {
    let method = frame_method(frame);
    // A blocking transport (streamable HTTP POST) must not outlive the request
    // that issued this frame; otherwise the dispatcher stays parked far past
    // the caller's deadline and queues every other request on the server.
    transport.set_request_timeout(timeout);
    match send_frame(transport, frame) {
        Ok(()) => {
            *send_failures = 0;
            true
        }
        Err(reason) => {
            *send_failures += 1;
            if *send_failures >= MAX_CONSECUTIVE_SEND_FAILURES {
                // v4.1.0: mark the session dead and fail every waiter BEFORE
                // the third caller can wake up, so request() returning an
                // error and is_closed() being true cannot race.
                fail_all(
                    closed,
                    pending,
                    format!("sending to the server kept failing ({send_failures} in a row): {reason}"),
                );
                return false;
            }
            match frame_request_id(frame) {
                Some(id) => {
                    if let Some(tx) = lock(pending).remove(&id) {
                        let _ = tx.send(Err(anyhow::anyhow!(
                            "mcp: '{method}' could not be sent: {reason}"
                        )));
                    }
                }
                None => tracing::warn!(error = %reason, "mcp: a notification could not be sent"),
            }
            true
        }
    }
}

/// The JSON-RPC id of an outbound request frame, or None for a notification.
fn frame_request_id(frame: &str) -> Option<i64> {
    serde_json::from_str::<Value>(frame)
        .ok()?
        .get("id")
        .and_then(Value::as_i64)
}

/// The method name of an outbound frame, for error messages.
fn frame_method(frame: &str) -> String {
    serde_json::from_str::<Value>(frame)
        .ok()
        .and_then(|v| v.get("method").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "<unknown>".to_string())
}

/// Hand one inbound line to the request that is waiting for its id, and return
/// the frame to send back when the server asked us something.
///
/// A server-initiated request is answered instead of dropped (MCP-002): a
/// client that silently ignores `ping` or `sampling/createMessage` leaves the
/// server waiting on an id that will never come back. `ping` gets the empty
/// result the spec defines; every other method gets a `-32601` method-not-found
/// error naming it, because this client genuinely does not implement it.
fn route(line: &str, pending: &Pending) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    match Response::parse(line) {
        Ok(Wire::Response(response)) => {
            let Some(id) = response.id.as_ref().and_then(Value::as_i64) else {
                tracing::debug!("mcp: ignoring a response without a numeric id");
                return None;
            };
            let waiter = lock(pending).remove(&id);
            match waiter {
                None => tracing::debug!(id, "mcp: reply arrived for a request nobody waits for"),
                Some(tx) => {
                    // JSON-RPC 2.0 section 5: a response carries exactly one of
                    // result/error. A frame with neither used to become Ok(null),
                    // which every caller read as a successful empty answer and a
                    // broken server was indistinguishable from a tool that returned
                    // nothing (MCP-001). It is a protocol violation, so it is an
                    // error that names the method's id.
                    let outcome = match (response.error, response.result) {
                        (Some(err), _) => Err(anyhow::anyhow!("json-rpc error {}: {}", err.code, err.message)),
                        (None, Some(result)) => Ok(result),
                        (None, None) => Err(anyhow::anyhow!(
                            "json-rpc reply {id} carried neither result nor error - the server is not speaking JSON-RPC; refusing to report it as a result"
                        )),
                    };
                    // A dropped receiver just means the caller timed out already.
                    let _ = tx.send(outcome);
                }
            }
            None
        }
        Ok(Wire::Request(request)) => {
            // A notification carries no id and must not be answered.
            let Some(id) = request.id.clone() else {
                tracing::debug!(method = %request.method, "mcp: server notification received");
                return None;
            };
            // A server that echoes our own frame back (a pipe fixture, a confused
            // proxy) is asking about an id we are already waiting on. Answering it
            // would put a reply for that id on the wire, and our own waiter would
            // then read our answer as the server's - so this is ignored, and the
            // request it belongs to still times out honestly.
            if let Some(numeric) = id.as_i64() {
                if lock(pending).contains_key(&numeric) {
                    tracing::warn!(
                        id = numeric,
                        method = %request.method,
                        "mcp: the server reused an id that is still outstanding; ignoring its request"
                    );
                    return None;
                }
            }
            let reply = if request.method == "ping" {
                Response::ok(Some(id), json!({}))
            } else {
                tracing::debug!(method = %request.method, "mcp: declining a server-initiated request");
                Response::err(
                    Some(id),
                    -32601,
                    format!("the close-agent MCP client does not implement '{}'", request.method),
                )
            };
            match serde_json::to_string(&reply) {
                Ok(frame) => Some(frame),
                Err(e) => {
                    tracing::warn!(error = %e, "mcp: could not encode a reply to a server request");
                    None
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "mcp: ignoring an unparseable frame from the server");
            None
        }
    }
}

/// Complete every waiting request with `reason` and mark the session dead.
fn fail_all(closed: &Closed, pending: &Pending, reason: String) {
    {
        let mut slot = lock(closed);
        if slot.is_none() {
            *slot = Some(reason.clone());
        }
    }
    let waiters: Vec<Sender<anyhow::Result<Value>>> = lock(pending).drain().map(|(_, tx)| tx).collect();
    // Every waiter gets the same reason, each as its own error value.
    let message = reason;
    for tx in waiters {
        let _ = tx.send(Err(anyhow::anyhow!(message.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{Transport, TransportError};
    use std::sync::mpsc::channel as mpsc_channel;

    /// A transport whose inbound side is a channel: the test plays the server.
    /// Implements the bounded read so the dispatcher can never block forever.
    struct Scripted {
        out: Receiver<String>,
        sent: Sender<String>,
    }

    impl Scripted {
        fn pair() -> (Self, Sender<String>, Receiver<String>) {
            let (frame_tx, frame_rx) = mpsc_channel();
            let (sent_tx, sent_rx) = mpsc_channel();
            (Self { out: frame_rx, sent: sent_tx }, frame_tx, sent_rx)
        }
    }

    impl Transport for Scripted {
        fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
            let _ = self.sent.send(line.to_string());
            Ok(())
        }
        fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
            self.recv_line_timeout(Duration::from_secs(30))
        }
        fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
            match self.out.recv_timeout(timeout) {
                Ok(line) => Ok(Some(line)),
                Err(RecvTimeoutError::Timeout) => Err(TransportError::timeout(timeout).into()),
                Err(RecvTimeoutError::Disconnected) => Ok(None),
            }
        }
    }

    /// A transport whose first `fail_writes` writes fail, then succeed.
    struct Flaky {
        out: Receiver<String>,
        sent: Sender<String>,
        fail_remaining: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Flaky {
        fn pair(fail_writes: usize) -> (Self, Sender<String>, Receiver<String>) {
            let (frame_tx, frame_rx) = mpsc_channel();
            let (sent_tx, sent_rx) = mpsc_channel();
            let flaky = Self {
                out: frame_rx,
                sent: sent_tx,
                fail_remaining: Arc::new(std::sync::atomic::AtomicUsize::new(fail_writes)),
            };
            (flaky, frame_tx, sent_rx)
        }
    }

    impl Transport for Flaky {
        fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
            use std::sync::atomic::Ordering;
            let left = self.fail_remaining.load(Ordering::SeqCst);
            if left > 0 {
                self.fail_remaining.store(left - 1, Ordering::SeqCst);
                return Err(anyhow::anyhow!("the pipe is closed"));
            }
            let _ = self.sent.send(line.to_string());
            Ok(())
        }
        fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
            self.recv_line_timeout(Duration::from_secs(30))
        }
        fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
            match self.out.recv_timeout(timeout) {
                Ok(line) => Ok(Some(line)),
                Err(RecvTimeoutError::Timeout) => Err(TransportError::timeout(timeout).into()),
                Err(RecvTimeoutError::Disconnected) => Ok(None),
            }
        }
    }

    fn timeouts() -> ServerTimeouts {
        ServerTimeouts { handshake: Duration::from_secs(2), request: Duration::from_secs(2) }
    }

    #[test]
    fn notifications_and_unknown_ids_do_not_disturb_the_waiting_request() {
        let (scripted, server, sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "t", timeouts()).expect("session");
        std::thread::spawn(move || {
            let _request = sent.recv().expect("the request must reach the server");
            // A notification (no id) and a reply for an id nobody asked for both
            // arrive before the real answer; neither may satisfy this request.
            server
                .send(r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"p":1}}"#.into())
                .unwrap();
            server
                .send(r#"{"jsonrpc":"2.0","id":99,"result":{"stray":true}}"#.into())
                .unwrap();
            server
                .send(r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#.into())
                .unwrap();
        });
        let value = session.request("tools/list", None, Duration::from_secs(2)).unwrap();
        assert!(value["tools"].as_array().is_some_and(|a| a.is_empty()), "{value}");
    }

    #[test]
    fn a_json_rpc_error_is_an_error_not_a_result() {
        let (scripted, server, sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "t", timeouts()).expect("session");
        std::thread::spawn(move || {
            let _ = sent.recv();
            server
                .send(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"nope"}}"#.into())
                .unwrap();
        });
        let err = session.request("missing", None, Duration::from_secs(2)).unwrap_err().to_string();
        assert!(err.contains("-32601"), "{err}");
        assert!(err.contains("missing"), "the method must be named: {err}");
    }

    /// MCP-002: a server-initiated request is answered, not dropped.
    #[test]
    fn a_server_request_gets_a_reply() {
        let (scripted, server, sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "t", timeouts()).expect("session");
        let handle = std::thread::spawn(move || {
            let request = sent.recv().expect("the request must reach the server");
            let id = serde_json::from_str::<Value>(&request).unwrap()["id"].as_i64().unwrap();
            // The server asks us two things before answering ours.
            server.send(r#"{"jsonrpc":"2.0","id":700,"method":"ping"}"#.into()).unwrap();
            server.send(r#"{"jsonrpc":"2.0","id":701,"method":"sampling/createMessage","params":{}}"#.into()).unwrap();
            server.send(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":true}}}}"#)).unwrap();
            let first = sent.recv_timeout(Duration::from_secs(2)).ok();
            let second = sent.recv_timeout(Duration::from_secs(2)).ok();
            (first, second)
        });
        let value = session.request("tools/list", None, Duration::from_secs(2)).unwrap();
        assert_eq!(value["ok"], json!(true), "the reply to our own request still arrives");
        let (first, second) = handle.join().unwrap();
        let ping: Value = serde_json::from_str(&first.expect("the ping must be answered")).unwrap();
        assert_eq!(ping["id"], json!(700), "{ping}");
        assert!(ping.get("result").is_some(), "ping is answered with an empty result: {ping}");
        assert!(ping.get("error").is_none(), "{ping}");
        let sampling: Value = serde_json::from_str(&second.expect("the second request must be answered")).unwrap();
        assert_eq!(sampling["id"], json!(701), "{sampling}");
        assert_eq!(sampling["error"]["code"], json!(-32601), "an unimplemented method is a method-not-found: {sampling}");
        assert!(sampling["error"]["message"].as_str().unwrap_or("").contains("sampling/createMessage"), "{sampling}");
    }

    /// MCP-004: one failed write fails one request, not the whole server.
    #[test]
    fn one_failed_send_does_not_kill_the_session() {
        let (flaky, server, sent) = Flaky::pair(1);
        let session = McpSession::new(Box::new(flaky), "flaky", timeouts()).expect("session");

        let err = session.request("tools/list", None, Duration::from_secs(2))
            .expect_err("the request whose write failed must fail")
            .to_string();
        assert!(err.contains("could not be sent"), "{err}");
        assert!(err.contains("tools/list"), "the method must be named: {err}");
        assert!(!session.is_closed(), "one failed write is not a dead server");
        assert_eq!(session.in_flight(), 0, "the failed request must not stay outstanding");

        std::thread::spawn(move || {
            let frame = sent.recv().expect("the next request must reach the server");
            let id = serde_json::from_str::<Value>(&frame).unwrap()["id"].as_i64().unwrap();
            server.send(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":1}}}}"#)).unwrap();
        });
        let second = session.request("tools/list", None, Duration::from_secs(2)).expect("the session still works");
        assert_eq!(second["ok"], json!(1));
    }

    /// ...but a run of failed writes does mean the pipe is gone.
    #[test]
    fn a_run_of_failed_sends_ends_the_session() {
        let (flaky, _server, _sent) = Flaky::pair(99);
        let session = McpSession::new(Box::new(flaky), "dead", timeouts()).expect("session");
        for _ in 0..MAX_CONSECUTIVE_SEND_FAILURES {
            let _ = session.request("tools/list", None, Duration::from_secs(2));
        }
        assert!(session.is_closed(), "three failed writes in a row mean the session is dead");
        assert!(session.closed_reason().unwrap_or_default().contains("kept failing"));
    }

    /// MCP-001: `{"jsonrpc":"2.0","id":N}` with no result and no error is a
    /// protocol violation. It must surface as an error, not as Ok(null).
    #[test]
    fn a_reply_with_neither_result_nor_error_is_an_error() {
        let (scripted, server, sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "broken", timeouts()).expect("session");
        std::thread::spawn(move || {
            let _ = sent.recv();
            server.send(r#"{"jsonrpc":"2.0","id":1}"#.into()).unwrap();
        });
        let err = session.request("tools/call", None, Duration::from_secs(2)).unwrap_err().to_string();
        assert!(err.contains("neither result nor error"), "{err}");
        assert!(err.contains("tools/call"), "the method must be named: {err}");
        assert_eq!(session.in_flight(), 0, "the request must not stay outstanding");
    }

    #[test]
    fn a_silent_server_times_out_without_killing_the_session() {
        let (scripted, _server, _sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "slow", timeouts()).expect("session");
        let err = session
            .request("hang", None, Duration::from_millis(80))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no reply"), "{err}");
        assert!(err.contains("80ms"), "the deadline must be reported: {err}");
        assert_eq!(session.in_flight(), 0, "a timed-out request must not stay outstanding");
        assert!(!session.is_closed(), "one timeout does not end the session");
    }

    #[test]
    fn a_closed_pipe_completes_the_pending_request_with_the_reason() {
        let (scripted, server, _sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "dying", timeouts()).expect("session");
        // Closing the server side of the channel makes the transport report EOF.
        drop(server);
        let err = session
            .request("tools/list", None, Duration::from_secs(2))
            .unwrap_err()
            .to_string();
        assert!(err.contains("closed the connection") || err.contains("abandoned"), "{err}");
        assert!(session.is_closed(), "the session must remember it is dead");
        // And a later call fails immediately instead of waiting for its deadline.
        let started = Instant::now();
        let again = session.request("tools/list", None, Duration::from_secs(5)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1), "a dead session must fail fast");
        assert!(again.to_string().contains("session is closed"), "{again}");
    }

    #[test]
    fn notifications_are_sent_without_an_id_and_expect_no_reply() {
        let (scripted, _server, sent) = Scripted::pair();
        let session = McpSession::new(Box::new(scripted), "t", timeouts()).expect("session");
        session.notify("notifications/initialized", None).unwrap();
        let frame = sent.recv_timeout(Duration::from_secs(2)).expect("notification frame");
        assert!(frame.contains("notifications/initialized"), "{frame}");
        assert!(!frame.contains("\"id\""), "notifications carry no id: {frame}");
        assert_eq!(session.in_flight(), 0);
    }

    #[test]
    fn timeouts_can_be_derived_from_one_millisecond_value() {
        let t = ServerTimeouts::from_millis(1500);
        assert_eq!(t.request, Duration::from_millis(1500));
        assert_eq!(t.handshake, Duration::from_millis(1500));
        assert_eq!(ServerTimeouts::from_millis(0).request, Duration::from_millis(1));
        assert_eq!(ServerTimeouts::default().request, DEFAULT_REQUEST_TIMEOUT);
    }
}
