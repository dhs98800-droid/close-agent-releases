//! Streamable HTTP transport (protocol revisions 2025-03-26 and 2025-06-18).
//!
//! This revision replaced the two-endpoint HTTP+SSE handshake with ONE endpoint:
//! every JSON-RPC message (request or notification) is `POST`ed there, and the
//! reply may be either
//!
//! * `application/json` -- one complete JSON-RPC reply (or a batch array), or
//! * `text/event-stream` -- a stream of `event: message` frames, used by servers
//!   that emit progress notifications before the final reply.
//!
//! Hence the client always sends `Accept: application/json, text/event-stream` and
//! handles both shapes. Two more headers matter:
//!
//! * `Mcp-Session-Id` -- returned by the `initialize` reply and echoed on every
//!   later request; a 404/410 on a session-bearing request means the session is
//!   gone and the client must `initialize` again.
//! * `MCP-Protocol-Version` -- states the revision we speak.
//!
//! A notification is answered with `202 Accepted` and no body, which is a
//! success, not an empty reply.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use super::events::EventParser;
use super::{excerpt, Transport, TransportError};
use crate::protocol::PROTOCOL_VERSION;

/// Deadline for establishing the TCP/TLS connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default deadline for one whole `POST` (headers plus body). It matches the
/// default per-request deadline (120 s); the session overrides it per frame
/// through [`Transport::set_request_timeout`] so the dispatcher never blocks
/// on a POST for longer than the caller that issued it is willing to wait.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// MCP over Streamable HTTP: one endpoint, JSON or SSE replies.
pub struct StreamableHttpTransport {
    url: String,
    client: reqwest::blocking::Client,
    /// Set from the `Mcp-Session-Id` response header of any reply.
    session_id: Arc<Mutex<Option<String>>>,
    /// The revision the session settled on, sent as `MCP-Protocol-Version`.
    protocol_version: Arc<Mutex<String>>,
    /// Frames decoded from an SSE reply body.
    rx: Receiver<String>,
    /// Keep-alive sender: outlives every per-request reader thread.
    _tx: Sender<String>,
    /// Replies that arrived as a plain JSON body.
    queued: VecDeque<String>,
    /// Deadline applied to the next POST; updated by the session per frame.
    post_timeout: Duration,
    /// Extra request headers from the server entry.
    headers: Vec<(String, String)>,
}

impl StreamableHttpTransport {
    /// Prepare a transport for `url`. No I/O happens until the first request.
    pub fn connect(url: &str) -> anyhow::Result<Self> {
        Self::connect_with_headers(url, &[])
    }

    /// Prepare a transport with extra request headers from the server entry.
    pub fn connect_with_headers(url: &str, headers: &[(String, String)]) -> anyhow::Result<Self> {
        let url = url.trim().to_string();
        if url.is_empty() {
            anyhow::bail!("mcp: streamable HTTP transport needs a URL");
        }
        let client = close_core::net::blocking_builder_for("mcp:http", &url)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| anyhow::anyhow!("mcp: building the streamable HTTP client failed: {e}"))?;
        let (tx, rx) = channel();
        Ok(Self {
            url,
            client,
            session_id: Arc::new(Mutex::new(None)),
            protocol_version: Arc::new(Mutex::new(PROTOCOL_VERSION.to_string())),
            rx,
            _tx: tx,
            queued: VecDeque::new(),
            post_timeout: REQUEST_TIMEOUT,
            headers: headers.to_vec(),
        })
    }

    /// The endpoint this transport talks to.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The session id handed out by `initialize`, if any.
    pub fn session_id(&self) -> Option<String> {
        lock(&self.session_id).clone()
    }
}

