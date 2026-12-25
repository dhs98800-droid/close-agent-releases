//! The server loop: it drives a [Transport], performs the `hello` handshake,
//! dispatches commands to a [Handler], and forwards the events the handler
//! produces back to the front end.
//!
//! # Structure
//!
//! One [Server] owns exactly one transport, so it serves **one connection**.
//! Multi-connection serving is not a feature of this type: a front end that wants
//! two clients spawns two [Server] values over two transports, and they share no
//! state (there is no global). See [Server] for the loop shape.
//!
//! Events travel from the handler to the writer through a bounded
//! [tokio::sync::mpsc] channel. That decoupling is what lets a handler emit
//! events from a spawned task while the loop is still reading commands: the
//! handler is handed an [EventSink] (a cheap, `Clone` sender) and the loop drains
//! the receiver after every command - and, crucially, *while* a command's handler
//! is running, so a handler that emits more than the queue holds cannot wait for a
//! drain that would only happen after it returned.
//!
//! # Ordering
//!
//! A single mpsc channel is FIFO and the loop has exactly one writer, so events
//! reach the transport in the order the handler produced them. Nothing here
//! reorders, and nothing here rewrites the handler's `seq`: the per-turn sequence
//! number is the handler's contract (see [crate::event]), and a loop that
//! renumbered messages would hide the very gaps the protocol asks a front end to
//! detect.
//!
//! # Handshake
//!
//! The first message on a connection must be `hello`. Until it succeeds every
//! other command is refused with an `error` event carrying
//! [HANDSHAKE_REQUIRED] and the session stays open, so a client that pipelined a
//! request before reading `hello_ack` can retry instead of reconnecting. A major
//! version mismatch answers with the protocol error from
//! [crate::HandshakeError::into_message] and then closes the session: the peer
//! cannot be spoken to at all.
//!
//! # Back-pressure policy
//!
//! The outbound buffer of a transport is bounded (see [crate::transport]). When it
//! is full the transport either blocks inside `send` (a real pipe or socket does
//! this) or reports [crate::TransportError::Backpressure] (the in-memory and test
//! transports do). The reported case is governed by [BackpressurePolicy]:
//!
//! * [BackpressurePolicy::Block] re-tries the same message, yielding to the
//!   runtime between attempts, up to `max_retries` times. Ordering is untouched
//!   and nothing is lost; exhausting the budget is a fatal
//!   [ServerError::Backpressure], because silently dropping a
//!   `turn_finished` would leave the front end spinning forever.
//! * [BackpressurePolicy::DropAndCount] discards the message and increments
//!   [ServerStats::events_dropped]. It is for lossy traffic only (streaming
//!   deltas), and the front end notices the hole by comparing `seq`.
//!
//! # Shutdown
//!
//! `shutdown` closes the event channel, flushes every message the handler had
//! already produced, and returns `Ok(())`. Commands still queued behind it are
//! never read, which is the point: "stop taking new work" is observable, not a
//! timing accident.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;

use crate::approval::RespondOutcome;
use crate::error::ErrorCode;
use crate::protocol::negotiate;
use crate::state::{BeginOutcome, CancelOutcome, Replay, SessionState};
use crate::transport::{Transport, TransportError};
use crate::{ClientMessage, ProtocolError, ProtocolVersion, ServerMessage};

/// The `code` of the error a command gets before the handshake succeeded.
pub const HANDSHAKE_REQUIRED: &str = "handshake_required";
/// The `code` of the error a second `hello` gets.
pub const ALREADY_HANDSHAKED: &str = "already_handshaked";
/// The `code` of the error a malformed command gets.
pub const INVALID_COMMAND: &str = "invalid_command";

/// Result alias for the server loop.
pub type Result<T> = std::result::Result<T, ServerError>;

/// Why the loop stopped with an error.
///
/// A handler failure is **not** in here: it becomes an `error` event so one bad
/// command cannot take the session down. Only conditions under which nothing can
/// be delivered at all end the loop.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ServerError {
    /// The transport itself failed, either reading or writing.
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// The outbound buffer stayed full for the whole retry budget.
    #[error(
        "send buffer stayed full ({capacity} messages) for {attempts} retries; the event was not delivered"
    )]
    Backpressure {
        /// How many times the same message was retried.
        attempts: u32,
        /// The buffer capacity the transport reported.
        capacity: usize,
    },
}

