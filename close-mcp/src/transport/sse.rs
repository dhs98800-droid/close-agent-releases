//! SSE transport: the deprecated (2024-11-05) HTTP+SSE handshake.
//!
//! Shape of the wire:
//!
//! 1. the client `GET`s the configured URL with `Accept: text/event-stream`;
//! 2. the server answers with a long-lived event stream whose first event is
//!    `event: endpoint` + `data: /messages?sessionId=...` -- the address that
//!    later `POST`s must go to;
//! 3. every JSON-RPC message (request *and* notification) is `POST`ed to that
//!    endpoint with `Content-Type: application/json`, and the reply arrives on
//!    the stream as `event: message`.
//!
//! # Reconnection
//!
//! Streams drop (proxies, laptop sleep, server restart), so the reader thread
//! reconnects with exponential backoff rather than failing the session outright.
//! The policy is [`ReconnectPolicy`]: 5 attempts, 250 ms initial backoff doubling
//! up to 8 s, and a fresh `endpoint` event is adopted on every reconnect because
//! the session id normally changes. When the budget is spent the transport
//! reports [`crate::transport::TransportError::StreamLost`], which completes every
//! waiting request with that reason instead of letting it hang.
//!
//! Reconnection restores the *event stream*; it does not replay the MCP
//! handshake. A server that lost its session state needs a new `initialize`, so
//! long-lived callers should treat `StreamLost` as "reconnect the session".

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::events::{Event, EventParser};
use super::{excerpt, Teardown, Transport, TransportError};

/// Default budget for the first connection: TCP, TLS and the first `endpoint`
/// event must all arrive within this window.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default number of reconnection attempts before the stream is declared lost.
pub const DEFAULT_MAX_RECONNECT_ATTEMPTS: u32 = 5;

/// Default first backoff; doubles per attempt.
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(250);

/// Upper bound on a single backoff, so a long-lived session still retries
/// promptly after a long outage.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(8);

/// How long a single `POST` may take before it is abandoned.
const POST_TIMEOUT: Duration = Duration::from_secs(120);

/// Delay before the one retry a `POST` gets when the session looks expired.
const EXPIRED_SESSION_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Reconnection behaviour of [`SseTransport`].
#[derive(Debug, Clone)]
pub struct ReconnectPolicy {
    /// How many times a dropped stream is reopened before it is declared lost.
    pub max_attempts: u32,
    /// Backoff before the first retry. Doubles per attempt.
    pub initial_backoff: Duration,
    /// Ceiling for the backoff.
    pub max_backoff: Duration,
    /// Deadline for establishing one connection (including the endpoint event).
    pub connect_timeout: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_RECONNECT_ATTEMPTS,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        }
    }
}

impl ReconnectPolicy {
    /// Backoff to wait before attempt number `attempt` (0-based):
    /// `initial * 2^attempt`, capped at `max_backoff`.
    pub fn backoff_for(&self, attempt: u32) -> Duration {
        let factor = 1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX);
        self.initial_backoff.saturating_mul(factor).min(self.max_backoff)
    }
}

/// What the reader thread tells the transport.
#[derive(Debug)]
enum WorkerEvent {
    /// One `event: message` payload (a JSON-RPC frame).
    Message(String),
    /// The stream dropped and a reconnect is being attempted.
    Reconnecting { attempt: u32, delay: Duration },
    /// The stream is gone for good; every waiter must fail.
    Lost(String),
}

/// MCP over HTTP+SSE (protocol revision 2024-11-05).
pub struct SseTransport {
    rx: Receiver<WorkerEvent>,
    /// Held so `recv_line_timeout` never sees a spurious disconnect.
    _tx: Sender<WorkerEvent>,
    post_url: Arc<Mutex<Option<String>>>,
    client: reqwest::blocking::Client,
    shutdown: Arc<AtomicBool>,
    lost: Option<String>,
    headers: Vec<(String, String)>,
}