fn lock<T>(cell: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
    match cell.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl Transport for StreamableHttpTransport {
    fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
        let session = self.session_id();
        let mut request = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            // The spec requires the client to accept BOTH reply shapes.
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", lock(&self.protocol_version).clone())
            .body(line.to_string());
        for (k, v) in &self.headers {
            let lower = k.to_ascii_lowercase();
            // Never let an extra header replace framing headers we own.
            if matches!(lower.as_str(), "content-type" | "accept" | "mcp-session-id" | "mcp-protocol-version" | "content-length") {
                continue;
            }
            request = request.header(k.as_str(), v.as_str());
        }
        if let Some(session) = &session {
            request = request.header("mcp-session-id", session);
        }
        let resp = request
            .timeout(self.post_timeout)
            .send()
            .map_err(|e| anyhow::anyhow!("mcp: streamable HTTP POST to {} failed: {e}", self.url))?;

        // `initialize` is what establishes the session; every later request must
        // echo the id.
        if let Some(session) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            *lock(&self.session_id) = Some(session);
        }

        let status = resp.status();
        // 202 + no body is the correct answer to a notification.
        if status.as_u16() == 202 || status.as_u16() == 204 {
            return Ok(());
        }
        if !status.is_success() {
            let body = resp.text().unwrap_or_default();
            // A 404/410 while a session is in use means the server forgot us.
            if session.is_some() && session_expired(status.as_u16()) {
                *lock(&self.session_id) = None;
                anyhow::bail!(
                    "mcp: the streamable HTTP {} (HTTP {}), so the client must initialize again: {}",
                    super::SESSION_EXPIRED_MARKER,
                    status.as_u16(),
                    excerpt(&body, 300)
                );
            }
            anyhow::bail!(
                "mcp: streamable HTTP POST rejected: HTTP {} {}{}",
                status.as_u16(),
                status.canonical_reason().unwrap_or(""),
                if body.trim().is_empty() { String::new() } else { format!(" (body: {})", excerpt(&body, 300)) }
            );
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if content_type.contains("text/event-stream") {
            // A streaming reply may carry progress notifications before the
            // final result, so it is read on its own thread and `recv_line_timeout`
            // waits for whichever frame the caller needs.
            let tx = self._tx.clone();
            std::thread::Builder::new()
                .name("mcp-http-sse".into())
                .spawn(move || {
                    let mut parser = EventParser::new();
                    let mut reader = BufReader::new(resp);
                    loop {
                        let mut buf = String::new();
                        match reader.read_line(&mut buf) {
                            Ok(0) => {
                                if let Some(event) = parser.finish() {
                                    push_frame(&tx, event);
                                }
                                return;
                            }
                            Ok(_) => {
                                let line = buf.trim_end_matches(['\n', '\r']);
                                if let Some(event) = parser.push_line(line) {
                                    if !push_frame(&tx, event) {
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "mcp: streamable HTTP event stream ended with an error");
                                return;
                            }
                        }
                    }
                })
                .map_err(|e| anyhow::anyhow!("mcp: spawning the stream reader failed: {e}"))?;
            return Ok(());
        }

        // Plain JSON: one reply, or a batch array carrying several frames.
        let body = resp.text().unwrap_or_default();
        let body = body.trim();
        if body.is_empty() {
            return Ok(());
        }
        match serde_json::from_str::<Value>(body) {
            Ok(Value::Array(items)) => {
                for item in items {
                    self.queued.push_back(item.to_string());
                }
            }
            Ok(_) => self.queued.push_back(body.to_string()),
            Err(e) => {
                anyhow::bail!(
                    "mcp: the streamable HTTP reply was not JSON ({e}): {}",
                    excerpt(body, 200)
                )
            }
        }
        Ok(())
    }

    fn set_protocol_version(&mut self, version: &str) {
        let version = version.trim();
        if version.is_empty() {
            return;
        }
        *lock(&self.protocol_version) = version.to_string();
    }

    fn set_request_timeout(&mut self, timeout: Duration) {
        // A zero deadline would make every POST fail instantly; the session
        // already clamps its own timeouts to at least 1 ms.
        self.post_timeout = timeout.max(Duration::from_millis(1));
    }

    fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
        self.recv_line_timeout(super::RECV_TIMEOUT)
    }

    fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
        if let Some(frame) = self.queued.pop_front() {
            return Ok(Some(frame));
        }
        // A plain JSON reply was already read in `send_line`, so whatever is left
        // is either a streamed frame or one bounded wait that ends at `timeout`.
        match self.rx.recv_timeout(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(RecvTimeoutError::Timeout) => Err(TransportError::timeout(timeout).into()),
            // Only reachable after this struct was dropped; the session is being
            // torn down, so reporting the end is correct.
            Err(RecvTimeoutError::Disconnected) => Ok(None),
        }
    }
}

/// True for the statuses a server uses to say "your session is gone".
fn session_expired(status: u16) -> bool {
    status == 404 || status == 410
}

/// Forward one SSE frame if it carries JSON. Returns false when the receiver is
/// gone (the session was dropped).
fn push_frame(tx: &Sender<String>, event: super::events::Event) -> bool {
    if event.name() != "message" {
        tracing::debug!(event = %event.name(), "mcp: ignoring a non-message SSE event");
        return true;
    }
    let data = event.data.trim();
    if data.is_empty() {
        return true;
    }
    if serde_json::from_str::<Value>(data).is_err() {
        tracing::warn!(payload = %excerpt(data, 200), "mcp: ignoring a non-JSON HTTP event payload");
        return true;
    }
    tx.send(data.to_string()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_expiry_statuses_are_recognised() {
        assert!(session_expired(404));
        assert!(session_expired(410));
        assert!(!session_expired(400));
        assert!(!session_expired(500));
    }

    #[test]
    fn an_empty_url_is_rejected() {
        let err = match StreamableHttpTransport::connect(" ") {
            Ok(_) => panic!("an empty URL must be rejected"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("needs a URL"), "{err}");
    }
}
