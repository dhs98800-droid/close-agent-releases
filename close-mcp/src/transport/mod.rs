//! The transport layer: how JSON-RPC frames reach an MCP server.
//!
//! MCP has had three transports. All three are implemented here and they share
//! one trait (Transport) so nothing above this layer knows which one is in use:
//!
//! | transport | protocol revision | wire shape |
//! |---|---|---|
//! | StdioTransport | every revision | newline-delimited JSON over a child process |
//! | SseTransport | 2024-11-05 (deprecated by 2025-03-26) | GET event stream + POST messages endpoint |
//! | StreamableHttpTransport | 2025-03-26 and 2025-06-18 | one endpoint, JSON **or** SSE reply to each POST |
//!
//! # Timeouts
//!
//! Every blocking operation is bounded; an MCP server that stops answering can
//! never park an agent turn forever.
//!
//! * STREAM_IDLE_TIMEOUT (5 min) -- the longest a single server-to-client stream
//!   may stay open. A stream that reaches it is reported as lost and, for SSE,
//!   reconnected. It is a hard ceiling rather than an idle timer because the
//!   blocking HTTP client offers no per-read deadline.
//! * DEFAULT_CONNECT_TIMEOUT (10 s) -- spawn plus first handshake byte for stdio,
//!   TCP plus first event for SSE.
//! * RECV_TIMEOUT (120 s) -- the default deadline for one inbound frame. The
//!   session passes its own per-request value instead; see
//!   crate::session::ServerTimeouts.
//!
//! # Reconnection
//!
//! Only SseTransport reconnects: the HTTP+SSE revision assumes the server keeps a
//! GET stream open, so a dropped stream is normal and is retried with
//! exponential backoff (ReconnectPolicy: 5 attempts, 250 ms doubling to 8 s).
//! A Streamable HTTP reply stream is scoped to one request, so its end means
//! "that request is finished", not "reconnect".

pub mod events;
mod http;
mod sse;
mod stdio;

pub use events::{Event, EventParser};
pub use http::StreamableHttpTransport;
pub use sse::{ReconnectPolicy, SseTransport, DEFAULT_CONNECT_TIMEOUT};
pub use stdio::StdioTransport;

use std::time::Duration;

/// A server-to-client event stream that stays silent for this long is considered
/// dead (and, for SSE, reconnected). Reset by any byte, including keep-alive
/// comments.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Default budget for one inbound frame when the caller does not say otherwise.
pub const RECV_TIMEOUT: Duration = Duration::from_secs(120);

/// Marker in the error text of a reply whose streamable-HTTP session the server
/// has forgotten (`404`/`410` on a session-bearing request). The transport
/// cannot recover on its own - the MCP session must be re-initialized first -
/// so it names the marker and the client reacts to it (MCP-005). One constant
/// for both ends, so the producer and the consumer cannot drift apart.
pub const SESSION_EXPIRED_MARKER: &str = "session expired";

/// True when `reason` says the server-side session must be re-established.
pub fn is_session_expired(reason: &str) -> bool {
    reason.contains(SESSION_EXPIRED_MARKER)
}

/// Out-of-band shutdown handle returned by Transport::teardown.
///
/// Transports are owned by the session thread, which may be blocked inside a
/// read; this closure lets the owner unblock it (kill the child, flag the SSE
/// reader) without touching the transport object itself.
pub type Teardown = Box<dyn Fn() + Send + Sync>;

/// A framed bidirectional message pipe: one JSON-RPC message per line.
///
/// Implementations must be Send because the client moves them onto its
/// dispatcher thread.
pub trait Transport: Send {
    /// Send one already-serialized JSON-RPC message.
    fn send_line(&mut self, line: &str) -> anyhow::Result<()>;

    /// Wait (indefinitely) for one inbound line. Ok(None) means clean EOF.
    fn recv_line(&mut self) -> anyhow::Result<Option<String>>;

    /// Wait at most `timeout` for one inbound line.
    ///
    /// The default implementation ignores the deadline and delegates to
    /// recv_line, which is correct for in-memory transports whose reads never
    /// block. The real transports override it so the dispatcher can interleave
    /// outbound work with inbound frames.
    fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
        let _ = timeout;
        self.recv_line()
    }

    /// State the protocol revision this session settled on.
    ///
    /// Streamable HTTP sends it as the `MCP-Protocol-Version` header; stdio and
    /// HTTP+SSE have no equivalent field, so the default does nothing. Called by
    /// the session right after a successful handshake, before any later request.
    fn set_protocol_version(&mut self, version: &str) {
        let _ = version;
    }

    /// Bound the next transport-level send (for example an HTTP POST) by
    /// `timeout`, so a blocking transport never waits longer than the request
    /// that issued the frame. The default is a no-op for transports whose sends
    /// are already non-blocking/bounded.
    fn set_request_timeout(&mut self, timeout: Duration) {
        let _ = timeout;
    }

    /// A best-effort way to unblock a reader on another thread.
    ///
    /// None (the default) means "dropping me is enough".
    fn teardown(&self) -> Option<Teardown> {
        None
    }
}

/// A transport-level failure, kept distinct from protocol-level errors so
/// callers can tell "the server is still working" from "the server went away"
/// from "the server refused us".
#[derive(Debug)]
pub enum TransportError {
    /// No frame arrived within the deadline. Retryable.
    Timeout { waited_ms: u64 },
    /// The stream ended (EOF, closed socket, child process exit).
    Closed { reason: String },
    /// The stream ended and the reconnection budget is used up.
    StreamLost { reason: String },
    /// The server answered with a non-2xx HTTP status.
    Http { status: u16, body: String },
}

impl TransportError {
    /// Convenience constructor for a closed stream with a readable reason.
    pub fn closed(reason: impl Into<String>) -> Self {
        Self::Closed { reason: reason.into() }
    }

    /// Convenience constructor for a timeout that waited for `waited`.
    pub fn timeout(waited: Duration) -> Self {
        Self::Timeout { waited_ms: waited.as_millis().min(u64::MAX as u128) as u64 }
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Timeout { waited_ms } => write!(
                f,
                "timed out after {}s waiting for the server (still running? raise the timeout or check the server)",
                *waited_ms as f64 / 1000.0
            ),
            TransportError::Closed { reason } => write!(f, "connection closed: {reason}"),
            TransportError::StreamLost { reason } => write!(f, "event stream lost: {reason}"),
            TransportError::Http { status, body } => {
                write!(f, "server returned HTTP {status}")?;
                if !body.is_empty() {
                    write!(f, " ({body})")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for TransportError {}

/// True when `e` is (or wraps) a read deadline rather than a real failure.
///
/// The dispatcher uses this to keep waiting instead of tearing the session down.
pub fn is_timeout(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<TransportError>(), Some(TransportError::Timeout { .. }))
}

/// A short, single-line excerpt of a body for error messages.
pub(crate) fn excerpt(body: &str, max: usize) -> String {
    let one_line = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut out: String = one_line.chars().take(max).collect();
    out.push_str("...");
    out
}