impl SseTransport {
    /// Connect with the default [`ReconnectPolicy`].
    pub fn connect(url: &str) -> anyhow::Result<Self> {
        Self::connect_with_policy(url, ReconnectPolicy::default())
    }

    /// Connect and wait for the `endpoint` event, with an explicit policy.
    pub fn connect_with_policy(url: &str, policy: ReconnectPolicy) -> anyhow::Result<Self> {
        Self::connect_with_policy_and_headers(url, policy, &[])
    }

    /// Connect with explicit policy and extra request headers.
    pub fn connect_with_policy_and_headers(
        url: &str,
        policy: ReconnectPolicy,
        headers: &[(String, String)],
    ) -> anyhow::Result<Self> {
        let url = url.trim();
        if url.is_empty() {
            anyhow::bail!("mcp: SSE transport needs a URL");
        }
        let client = build_post_client(url, &policy)?;
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();
        let post_url = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let headers_vec: Vec<(String, String)> = headers.to_vec();
        {
            let tx = tx.clone();
            let post_url = Arc::clone(&post_url);
            let shutdown = Arc::clone(&shutdown);
            let url = url.to_string();
            let reader_policy = policy.clone();
            let reader_headers = headers_vec.clone();
            std::thread::Builder::new()
                .name("mcp-sse-reader".into())
                .spawn(move || {
                    run_reader(url, reader_policy, tx, post_url, shutdown, Some(ready_tx), reader_headers)
                })
                .map_err(|e| anyhow::anyhow!("mcp: spawning the SSE reader failed: {e}"))?;
        }
        match ready_rx.recv_timeout(policy.connect_timeout) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                shutdown.store(true, Ordering::SeqCst);
                anyhow::bail!("mcp: SSE connect to {url} failed: {reason}");
            }
            Err(RecvTimeoutError::Timeout) => {
                shutdown.store(true, Ordering::SeqCst);
                anyhow::bail!(
                    "mcp: the SSE server at {url} sent no endpoint event within {}s",
                    policy.connect_timeout.as_secs()
                );
            }
            Err(RecvTimeoutError::Disconnected) => {
                anyhow::bail!("mcp: the SSE reader stopped before the endpoint event");
            }
        }
        Ok(Self { rx, _tx: tx, post_url, client, shutdown, lost: None, headers: headers_vec })
    }

    /// The message endpoint advertised by the server (absolute).
    pub fn post_url(&self) -> Option<String> {
        lock(&self.post_url).clone()
    }

    /// POST one frame and report HTTP failures precisely.
    fn post(&self, url: &str, line: &str) -> anyhow::Result<reqwest::StatusCode> {
        let mut req = self
            .client
            .post(url)
            .header("content-type", "application/json");
        for (k, v) in &self.headers {
            let lower = k.to_ascii_lowercase();
            if matches!(lower.as_str(), "content-type" | "accept" | "content-length") {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .body(line.to_string())
            .send()
            .map_err(|e| anyhow::anyhow!("mcp: SSE POST to {url} failed: {e}"))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(status);
        }
        let body = resp.text().unwrap_or_default();
        anyhow::bail!(
            "mcp: SSE POST rejected by the server: HTTP {} {}{}",
            status.as_u16(),
            status.canonical_reason().unwrap_or(""),
            if body.trim().is_empty() { String::new() } else { format!(" (body: {})", excerpt(&body, 300)) }
        )
    }
}