/// What to do when a transport reports that its outbound buffer is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackpressurePolicy {
    /// Retry the same message, yielding between attempts. Lossless.
    ///
    /// `max_retries` of 0 means "fail on the first report", which is the strictest
    /// setting and still never loses a message silently.
    Block {
        /// How many extra attempts before giving up.
        max_retries: u32,
    },
    /// Drop the message and count it in [ServerStats::events_dropped]. Lossy.
    DropAndCount,
}

impl Default for BackpressurePolicy {
    fn default() -> Self {
        Self::Block { max_retries: 64 }
    }
}

impl BackpressurePolicy {
    /// Whether this policy keeps every message.
    pub fn is_lossless(&self) -> bool {
        matches!(self, Self::Block { .. })
    }
}

impl fmt::Display for BackpressurePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Block { max_retries } => write!(f, "block({max_retries})"),
            Self::DropAndCount => f.write_str("drop_and_count"),
        }
    }
}

/// How a [Server] is configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerOptions {
    /// How many produced-but-unsent events may queue before the handler's
    /// [EventSink::emit] blocks (it is a bounded channel).
    pub queue_capacity: usize,
    /// What to do when the transport reports back-pressure.
    pub policy: BackpressurePolicy,
    /// v3.0.3 B-07: how often the loop sweeps expiring approvals.
    ///
    /// The broker has always been fail-closed, but only when someone ASKED it
    /// for the deadline (`expire`), so a host that never scanned left the call
    /// parked forever. The server now scans on its own, five seconds apart, and
    /// emits the terminal event with `detail: "approval_timeout"` exactly once
    /// per approval. Tests shorten this; nothing else should need to.
    pub approval_tick: std::time::Duration,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            queue_capacity: crate::transport::DEFAULT_BUFFER_CAPACITY,
            policy: BackpressurePolicy::default(),
            approval_tick: std::time::Duration::from_secs(5),
        }
    }
}

/// What the loop did, readable after [Server::run] returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerStats {
    /// Commands read from the transport, including `hello` and `shutdown`.
    pub commands_received: usize,
    /// Commands refused before reaching the handler.
    pub commands_rejected: usize,
    /// Events successfully handed to the transport.
    pub events_sent: usize,
    /// Events discarded by [BackpressurePolicy::DropAndCount].
    pub events_dropped: usize,
    /// Handler calls that returned an error.
    pub handler_errors: usize,
    /// Events replayed for a `resume`.
    pub events_replayed: usize,
    /// v3.0.3 B-07: approvals the server itself denied at their deadline.
    pub approvals_expired: usize,
    /// Second `turn_finished` events for a turn that already closed.
    pub duplicate_terminals_dropped: usize,
}

/// Why a handler call failed.
///
/// The code is stable and machine-readable; the message is for a human. Both end
/// up in [ServerMessage::Error], never in a panic.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct HandlerError {
    /// Stable machine-readable code, e.g. `turn_already_running`.
    pub code: String,
    /// Human-readable explanation.
    pub message: String,
    /// Whether retrying the same command could succeed.
    pub retryable: bool,
}

impl HandlerError {
    /// A non-retryable failure.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
        }
    }

    /// A failure the caller may retry.
    pub fn retryable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: true,
        }
    }
}

/// The channel closed under the handler, because the session is shutting down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the event channel is closed; the session is shutting down")]
pub struct SinkClosed;

/// A handler's handle on the event stream.
///
/// Clone it and move a clone into a spawned task to stream events while the loop
/// keeps reading commands. `emit` is ordered and bounded: when the queue is full
/// it waits for the loop to drain, which is the natural back-pressure a fast
/// producer should feel before it produces more.
#[derive(Clone, Debug)]
pub struct EventSink {
    tx: mpsc::Sender<ServerMessage>,
}

impl EventSink {
    /// Queue one event for the front end.
    ///
    /// Fails only when the session is shutting down, at which point the handler
    /// should stop producing rather than lose track of its own state.
    pub async fn emit(&self, message: ServerMessage) -> std::result::Result<(), SinkClosed> {
        self.tx.send(message).await.map_err(|_| SinkClosed)
    }

