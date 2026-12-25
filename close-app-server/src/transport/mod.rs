//! The transport abstraction, plus an in-memory implementation for tests.
//!
//! # Contract
//!
//! A transport moves [`ServerMessage`] out and [`ClientMessage`] in. It never
//! reorders, deduplicates or inspects: ordering is a protocol property, so a
//! transport that shuffled messages would break the `seq` guarantee documented in
//! [`crate::event`].
//!
//! # Back-pressure policy
//!
//! The outbound side is **bounded**, because an unbounded queue turns a slow
//! client into an out-of-memory kill. [`DEFAULT_BUFFER_CAPACITY`] messages is the
//! default; a caller that knows its traffic may pick another size with
//! [`MemoryTransport::with_capacity`]. When the buffer is full the configured
//! [`Overflow`] policy decides:
//!
//! * [`Overflow::Reject`] (default) fails the send with
//!   [`TransportError::Backpressure`]. The kernel then waits for the client to
//!   drain before producing more events, so nothing is lost and the transcript
//!   stays complete. This is the only safe policy for
//!   [`crate::ServerMessage::TurnFinished`]: a dropped "the turn ended" event
//!   leaves the UI spinning forever.
//! * [`Overflow::DropOldest`] discards the oldest queued message and reports the
//!   drop through [`MemoryTransport::dropped`]. It is for lossy traffic only
//!   (`message_delta` chunks, which the front end can re-request), and a front end
//!   notices the hole by comparing `seq` values.
//!
//! Whichever policy is chosen, a send either returns `Ok(())` meaning "the
//! message is queued in order" or an error meaning "the message was not queued".
//! There is no partial state.

use std::collections::VecDeque;

use crate::{ClientMessage, ServerMessage};

pub mod line;
pub mod sse;

/// Why a transport could not carry a message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// The peer is gone; nothing more can be sent or received.
    #[error("transport is closed by the peer")]
    Closed,
    /// The send buffer is full and the policy is [`Overflow::Reject`].
    #[error("send buffer is full ({capacity} messages); the reader must drain before more events are produced")]
    Backpressure {
        /// The configured capacity, quoted so the caller can size its retry.
        capacity: usize,
    },
    /// A frame arrived that is not a valid message.
    #[error("malformed message frame: {message}")]
    Malformed {
        /// Parser or UTF-8 error text.
        message: String,
    },
    /// A message could not be encoded for the wire.
    #[error("message could not be encoded: {message}")]
    Encode {
        /// Serializer error text.
        message: String,
    },
    /// The underlying stream failed.
    ///
    /// The error is flattened into a kind plus text instead of wrapping
    /// `std::io::Error`, so this enum stays `Clone` and `PartialEq` and a test can
    /// assert on a transport failure.
    #[error("io error ({kind:?}): {message}")]
    Io {
        /// The original kind, so a caller can recognise transient failures.
        kind: std::io::ErrorKind,
        /// The original error text.
        message: String,
    },
}

impl From<std::io::Error> for TransportError {
    fn from(err: std::io::Error) -> Self {
        Self::Io {
            kind: err.kind(),
            message: err.to_string(),
        }
    }
}

/// Result alias for transport operations.
pub type Result<T> = std::result::Result<T, TransportError>;

/// The wire a session speaks over.
///
/// # Why `async fn` in the trait
///
/// The futures are awaited by the task that owns the transport and are never
/// spawned, so an extra `Send` bound would buy nothing and a boxed future would
/// cost an allocation per message. [`Transport`] is therefore used through static
/// dispatch (a generic parameter or a concrete type), not as a trait object.
#[allow(async_fn_in_trait)]
pub trait Transport {
    /// Queue one message for the peer, preserving call order.
    ///
    /// Returns once the message is handed to the transport, not when the peer has
    /// read it, except that a full buffer fails immediately under
    /// [`Overflow::Reject`].
    async fn send(&mut self, msg: ServerMessage) -> Result<()>;

    /// Read the next command the peer sent.
    ///
    /// `Ok(None)` means the input stream ended: the peer closed the connection, or
    /// the in-memory queue is empty (check [`MemoryTransport::is_closed`] to tell
    /// the two apart).
    async fn recv(&mut self) -> Result<Option<ClientMessage>>;
}

/// Default number of queued outbound messages before back-pressure applies.
///
/// Sized for a burst of streaming deltas between two UI frames, not for a whole
/// transcript: anything larger only delays the moment the kernel learns it is
/// running ahead of its reader.
pub const DEFAULT_BUFFER_CAPACITY: usize = 1024;

/// What a transport does when the outbound buffer is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    /// Fail the send so the producer slows down. Lossless.
    Reject,
    /// Drop the oldest queued message. Lossy, for streaming deltas only.
    DropOldest,
}

/// A transport backed by two in-memory queues.
///
/// It exists so that tests (and, later, in-process front ends) can drive the
/// protocol without sockets or pipes: the server sends into `outbound` and reads
/// from `inbound`, and a test plays the client by calling
/// [`MemoryTransport::queue_client`] and [`MemoryTransport::pop_outbound`].
#[derive(Clone, Debug)]
pub struct MemoryTransport {
    outbound: VecDeque<ServerMessage>,
    inbound: VecDeque<ClientMessage>,
    capacity: usize,
    overflow: Overflow,
    dropped: u64,
    closed: bool,
}

impl MemoryTransport {
    /// A transport with [`DEFAULT_BUFFER_CAPACITY`] and [`Overflow::Reject`].
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_BUFFER_CAPACITY)
    }

    /// A transport with an explicit capacity and [`Overflow::Reject`].
    ///
    /// A capacity of 0 is raised to 1: a zero-length buffer could never accept the
    /// `hello_ack` and would deadlock the handshake.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_policy(capacity, Overflow::Reject)
    }

    /// A transport with an explicit capacity and overflow policy.
    pub fn with_policy(capacity: usize, overflow: Overflow) -> Self {
        Self {
            outbound: VecDeque::new(),
            inbound: VecDeque::new(),
            capacity: capacity.max(1),
            overflow,
            dropped: 0,
            closed: false,
        }
    }

    /// Play the client: queue a command for the server to read.
    pub fn queue_client(&mut self, msg: ClientMessage) {
        self.inbound.push_back(msg);
    }

    /// Play the client: take the oldest message the server sent.
    pub fn pop_outbound(&mut self) -> Option<ServerMessage> {
        self.outbound.pop_front()
    }

    /// How many messages are waiting to be read by the client.
    pub fn outbound_len(&self) -> usize {
        self.outbound.len()
    }

    /// How many messages [`Overflow::DropOldest`] discarded.
    ///
    /// Non-zero is a signal for the session to log a gap; the front end sees the
    /// same gap as a jump in `seq`.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Mark the peer as gone: sends fail and the session should stop.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Whether [`Self::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

impl Default for MemoryTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for MemoryTransport {
    async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        if self.outbound.len() >= self.capacity {
            match self.overflow {
                Overflow::Reject => {
                    return Err(TransportError::Backpressure {
                        capacity: self.capacity,
                    })
                }
                Overflow::DropOldest => {
                    if self.outbound.pop_front().is_some() {
                        self.dropped += 1;
                    }
                }
            }
        }
        self.outbound.push_back(msg);
        Ok(())
    }

    async fn recv(&mut self) -> Result<Option<ClientMessage>> {
        Ok(self.inbound.pop_front())
    }
}