impl Transport for SseTransport {
    fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
        let Some(url) = self.post_url() else {
            anyhow::bail!("mcp: the SSE server has not advertised an endpoint yet");
        };
        match self.post(&url, line) {
            Ok(_) => Ok(()),
            // A 404/410 here usually means the stream was replaced and the old
            // session id is gone. The reader thread is reconnecting anyway; give
            // it a moment and use whatever endpoint it adopted.
            Err(first) => {
                let expired = first.to_string().contains("HTTP 404") || first.to_string().contains("HTTP 410");
                if !expired {
                    return Err(first);
                }
                if !replay_is_safe(line) {
                    // A 404/410 on the messages endpoint does not prove the
                    // call never ran; replaying a side-effecting `tools/call`
                    // could execute it twice (MCP-009). Report it instead.
                    return Err(anyhow::anyhow!(
                        "{first}; refusing to replay a side-effecting message on the reconnected endpoint"
                    ));
                }
                std::thread::sleep(EXPIRED_SESSION_RETRY_DELAY);
                let Some(fresh) = self.post_url() else { return Err(first) };
                if fresh == url {
                    return Err(first);
                }
                self.post(&fresh, line).map(|_| ()).map_err(|second| {
                    anyhow::anyhow!("{first}; retrying the reconnected endpoint also failed: {second}")
                })
            }
        }
    }

    fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
        self.recv_line_timeout(super::RECV_TIMEOUT)
    }

    fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
        if let Some(reason) = &self.lost {
            return Err(TransportError::StreamLost { reason: reason.clone() }.into());
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::timeout(timeout).into());
            }
            match self.rx.recv_timeout(remaining) {
                Ok(WorkerEvent::Message(frame)) => return Ok(Some(frame)),
                Ok(WorkerEvent::Reconnecting { attempt, delay }) => {
                    tracing::debug!(
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        "mcp: SSE stream reconnecting"
                    );
                }
                Ok(WorkerEvent::Lost(reason)) => {
                    self.lost = Some(reason.clone());
                    return Err(TransportError::StreamLost { reason }.into());
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(TransportError::timeout(timeout).into());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let reason = "the SSE reader thread stopped".to_string();
                    self.lost = Some(reason.clone());
                    return Err(TransportError::StreamLost { reason }.into());
                }
            }
        }
    }

    fn teardown(&self) -> Option<Teardown> {
        let shutdown = Arc::clone(&self.shutdown);
        Some(Box::new(move || shutdown.store(true, Ordering::SeqCst)))
    }
}