    /// Queue one event without waiting.
    ///
    /// Returns `Ok(false)` when the queue is full and the event was **not**
    /// queued, and `Err(SinkClosed)` when the session is closing. A streaming
    /// handler that would rather batch than block uses this and retries later.
    pub fn try_emit(&self, message: ServerMessage) -> std::result::Result<bool, SinkClosed> {
        match self.tx.try_send(message) {
            Ok(()) => Ok(true),
            Err(mpsc::error::TrySendError::Full(_)) => Ok(false),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(SinkClosed),
        }
    }
}

/// What a command handler must implement.
///
/// The handler never sees the transport and never performs IO ordering: it
/// receives a validated command and an [EventSink], and returns `Result<(),
/// HandlerError>`. Everything it emits is forwarded in the order it emitted it.
///
/// `hello` and `shutdown` are handled by [Server] itself and are never delivered
/// here; a handler therefore never has to re-implement the handshake.
#[allow(async_fn_in_trait)]
pub trait Handler {
    /// Act on one command, emitting its events through `sink`.
    async fn handle(
        &mut self,
        command: ClientMessage,
        sink: EventSink,
    ) -> std::result::Result<(), HandlerError>;
}

/// A handler that does nothing, for a server that only needs the protocol layer.
#[derive(Clone, Copy, Debug, Default)]
pub struct IgnoreCommands;

impl Handler for IgnoreCommands {
    async fn handle(
        &mut self,
        _command: ClientMessage,
        _sink: EventSink,
    ) -> std::result::Result<(), HandlerError> {
        Ok(())
    }
}

/// A command-handling server loop.
///
/// ```no_run
/// # use close_app_server::server::{IgnoreCommands, Server};
/// # use close_app_server::MemoryTransport;
/// # async fn demo() {
/// let mut server = Server::new(MemoryTransport::new(), IgnoreCommands);
/// server.run().await.expect("loop");
/// # }
/// ```
///
/// The loop is strictly sequential: read one command, run the handler to
/// completion, then flush the events it produced. Sequential dispatch is what
/// makes a per-turn `seq` reproducible, and it is why one slow handler delays the
/// next command instead of interleaving two transcripts.
#[derive(Debug)]
pub struct Server<T: Transport, H: Handler> {
    transport: T,
    handler: H,
    options: ServerOptions,
    rx: mpsc::Receiver<ServerMessage>,
    sink: EventSink,
    handshaked: bool,
    negotiated: Option<ProtocolVersion>,
    state: Arc<SessionState>,
    stats: ServerStats,
    /// v3.0.5 (B-09): the ONE session this server serves, by name.
    ///
    /// None means "the host did not name it". A resume that names a session is
    /// then refused instead of silently honoured: the server cannot prove it is
    /// the session the client means, and the old accept-and-ignore behaviour let
    /// a multi-session client believe otherwise.
    served_session: Option<String>,
}

impl<T: Transport, H: Handler> Server<T, H> {
    /// A server with [ServerOptions::default] and a fresh session state.
    pub fn new(transport: T, handler: H) -> Self {
        Self::with_options(transport, handler, ServerOptions::default())
    }

    /// A server with an explicit queue capacity, policy and fresh session state.
    pub fn with_options(transport: T, handler: H, options: ServerOptions) -> Self {
        Self::with_state(transport, handler, options, Arc::new(SessionState::default()))
    }

    /// A server sharing an existing [SessionState].
    ///
    /// Share one state between the servers of one session: that is what makes
    /// `resume`, duplicate starts and "cancelled once" survive a reconnect.
    pub fn with_state(
        transport: T,
        handler: H,
        options: ServerOptions,
        state: Arc<SessionState>,
    ) -> Self {
        let capacity = options.queue_capacity.max(1);
        let (tx, rx) = mpsc::channel(capacity);
        Self {
            transport,
            handler,
            options,
            rx,
            sink: EventSink { tx },
            handshaked: false,
            negotiated: None,
            state,
            stats: ServerStats::default(),
            served_session: None,
        }
    }

    /// v3.0.5 (B-09): name the session this server serves.
    ///
    /// Only a named server may accept a resume that carries a session; an
    /// unnamed one refuses it, because "which session is this" would otherwise
    /// be a guess.
    pub fn with_session(mut self, session: impl Into<String>) -> Self {
        let name = session.into();
        self.served_session = if name.trim().is_empty() {
            None
        } else {
            Some(name)
        };
        self
    }

