//! The App Server protocol: the event and command vocabulary shared by the Close
//! Agent kernel and every front end (desktop shell, CLI, editor integrations).
//!
//! The crate is deliberately free of kernel dependencies so that a front end can
//! depend on the wire format alone. It contains four things:
//!
//! * [`event`] - [`ServerMessage`]: the events the kernel emits. A turn is
//!   bracketed by `turn_started` and `turn_finished` and is numbered by a per-turn
//!   `seq`.
//! * [`command`] - [`ClientMessage`]: what a front end may ask for
//!   (`start_turn`, `cancel_turn`, `approve_tool`, `set_mode`, `shutdown`) plus the
//!   opening `hello`.
//! * [`protocol`] - [`PROTOCOL_VERSION`] and the `hello` / `hello_ack` handshake.
//! * [`transport`] - the [`Transport`] trait with an in-memory implementation for
//!   tests and a newline-delimited stdin/stdout implementation.
//! * [`server`] - [`Server`], the loop that ties the two together: handshake,
//!   dispatch, ordered event forwarding, back-pressure and graceful shutdown.
//!
//! # Protocol versioning
//!
//! [`PROTOCOL_VERSION`] is this build's version, in `major.minor` form. **A major
//! mismatch is fatal**: the handshake answers with a protocol error whose message
//! names both versions, and the session closes. A minor mismatch is normal and
//! negotiates down to the lower minor, because a minor bump may only add optional
//! fields or new message tags.
//!
//! # Field compatibility
//!
//! Within one major version this crate promises, in both directions:
//!
//! 1. **No tag is ever renamed or removed.** [`ServerMessage`] and
//!    [`ClientMessage`] are closed sets; a peer that meets an unknown tag reports
//!    an error instead of guessing.
//! 2. **No field is ever removed or changes meaning.** New fields are optional and
//!    skip serialization when absent, so an older peer parses a newer message.
//! 3. **A field's presence rule is stable.** A field that is optional today is
//!    never made required while the major stays the same; that would break a peer
//!    that never learned to send it.
//!
//! Anything that cannot satisfy all three is a major bump.
//!
//! # Back-pressure
//!
//! Transports bound their outbound queue and tell the producer when it is full
//! instead of growing without limit: the default policy fails the send with
//! [`transport::TransportError::Backpressure`], the alternative drops the oldest
//! message and lets the front end notice the hole through `seq`. The details, and
//! which policy is safe for which event, are in [`transport`].
//!
//! # Example
//!
//! ```
//! use close_app_server::{AgentMode, ServerMessage, TurnEndReason, TurnStream};
//!
//! let mut turn = TurnStream::new("turn-1", AgentMode::Do);
//! assert!(matches!(
//!     turn.turn_started().expect("first event"),
//!     ServerMessage::TurnStarted { seq: 1, .. }
//! ));
//! turn.delta("hello").expect("open turn");
//! let last = turn.finish(TurnEndReason::Completed).expect("open turn");
//! assert!(last.is_terminal());
//! ```

pub mod approval;
pub mod capability;
pub mod command;
pub mod error;
pub mod event;
pub mod protocol;
pub mod server;
pub mod state;
pub mod transport;

pub use approval::{
    args_digest, ApprovalBroker, ApprovalDecision, PendingApproval, RespondOutcome,
};
pub use capability::{capabilities, Capability};
pub use command::{AgentMode, ClientMessage, CommandError, Decision};
pub use error::{ErrorCode, ProtocolError};
pub use event::{
    CompactLevel, Plan, PlanError, PlanItem, PlanStatus, ServerMessage, SessionSummary, StreamError,
    ToolCallArgs, ToolOutcome, TurnEndReason, TurnStream, TOOL_ARGS_FULL_CHARS,
    TOOL_ARGS_PREVIEW_CHARS, TOOL_RESULT_TEXT_CHARS,
};
pub use protocol::{
    negotiate, HandshakeError, ProtocolVersion, VersionParseError, PROTOCOL_VERSION,
};
pub use server::{
    BackpressurePolicy, EventSink, Handler, HandlerError, IgnoreCommands, RecordingHandler,
    Server, ServerError, ServerOptions, ServerStats, SinkClosed,
};
pub use state::{
    BeginOutcome, CancelOutcome, EventLog, Replay, SessionState, TurnRegistry,
};
pub use transport::{
    line::LineTransport, MemoryTransport, Overflow, Transport, TransportError,
    DEFAULT_BUFFER_CAPACITY,
};