impl Drop for SseTransport {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

/// True when re-sending `frame` after an endpoint change cannot repeat a side
/// effect.
///
/// A `404`/`410` on the messages endpoint usually means the stream was replaced
/// and the old session id is gone - but it does not prove the POST never
/// reached a handler. So only messages that do not act on the world are
/// retried: notifications (no reply, no id) and the read-only handshake and
/// listing methods. `tools/call` is deliberately not on the list, because it may
/// write files or run commands a second time (MCP-009).
fn replay_is_safe(frame: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(frame) else {
        return false;
    };
    // A notification carries no id; re-sending one does not duplicate a reply.
    let Some(method) = value.get("method").and_then(Value::as_str) else {
        return false;
    };
    if value.get("id").is_none() {
        return true;
    }
    matches!(
        method,
        "initialize"
            | "tools/list"
            | "resources/list"
            | "resources/templates/list"
            | "prompts/list"
            | "ping"
            | "logging/setLevel"
    )
}

/// Client for the `POST`s that carry JSON-RPC messages.
fn build_post_client(url: &str, policy: &ReconnectPolicy) -> anyhow::Result<reqwest::blocking::Client> {
    close_core::net::blocking_builder_for("mcp:sse", url)
        .connect_timeout(policy.connect_timeout)
        .timeout(POST_TIMEOUT)
        .build()
        .map_err(|e| anyhow::anyhow!("mcp: building the SSE HTTP client failed: {e}"))
}

/// Client for the long-lived `GET` event stream.
///
/// An event stream has no natural end, so it must not carry a short total
/// timeout — but it must not pin a thread forever either. The bound is
/// [`super::STREAM_IDLE_TIMEOUT`]: a stream that reaches it is treated as lost and
/// reconnected by the reader loop, which is exactly what a wedged or silent
/// server should cause.
fn build_stream_client(url: &str, policy: &ReconnectPolicy) -> anyhow::Result<reqwest::blocking::Client> {
    close_core::net::blocking_builder_for("mcp:sse", url)
        .connect_timeout(policy.connect_timeout)
        .timeout(super::STREAM_IDLE_TIMEOUT)
        .build()
        .map_err(|e| anyhow::anyhow!("mcp: building the SSE stream client failed: {e}"))
}

fn lock<T>(cell: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
    match cell.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The origin (`scheme://authority`) of an absolute URL, for resolving a
/// relative endpoint such as `/messages?sessionId=...`.
fn origin_of(url: &str) -> &str {
    let Some(scheme_end) = url.find("://") else {
        return url;
    };
    let after_scheme = scheme_end + 3;
    match url[after_scheme..].find('/') {
        Some(slash) => &url[..after_scheme + slash],
        None => url,
    }
}

/// Resolve the endpoint event's URI against the SSE URL.
fn join_endpoint(base: &str, endpoint: &str) -> String {
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        return endpoint.to_string();
    }
    let origin = origin_of(base);
    if endpoint.starts_with('/') {
        format!("{origin}{endpoint}")
    } else {
        format!("{origin}/{endpoint}")
    }
}

fn run_reader(
    url: String,
    policy: ReconnectPolicy,
    tx: Sender<WorkerEvent>,
    post_url: Arc<Mutex<Option<String>>>,
    shutdown: Arc<AtomicBool>,
    mut ready: Option<Sender<Result<(), String>>>,
    headers: Vec<(String, String)>,
) {
    let client = match build_stream_client(&url, &policy) {
        Ok(client) => client,
        Err(e) => {
            if let Some(ready) = ready.take() {
                let _ = ready.send(Err(e.to_string()));
            }
            return;
        }
    };
    let mut attempt: u32 = 0;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            let _ = tx.send(WorkerEvent::Lost("client shut down".into()));
            return;
        }
        let (delivered, reason) = match stream_once(&client, &url, &post_url, &tx, &mut ready, &shutdown, &headers) {
            Ok(delivered) => (delivered, "the event stream ended".to_string()),
            Err(reason) => (0, reason),
        };
        if shutdown.load(Ordering::SeqCst) {
            let _ = tx.send(WorkerEvent::Lost("client shut down".into()));
            return;
        }
        // Never got as far as an endpoint: this is a connect failure, not a
        // dropped stream, and retrying it would only delay the diagnosis.
        if let Some(ready) = ready.take() {
            let _ = ready.send(Err(reason));
            return;
        }
        // A connection that actually carried frames proves the server is
        // healthy again, so the reconnection budget starts over. Without this,
        // every drop a long-lived session ever saw added up until the fifth one
        // killed it for good (MCP-006).
        if delivered > 0 {
            attempt = 0;
        }
        if attempt >= policy.max_attempts {
            let _ = tx.send(WorkerEvent::Lost(format!(
                "{reason}; gave up after {attempt} reconnection attempt(s)"
            )));
            return;
        }
        let delay = policy.backoff_for(attempt);
        attempt += 1;
        if tx.send(WorkerEvent::Reconnecting { attempt, delay }).is_err() {
            return;
        }
        tracing::warn!(
            url = %url,
            attempt,
            delay_ms = delay.as_millis() as u64,
            reason = %reason,
            "mcp: SSE stream lost, reconnecting"
        );
        std::thread::sleep(delay);
    }
}