    /// Whether the handshake succeeded.
    pub fn is_handshaked(&self) -> bool {
        self.handshaked
    }

    /// What the loop has done so far.
    pub fn stats(&self) -> ServerStats {
        self.stats
    }

    /// The configured policy.
    pub fn policy(&self) -> BackpressurePolicy {
        self.options.policy
    }

    /// The transport, for a test that wants to read what was written.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Consume the server, returning its transport and handler.
    pub fn into_parts(self) -> (T, H) {
        (self.transport, self.handler)
    }

    /// Run until `shutdown` or the transport closes.
    ///
    /// Returns `Ok(())` for both of those (a peer closing the connection is an
    /// ordinary end, not an error). Returns an error only when nothing more can be
    /// delivered: a transport failure, or a retry budget exhausted under
    /// [BackpressurePolicy::Block].
    pub async fn run(&mut self) -> Result<()> {
        // v3.0.3 B-07: the approval tick.
        //
        // A wall clock the SERVER owns. The broker was already fail-closed, but
        // a host that never called `expire` left the call parked forever —
        // "expired" was a rule, not an event. Racing the tick against the read
        // is why `Transport::recv` is now required to be cancellation-safe (a
        // dropped future must not eat half a frame); see the trait's docs.
        //
        // `biased` keeps the sweep first, so a flood of commands cannot starve
        // it. A zero period would panic inside Interval — clamp instead, an
        // eager test tick is harmless.
        let mut ticker = tokio::time::interval(self.options.approval_tick.max(
            std::time::Duration::from_millis(1),
        ));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let command = tokio::select! {
                biased;
                _ = ticker.tick() => {
                    self.sweep_expired_approvals().await?;
                    continue;
                }
                received = self.transport.recv() => match received {
                    Ok(Some(command)) => command,
                    Ok(None) => {
                        // The peer closed the connection: an ordinary end, not a
                        // command. Whatever the handler already produced still goes
                        // out before the session stops.
                        self.flush_all().await?;
                        return Ok(());
                    }
                    Err(err) => return Err(ServerError::Transport(err)),
                },
            };
            self.stats.commands_received += 1;

            match command {
                ClientMessage::Hello {
                    id,
                    protocol_version,
                    ..
                } => {
                    let request_id = id.clone();
                    if self.handshaked {
                        self.reject(
                            ErrorCode::AlreadyHandshaked,
                            "hello was already accepted",
                            request_id,
                            None,
                        )
                        .await?;
                    } else {
                        match negotiate(protocol_version) {
                            Ok(mut ack) => {
                                if let ServerMessage::HelloAck {
                                    protocol_version, ..
                                } = &ack
                                {
                                    self.negotiated = Some(*protocol_version);
                                }
                                ack.set_request_id(request_id);
                                self.send_event(ack).await?;
                                self.handshaked = true;
                            }
                            Err(err) => {
                                // The majors do not match: there is no session to
                                // keep, only an explanation to deliver.
                                let mut message = err.into_message();
                                message.set_request_id(request_id);
                                self.send_event(message).await?;
                                self.flush_all().await?;
                                return Ok(());
                            }
                        }
                    }
                }
                ClientMessage::Shutdown { id } => {
                    // v3.0.5 (B-10): shutdown ACKS before it closes.
                    //
                    // It used to return without a word, so a client that sent a
                    // correlation id never learned whether the server had seen
                    // it or the write had simply been dropped on a closing
                    // socket. The ack travels on the normal channel, so the
                    // existing flush is what makes it reach the peer.
                    if let Some(id) = id.filter(|v| !v.trim().is_empty()) {
                        self.ack("shutdown", None, false, Some(id)).await?;
                    }
                    // Stop reading; hand over what was already produced.
                    self.flush_all().await?;
                    return Ok(());
                }
                other => {
                    let request_id = other.request_id().map(str::to_string);
                    if !self.handshaked {
                        self.reject(
                            ErrorCode::HandshakeRequired,
                            format!(
                                "command {} arrived before hello; send hello first",
                                other.tag()
                            ),
                            request_id,
                            turn_of(&other),
                        )
                        .await?;
                    } else if matches!(other, ClientMessage::Unknown) {
                        self.reject(
                            ErrorCode::UnknownCommand,
                            "this server does not know that command type",
                            request_id,
                            None,
                        )
                        .await?;
                    } else if let Err(err) = other.validate() {
                        self.reject(
                            ErrorCode::InvalidCommand,
                            err.to_string(),
                            request_id,
                            turn_of(&other),
                        )
                        .await?;
                    } else {
                        self.route(other, request_id).await?;
                    }
                }
            }

            self.drain_events().await?;
        }
    }

    /// v3.0.3 B-07: deny every approval whose deadline has passed, close its
    /// turn, and say so ONCE.
    ///
    /// Exactly-once is the broker's doing, not this loop's: `expire` marks the
    /// decision before returning it, so the next sweep sees nothing to do and a
    /// late `approval_response` is answered as a duplicate of that deny. The
    /// terminal event carries `detail: "approval_timeout"` — a stable extra
    /// fact, so no new `reason` value breaks an older parser.
    async fn sweep_expired_approvals(&mut self) -> Result<()> {
        let expired = self.state.expire_approvals(now_ms());
        for pending in expired {
            let turn_id = pending.turn_id.clone();
            // The turn is over: no later start/cancel may treat it as live.
            // `finish_turn` returns false when it was already terminal, and in
            // that case the turn's terminal event has already gone out: a
            // second `turn_finished` breaks the one-event bracket every client
            // relies on (SRV-003).
            if !self.state.finish_turn(&turn_id) {
                self.stats.approvals_expired += 1;
                continue;
            }
            let seq = self.state.next_seq(&turn_id);
            let message = ServerMessage::TurnFinished {
                turn_id: turn_id.clone(),
                seq,
                reason: crate::event::TurnEndReason::Error,
                detail: Some("approval_timeout".to_string()),
            };
            self.state.record(&message);
            // No logger in this crate on purpose (it is a protocol library);
            // the count is the observable, and the host logs what it reads.
            self.stats.approvals_expired += 1;
            let _ = pending.tool; // the fact is on the wire, in the tool row
            self.send_event(message).await?;
        }
        Ok(())
    }

    /// Apply the session-level rules, then dispatch what is left.
    ///
    /// Start is idempotent, cancel is acked, approval answers are recorded before
    /// the handler sees them, and resume is answered from the ring. The handler
    /// only ever sees a command that is fresh.
    async fn route(&mut self, command: ClientMessage, request_id: Option<String>) -> Result<()> {
        match command {
            ClientMessage::StartTurn { ref turn_id, .. } => {
                let turn_id = turn_id.clone();
                let duplicate = self.state.begin_turn(&turn_id) == BeginOutcome::Duplicate;
                self.ack(
                    "start_turn",
                    Some(turn_id.clone()),
                    duplicate,
                    request_id.clone(),
                )
                .await?;
                if duplicate {
                    return Ok(());
                }
                self.dispatch(command, request_id, Some(turn_id)).await
            }
            ClientMessage::CancelTurn { ref turn_id, .. } => {
                let turn_id = turn_id.clone();
                let outcome = self.state.cancel_turn(&turn_id);
                let duplicate =
                    matches!(outcome, CancelOutcome::Repeated | CancelOutcome::Finished);
                self.ack(
                    "cancel_turn",
                    Some(turn_id.clone()),
                    duplicate,
                    request_id.clone(),
                )
                .await?;
                match outcome {
                    CancelOutcome::First | CancelOutcome::Unknown => {
                        self.dispatch(command, request_id, Some(turn_id)).await
                    }
                    CancelOutcome::Repeated | CancelOutcome::Finished => Ok(()),
                }
            }
            ClientMessage::ApprovalResponse {
                ref id, decision, ..
            } => {
                let id = id.clone();
                match self.state.respond_approval(&id, decision, now_ms()) {
                    RespondOutcome::Unknown => {
                        self.reject(
                            ErrorCode::ApprovalUnknown,
                            format!("no pending approval `{id}`"),
                            request_id,
                            None,
                        )
                        .await
                    }
                    RespondOutcome::Duplicate(_) => {
                        self.ack("approval_response", None, true, request_id).await
                    }
                    RespondOutcome::Expired => {
                        // The deadline already forced a deny. Acking this as
                        // accepted told the client its Allow had landed when it
                        // had not, and `approval_expired` was never sent at all
                        // (SRV-002). Answer honestly, then let the handler apply
                        // the forced deny so the turn still ends.
                        self.reject(
                            ErrorCode::ApprovalExpired,
                            format!("approval `{id}` expired before this answer arrived; the tool stays denied"),
                            request_id,
                            None,
                        )
                        .await?;
                        self.dispatch(command, None, None).await
                    }
                    RespondOutcome::Recorded(_) => {
                        self.ack("approval_response", None, false, request_id.clone())
                            .await?;
                        self.dispatch(command, request_id, None).await
                    }
                }
            }
            ClientMessage::Resume {
                session,
                turn_id,
                from_seq,
                ..
            } => {
                // v3.0.5 (B-09): this server hosts ONE session. The field used
                // to be accepted and ignored, so a multi-session client thought
                // its resume had landed on the conversation it named. Say so
                // instead: an empty field and the served session are fine,
                // anything else is refused.
                let named = session.unwrap_or_default();
                let named = named.trim();
                if !named.is_empty() && !self.serves_session(named) {
                    return self
                        .reject(
                            ErrorCode::SessionUnsupported,
                            format!(
                                "session {named} is not served by this connection; this server hosts one session"
                            ),
                            request_id,
                            Some(turn_id),
                        )
                        .await;
                }
                self.resume(turn_id, from_seq, request_id).await
            }
            other => {
                let turn_id = turn_of(&other);
                self.ack(other.tag(), turn_id.clone(), false, request_id.clone())
                    .await?;
                self.dispatch(other, request_id, turn_id).await
            }
        }
    }

    /// Answer a `resume` from the session ring.
    async fn resume(
        &mut self,
        turn_id: String,
        from_seq: u64,
        request_id: Option<String>,
    ) -> Result<()> {
        if !self.state.knows_turn(&turn_id) && !self.state.log_knows_turn(&turn_id) {
            return self
                .reject(
                    ErrorCode::UnknownTurn,
                    format!("turn `{turn_id}` was never started in this session"),
                    request_id,
                    Some(turn_id),
                )
                .await;
        }
        match self.state.replay(&turn_id, from_seq) {
            Replay::ResyncNeeded { oldest_retained } => {
                self.reject(
                    ErrorCode::ResyncNeeded,
                    format!(
                        "events before seq {oldest_retained} of turn `{turn_id}` are no longer buffered"
                    ),
                    request_id,
                    Some(turn_id),
                )
                .await
            }
            Replay::Events(events) => {
                self.ack("resume", Some(turn_id), false, request_id).await?;
                for event in events {
                    self.stats.events_replayed += 1;
                    self.send_event(event).await?;
                }
                Ok(())
            }
        }
    }

    /// Send a [ServerMessage::CommandAck], unless the peer speaks 1.0.
    ///
    /// Acks are a 1.1 tag. A 1.0 client must see exactly the stream it saw
    /// before, so the server stays silent instead of teaching it a tag it will
    /// treat as unknown.
    async fn ack(
        &mut self,
        command: &str,
        turn_id: Option<String>,
        duplicate: bool,
        request_id: Option<String>,
    ) -> Result<()> {
        if !self.supports_acks() {
            return Ok(());
        }
        self.send_event(ServerMessage::CommandAck {
            request_id,
            command: command.to_string(),
            turn_id,
            duplicate,
        })
        .await
    }

    fn supports_acks(&self) -> bool {
        self.negotiated.is_some_and(|version| version.minor >= 1)
    }

    /// v3.0.5 (B-09): may this connection resume the session the client named?
    ///
    /// Yes when the host named one and it matches. When the host named none the
    /// answer is NO - the server would be guessing, and a guess is what the old
    /// accept-and-ignore behaviour amounted to.
    fn serves_session(&self, named: &str) -> bool {
        match self.served_session.as_deref() {
            Some(served) => served == named,
            None => false,
        }
    }

    /// Run the handler for one validated command, forwarding its events *while*
    /// it runs.
    ///
    /// The handler future and the event receiver are polled together. Draining
    /// during the call is not an optimisation: the queue is bounded, so a handler
    /// that emits more than [ServerOptions::queue_capacity] events before
    /// returning would otherwise wait for a drain that cannot happen until it
    /// returns - a deadlock. Polling both is what turns a full queue into honest
    /// back-pressure on the handler instead.
    ///
    /// A handler failure becomes an `error` event (and is counted); it never
    /// propagates, because one rejected command must not end the session.
    async fn dispatch(
        &mut self,
        command: ClientMessage,
        request_id: Option<String>,
        command_turn: Option<String>,
    ) -> Result<()> {
        let sink = self.sink.clone();
        // Disjoint field borrows: the handler future may hold `handler` while the
        // loop below writes through `transport` and `stats`.
        let Server {
            handler,
            transport,
            options,
            stats,
            rx,
            state,
            ..
        } = self;

        let future = handler.handle(command, sink);
        tokio::pin!(future);

        let outcome = loop {
            tokio::select! {
                biased;
                done = &mut future => break Some(done),
                message = rx.recv() => match message {
                    Some(mut message) => {
                        // First terminal event wins; a second one is a handler bug
                        // and must not reach the client.
                        if let Some(turn_id) = message.turn_id() {
                            if message.is_terminal() && !state.finish_turn(turn_id) {
                                stats.duplicate_terminals_dropped += 1;
                                continue;
                            }
                        }
                        // Only the event that answers this command carries its id.
                        if message.turn_id().is_some()
                            && message.turn_id() == command_turn.as_deref()
                        {
                            message.set_request_id(request_id.clone());
                        }
                        state.record(&message);
                        send_message(transport, options.policy, stats, message).await?
                    }
                    // The channel is closed, so the session is ending; the handler
                    // cannot emit anything more and is abandoned with the loop.
                    None => break None,
                },
            }
        };

        match outcome {
            Some(Ok(())) | None => Ok(()),
            Some(Err(err)) => {
                stats.handler_errors += 1;
                // v3.0.5 (B-11): the domain's free-form code passes through the
                // closed table. A code this build knows survives; anything else
                // collapses to handler_error with the original text kept in the
                // message, so a front end never has to branch on a string a
                // handler invented.
                let known = ErrorCode::from_wire(&err.code);
                let (code, message) = if known.as_str() == err.code {
                    (err.code, err.message)
                } else {
                    (
                        known.as_str().to_string(),
                        format!("{}: {}", err.code, err.message),
                    )
                };
                send_message(
                    transport,
                    options.policy,
                    stats,
                    ServerMessage::Error {
                        request_id,
                        turn_id: command_turn,
                        // The server does not own the turn's counter, and the
                        // handler may already have emitted events for it; seq 0
                        // says "this is not the next number in the turn", exactly
                        // like the protocol-level errors the handshake produces.
                        seq: 0,
                        code,
                        message,
                        retryable: err.retryable,
                        hint: known.hint().map(str::to_string),
                    },
                )
                .await
            }
        }
    }

    /// Send a protocol-level refusal and count it.
    async fn reject(
        &mut self,
        code: ErrorCode,
        message: impl Into<String>,
        request_id: Option<String>,
        turn_id: Option<String>,
    ) -> Result<()> {
        self.stats.commands_rejected += 1;
        self.send_event(ProtocolError::new(code, message).into_message(request_id, turn_id))
            .await
    }

    /// Forward everything the handler has produced so far.
    async fn drain_events(&mut self) -> Result<()> {
        loop {
            match self.rx.try_recv() {
                Ok(message) => self.forward(message).await?,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
            }
        }
    }

    /// Record and send an event that did not pass through [Self::dispatch].
    ///
    /// A handler may emit from a spawned task after it returned; those events
    /// still have to enter the replay ring and still lose a duplicate terminal.
    async fn forward(&mut self, message: ServerMessage) -> Result<()> {
        if let Some(turn_id) = message.turn_id() {
            if message.is_terminal() && !self.state.finish_turn(turn_id) {
                self.stats.duplicate_terminals_dropped += 1;
                return Ok(());
            }
        }
        self.state.record(&message);
        self.send_event(message).await
    }

    /// Close the event channel and forward the backlog.
    ///
    /// Closing first is deliberate: a handler task still running cannot append to
    /// a session that is ending, so the flush is a finite, ordered suffix of what
    /// was already produced.
    async fn flush_all(&mut self) -> Result<()> {
        self.rx.close();
        while let Some(message) = self.rx.recv().await {
            self.forward(message).await?;
        }
        Ok(())
    }

    /// Send one event, applying [BackpressurePolicy] when the buffer is full.
    async fn send_event(&mut self, message: ServerMessage) -> Result<()> {
        send_message(
            &mut self.transport,
            self.options.policy,
            &mut self.stats,
            message,
        )
        .await
    }
}

/// How many times a terminal event is retried under backpressure before the
/// send is reported as a failure. Bounded so a dead peer cannot spin forever;
/// generous enough that a momentarily full buffer is not a lost turn (SRV-005).
const TERMINAL_SEND_RETRIES: u32 = 256;

/// Write one event to the transport, applying [BackpressurePolicy].
///
/// A free function rather than a method so [Server::dispatch] can hold a mutable
/// borrow of the handler while it still writes events.
async fn send_message<T: Transport>(
    transport: &mut T,
    policy: BackpressurePolicy,
    stats: &mut ServerStats,
    message: ServerMessage,
) -> Result<()> {
    let mut attempts: u32 = 0;
    loop {
        match transport.send(message.clone()).await {
            Ok(()) => {
                stats.events_sent += 1;
                return Ok(());
            }
            Err(TransportError::Backpressure { capacity }) => {
                // A terminal event is the only thing that tells the client the
                // turn is over. Dropping it under DropAndCount left that client
                // waiting forever, which is worse than backpressure (SRV-005),
                // so it is retried a bounded number of times whatever the
                // policy says.
                if message.is_terminal() {
                    if attempts >= TERMINAL_SEND_RETRIES {
                        return Err(ServerError::Backpressure { attempts, capacity });
                    }
                    attempts += 1;
                    tokio::task::yield_now().await;
                    continue;
                }
                match policy {
                    BackpressurePolicy::DropAndCount => {
                        stats.events_dropped += 1;
                        return Ok(());
                    }
                    BackpressurePolicy::Block { max_retries } => {
                        if attempts >= max_retries {
                            return Err(ServerError::Backpressure { attempts, capacity });
                        }
                        attempts += 1;
                        tokio::task::yield_now().await;
                    }
                }
            }
            Err(err) => return Err(ServerError::Transport(err)),
        }
    }
}