fn stream_once(
    client: &reqwest::blocking::Client,
    url: &str,
    post_url: &Arc<Mutex<Option<String>>>,
    tx: &Sender<WorkerEvent>,
    ready: &mut Option<Sender<Result<(), String>>>,
    shutdown: &Arc<AtomicBool>,
    headers: &[(String, String)],
) -> Result<usize, String> {
    // Frames forwarded to the session on THIS connection. A connection that
    // carried frames is proof the server is healthy, which resets the
    // reconnection budget (MCP-006); the count is the caller's evidence.
    let mut delivered = 0usize;
    let mut get = client.get(url).header("accept", "text/event-stream");
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if matches!(lower.as_str(), "accept" | "content-type") {
            continue;
        }
        get = get.header(k.as_str(), v.as_str());
    }
    let resp = get
        .send()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        return Err(format!(
            "GET {url} returned HTTP {} {}{}",
            status.as_u16(),
            status.canonical_reason().unwrap_or(""),
            if body.trim().is_empty() { String::new() } else { format!(" (body: {})", excerpt(&body, 300)) }
        ));
    }
    let mut reader = BufReader::new(resp);
    let mut parser = EventParser::new();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Ok(delivered);
        }
        let mut buf = String::new();
        let read = reader
            .read_line(&mut buf)
            .map_err(|e| format!("reading the event stream from {url} failed: {e}"))?;
        if read == 0 {
            if let Some(event) = parser.finish() {
                if handle_event(event, url, post_url, tx, ready)? {
                    delivered += 1;
                }
            }
            return Ok(delivered);
        }
        let line = buf.trim_end_matches(['\n', '\r']);
        if let Some(event) = parser.push_line(line) {
            if handle_event(event, url, post_url, tx, ready)? {
                delivered += 1;
            }
        }
    }
}

fn handle_event(
    event: Event,
    url: &str,
    post_url: &Arc<Mutex<Option<String>>>,
    tx: &Sender<WorkerEvent>,
    ready: &mut Option<Sender<Result<(), String>>>,
) -> Result<bool, String> {
    // The bool says "one JSON-RPC frame was forwarded", which is what makes a
    // connection count as healthy.
    match event.name() {
        "endpoint" => {
            let endpoint = event.data.trim();
            if endpoint.is_empty() {
                return Err("the server sent an empty endpoint event".to_string());
            }
            let absolute = join_endpoint(url, endpoint);
            tracing::debug!(endpoint = %absolute, "mcp: SSE endpoint advertised");
            *lock(post_url) = Some(absolute);
            if let Some(ready) = ready.take() {
                let _ = ready.send(Ok(()));
            }
            Ok(false)
        }
        "message" => {
            let data = event.data.trim();
            if data.is_empty() {
                return Ok(false);
            }
            // Validate here so a server bug surfaces as a diagnostics message
            // instead of a parser failure deeper in the stack.
            if serde_json::from_str::<Value>(data).is_err() {
                tracing::warn!(payload = %excerpt(data, 200), "mcp: ignoring a non-JSON SSE message");
                return Ok(false);
            }
            tx.send(WorkerEvent::Message(data.to_string()))
                .map_err(|_| "the SSE consumer went away".to_string())?;
            Ok(true)
        }
        "error" => Err(format!("the server sent an error event: {}", excerpt(event.data.trim(), 200))),
        other => {
            tracing::debug!(event = %other, "mcp: ignoring an unhandled SSE event type");
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_is_capped() {
        let policy = ReconnectPolicy {
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(700),
            ..ReconnectPolicy::default()
        };
        assert_eq!(policy.backoff_for(0), Duration::from_millis(100));
        assert_eq!(policy.backoff_for(1), Duration::from_millis(200));
        assert_eq!(policy.backoff_for(2), Duration::from_millis(400));
        assert_eq!(policy.backoff_for(3), Duration::from_millis(700), "capped");
        assert_eq!(policy.backoff_for(40), Duration::from_millis(700), "no overflow");
    }

    #[test]
    fn relative_endpoints_are_resolved_against_the_sse_url() {
        assert_eq!(
            join_endpoint("http://127.0.0.1:8080/sse", "/messages?sessionId=1"),
            "http://127.0.0.1:8080/messages?sessionId=1"
        );
        assert_eq!(
            join_endpoint("http://127.0.0.1:8080/deep/sse", "messages"),
            "http://127.0.0.1:8080/messages"
        );
        assert_eq!(
            join_endpoint("http://a/sse", "https://b/messages"),
            "https://b/messages"
        );
    }

    #[test]
    fn an_empty_url_is_rejected() {
        let err = match SseTransport::connect("  ") {
            Ok(_) => panic!("an empty URL must be rejected"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("needs a URL"), "{err}");
    }
}