/// The turn a command names, when it names one.
fn turn_of(command: &ClientMessage) -> Option<String> {
    match command {
        ClientMessage::StartTurn { turn_id, .. }
        | ClientMessage::CancelTurn { turn_id, .. }
        | ClientMessage::Resume { turn_id, .. }
        | ClientMessage::SubmitTurn { turn_id, .. } => Some(turn_id.clone()),
        ClientMessage::Hello { .. }
        | ClientMessage::ApproveTool { .. }
        | ClientMessage::ApprovalResponse { .. }
        | ClientMessage::SetMode { .. }
        | ClientMessage::Shutdown { .. }
        | ClientMessage::Authenticate { .. }
        | ClientMessage::Ping { .. }
        | ClientMessage::CreateSession { .. }
        | ClientMessage::ListSessions { .. }
        | ClientMessage::Unknown => None,
    }
}

/// Wall-clock milliseconds, saturating instead of panicking before 1970.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// A handler that records the commands it saw, for tests and for a front end that
/// only needs to prove the wiring.
#[derive(Clone, Debug, Default)]
pub struct RecordingHandler {
    seen: Vec<ClientMessage>,
    script: VecDeque<ServerMessage>,
}

impl RecordingHandler {
    /// A handler that emits `script` for every command it receives.
    pub fn new(script: Vec<ServerMessage>) -> Self {
        Self {
            seen: Vec::new(),
            script: script.into(),
        }
    }

    /// The commands the handler was given, in order.
    pub fn seen(&self) -> &[ClientMessage] {
        &self.seen
    }
}

impl Handler for RecordingHandler {
    async fn handle(
        &mut self,
        command: ClientMessage,
        sink: EventSink,
    ) -> std::result::Result<(), HandlerError> {
        self.seen.push(command);
        for message in self.script.drain(..) {
            sink.emit(message).await.map_err(|_| {
                HandlerError::new("sink_closed", "the session closed during the turn")
            })?;
        }
        Ok(())
    }
}
