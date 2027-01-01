//! The CLI's side of the close-app-server protocol.
//!
//! # Why this module exists
//!
//! The desktop shell already subscribes to the kernel's protocol events
//! (commit `cc93c14`); the CLI did not, so a terminal turn and a GUI turn could
//! drift apart. This module is the front-end half of that wire: it performs the
//! `hello` / `hello_ack` handshake, turns protocol events into CLI events, sends
//! the five commands a front end may issue, reconnects after a broken pipe, and
//! degrades to the historical one-shot path when nothing answers the handshake.
//!
//! # Structure
//!
//! * [ClientTransport] - the mirror image of `close_app_server::Transport`. The
//!   app-server trait is server-oriented (`send(ServerMessage)` /
//!   `recv(ClientMessage)`); a front end needs the opposite direction, so the
//!   two methods are named after what the *front end* does: send a command, read
//!   an event. Nothing about the wire format changes.
//! * [LineClientTransport] - newline-delimited JSON over any reader/writer pair,
//!   with [LineClientTransport::stdio] for a process that was launched by the
//!   kernel and speaks the protocol on its own stdin/stdout.
//! * [AppClient] - handshake plus a background driver task. The driver owns the
//!   transport, multiplexes outbound commands and inbound events on one
//!   `tokio::select!` (a transport cannot be split), and forwards events to
//!   [EventStream] subscribers.
//! * [translate] - the pure mapping table from [ServerMessage] to [CliEvent].
//! * [run_attached_turn] - the wiring point `close ask` uses: attach when
//!   `CLOSE_APP_SERVER=stdio`, otherwise report "not attached" so the caller
//!   keeps its one-shot path.
//!
//! # Degradation
//!
//! Attaching is best-effort by design. [ClientError::one_shot_fallback] answers
//! `Some(reason)` for *connectivity* failures (a closed pipe, a garbage first
//! frame, a transport error) and `None` for a refused handshake. The distinction
//! matters: if a peer answered and named an incompatible major version, silently
//! running the turn in-process would hide a real deployment problem, so that case
//! is a hard error instead.
//!
//! # Reconnection
//!
//! [AppClient::connect_reconnecting] takes a factory and a [ReconnectPolicy].
//! When the connection breaks the driver emits [CliEvent::Reconnecting] with the
//! backoff it is about to wait, sleeps, builds a fresh endpoint, and performs the
//! **whole** handshake again - a reconnected session must never assume the new
//! peer speaks the old negotiated version. The budget is finite; exhausting it
//! emits [CliEvent::Closed] with [CloseReason::ReconnectExhausted] and ends the
//! stream. A `shutdown` command ends the session without any reconnect attempt.
//!
//! # Unknown events
//!
//! A newer minor version may add message tags. [LineClientTransport] therefore
//! skips a frame whose `type` is not in the known set (counting it in
//! `skipped_unknown`) instead of killing the session, and [translate] returns
//! `None` for tags the CLI does not render (`hello_ack` is consumed by the
//! handshake, `plan_updated` / `context_compacted` are rail-only). A frame that
//! is not JSON, or has no `type` at all, is still a malformed frame.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use close_app_server::transport::line::LINE_TERMINATOR;
use close_app_server::TransportError;
use close_app_server::{
    AgentMode, ClientMessage, Decision, MemoryTransport, ProtocolVersion, ServerMessage,
    ToolCallArgs, TurnEndReason, PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// The `client_name` a CLI connection announces, for the kernel's log.
pub const CLIENT_NAME: &str = concat!("close-cli/", env!("CARGO_PKG_VERSION"));

/// The environment variable that attaches a CLI process to a kernel over stdio.
///
/// `CLOSE_APP_SERVER=stdio` means "a kernel launched me and speaks the protocol on
/// my stdin/stdout". Anything else (or no value) keeps the in-process path, which
/// is what every existing invocation gets.
pub const ATTACH_ENV: &str = "CLOSE_APP_SERVER";

/// Commands may be queued while the driver is asleep in `select!`; the buffer is
/// small because a person cannot press keys faster than this.
const COMMAND_QUEUE: usize = 64;

/// Room for a burst of `message_delta` chunks between two UI frames.
const EVENT_QUEUE: usize = 1024;

// ---------------------------------------------------------------------------
// Client-side transport
// ---------------------------------------------------------------------------

/// The front end's half of a connection.
///
/// `Ok(None)` from [ClientTransport::recv_event] means the peer is gone - the
/// pipe closed or the queue is exhausted - and is the trigger for the reconnect
/// policy. Implementors must be `Send` because the driver runs in a spawned task.
pub trait ClientTransport: Send {
    /// Queue one command for the kernel, preserving call order.
    fn send_command(
        &mut self,
        command: ClientMessage,
    ) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Read the next event, or `Ok(None)` when the peer closed the connection.
    fn recv_event(
        &mut self,
    ) -> impl Future<Output = Result<Option<ServerMessage>, TransportError>> + Send;
}

/// Newline-delimited JSON: one [ClientMessage] out, one [ServerMessage] in.
///
/// The reader mirrors `close_app_server::LineTransport`: LF and CRLF are both
/// accepted, blank lines are skipped, and a frame that is not a known event tag is
/// ignored rather than fatal (see the module docs). The writer uses the
/// protocol's own line terminator, so this crate needs no platform `cfg` of its
/// own.
pub struct LineClientTransport<R, W> {
    reader: BufReader<R>,
    writer: W,
    scratch: Vec<u8>,
    skipped_unknown: u64,
}

impl<R, W> LineClientTransport<R, W>
where
    R: AsyncRead + Unpin,
{
    /// Wrap a reader and a writer.
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            scratch: Vec::new(),
            skipped_unknown: 0,
        }
    }
}

impl<R, W> LineClientTransport<R, W> {
    /// Consume the transport, returning the writer.
    ///
    /// A test uses this to inspect the exact bytes the kernel would have
    /// received; the buffered reader is dropped with the transport.
    pub fn into_writer(self) -> W {
        self.writer
    }

    /// How many frames were skipped because their `type` is not an event this CLI
    /// knows. Non-zero is not an error during a minor-version skew.
    pub fn skipped_unknown(&self) -> u64 {
        self.skipped_unknown
    }
}

impl LineClientTransport<tokio::io::Stdin, tokio::io::Stdout> {
    /// Attach to this process's stdin/stdout.
    ///
    /// Everything human-readable must go to stderr from then on, or it would
    /// corrupt the stream.
    pub fn stdio() -> Self {
        Self::new(tokio::io::stdin(), tokio::io::stdout())
    }
}

impl<R, W> ClientTransport for LineClientTransport<R, W>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    fn send_command(
        &mut self,
        command: ClientMessage,
    ) -> impl Future<Output = Result<(), TransportError>> + Send {
        async move {
            let json = serde_json::to_string(&command).map_err(|err| TransportError::Encode {
                message: err.to_string(),
            })?;
            self.writer.write_all(json.as_bytes()).await?;
            self.writer.write_all(LINE_TERMINATOR.as_bytes()).await?;
            self.writer.flush().await?;
            Ok(())
        }
    }

    fn recv_event(
        &mut self,
    ) -> impl Future<Output = Result<Option<ServerMessage>, TransportError>> + Send {
        async move {
            loop {
                self.scratch.clear();
                let read = self.reader.read_until(b'\n', &mut self.scratch).await?;
                if read == 0 {
                    return Ok(None);
                }
                let line = std::str::from_utf8(&self.scratch).map_err(|err| {
                    TransportError::Malformed {
                        message: format!("frame is not UTF-8: {err}"),
                    }
                })?;
                let line = line.trim_end_matches(['\r', '\n']);
                if line.trim().is_empty() {
                    continue;
                }
                let value: serde_json::Value =
                    serde_json::from_str(line).map_err(|err| TransportError::Malformed {
                        message: err.to_string(),
                    })?;
                match value.get("type").and_then(|tag| tag.as_str()) {
                    Some(tag) if is_known_server_tag(tag) => {
                        return serde_json::from_str::<ServerMessage>(line)
                            .map(Some)
                            .map_err(|err| TransportError::Malformed {
                                message: err.to_string(),
                            });
                    }
                    Some(tag) => {
                        self.skipped_unknown += 1;
                        tracing::debug!(tag, "skipping an event the CLI does not render");
                        continue;
                    }
                    None => {
                        return Err(TransportError::Malformed {
                            message: format!("frame has no type tag: {line}"),
                        })
                    }
                }
            }
        }
    }
}

/// The tags [ServerMessage] defines, as `snake_case` strings.
fn is_known_server_tag(tag: &str) -> bool {
    matches!(
        tag,
        "hello_ack"
            | "turn_started"
            | "message_delta"
            | "tool_call_started"
            | "tool_call_finished"
            | "plan_updated"
            | "context_compacted"
            | "error"
            | "command_ack"
            | "approval_request"
            | "turn_finished"
    )
}

/// Adapt the protocol crate's in-memory transport into a front end.
///
/// [MemoryTransport] plays the kernel side through `Transport::send` /
/// `Transport::recv`; the two public helpers it exposes for the *other* end,
/// [MemoryTransport::queue_client] and [MemoryTransport::pop_outbound], are
/// exactly what a client needs. An empty outbound queue reads as `Ok(None)`
/// (closed), which matches how the protocol crate's own tests script a session:
/// pre-queue the events, then let the reader run out.
impl ClientTransport for MemoryTransport {
    fn send_command(
        &mut self,
        command: ClientMessage,
    ) -> impl Future<Output = Result<(), TransportError>> + Send {
        async move {
            if self.is_closed() {
                return Err(TransportError::Closed);
            }
            self.queue_client(command);
            Ok(())
        }
    }

    fn recv_event(
        &mut self,
    ) -> impl Future<Output = Result<Option<ServerMessage>, TransportError>> + Send {
        async move { Ok(self.pop_outbound()) }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a connection could not be established or kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    /// Nothing on the other end answered `hello`; there is no app server.
    Unavailable {
        /// What the transport reported, in words a user can act on.
        message: String,
    },
    /// A peer answered and refused the handshake, e.g. an incompatible major
    /// version. Retrying cannot help; the message names both versions.
    Handshake {
        /// Stable machine-readable code, e.g. `incompatible_protocol_version`.
        code: String,
        /// The peer's explanation.
        message: String,
    },
    /// The first frame was not a `hello_ack`.
    Unexpected {
        /// What arrived instead.
        message: String,
    },
    /// The transport itself failed.
    Transport(TransportError),
}

impl ClientError {
    /// Whether the historical one-shot path may run this turn instead, and why.
    ///
    /// `Some(reason)` for connectivity problems (nothing answered, the pipe
    /// broke, a garbage frame). `None` when the peer refused the handshake: the
    /// user must see that incompatibility, not a silently local turn.
    pub fn one_shot_fallback(&self) -> Option<String> {
        match self {
            Self::Handshake { .. } => None,
            Self::Unavailable { message } => Some(message.clone()),
            Self::Unexpected { message } => Some(message.clone()),
            Self::Transport(err) => Some(err.to_string()),
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { message } => {
                write!(f, "no Close app server answered the handshake: {message}")
            }
            Self::Handshake { code, message } => write!(
                f,
                "the Close app server refused the handshake ({code}): {message}"
            ),
            Self::Unexpected { message } => write!(f, "unexpected handshake reply: {message}"),
            Self::Transport(err) => write!(f, "the app-server transport failed: {err}"),
        }
    }
}

impl std::error::Error for ClientError {}

// ---------------------------------------------------------------------------
// CLI events
// ---------------------------------------------------------------------------

/// One event a CLI front end can act on.
///
/// The four streaming events the CLI renders (`message_delta`,
/// `tool_call_started`, `tool_call_finished`, `turn_finished`) keep the wire's
/// identity plus a per-turn sequence number; the others either describe the
/// connection itself or carry state the terminal does not draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliEvent {
    /// The handshake succeeded; first event on every stream.
    Connected {
        /// Negotiated protocol version (the lower minor of the two peers).
        protocol_version: ProtocolVersion,
        /// The kernel build, for a one-line banner.
        server_version: String,
    },
    /// A turn began; its first `seq` is 1.
    TurnStarted {
        /// The turn this event belongs to.
        turn_id: String,
        /// The mode the turn runs in.
        mode: AgentMode,
    },
    /// A chunk of assistant text, verbatim (Unicode is never rewritten).
    TextDelta {
        /// The turn this event belongs to.
        turn_id: String,
        /// The chunk, to be appended in order.
        text: String,
    },
    /// v5.0.0: a model-authored narration side note, already stripped from the
    /// assistant text. A front end renders it beside the answer; it is never a
    /// tool result.
    Narration {
        /// The turn/task the note belongs to, when known.
        task_id: Option<String>,
        /// The tool call the note is tied to, when any.
        call_id: Option<String>,
        /// The cleaned narration sentence.
        text: String,
    },
    /// A tool call is about to run.
    ToolStarted {
        /// The turn this event belongs to.
        turn_id: String,
        /// Identifier the finish event repeats.
        call_id: String,
        /// Registered tool name.
        name: String,
        /// Bounded argument summary; the kernel keeps the payload.
        args: ToolCallArgs,
    },
    /// A tool call finished.
    ToolFinished {
        /// The turn this event belongs to.
        turn_id: String,
        /// The identifier from `tool_call_started`.
        call_id: String,
        /// Whether the tool reported success.
        ok: bool,
        /// Wall-clock duration in milliseconds.
        duration_ms: u64,
        /// Process exit code, when the tool ran a process.
        exit_code: Option<i32>,
    },
    /// The turn ended; no further event carries this `turn_id`.
    TurnFinished {
        /// The turn that ended.
        turn_id: String,
        /// Why it ended.
        reason: TurnEndReason,
    },
    /// The kernel reported a problem, possibly turn-scoped.
    ServerError {
        /// The turn, when the error is turn-scoped.
        turn_id: Option<String>,
        /// Stable machine-readable code.
        code: String,
        /// Human-readable explanation.
        message: String,
        /// Whether retrying could succeed.
        retryable: bool,
    },
    /// The connection broke; a reconnect is about to be attempted.
    Reconnecting {
        /// Which attempt this is within the current budget.
        attempt: u32,
        /// How long the driver will wait before trying.
        delay_ms: u64,
    },
    /// The connection is back and the handshake succeeded again.
    Reconnected {
        /// Which attempt succeeded.
        attempt: u32,
        /// The version negotiated on the new connection.
        protocol_version: ProtocolVersion,
    },
    /// The stream is over; no further event follows.
    Closed {
        /// Why it closed.
        reason: CloseReason,
    },
}

impl CliEvent {
    /// Whether this event ends the stream.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::TurnFinished { .. } | Self::Closed { .. })
    }
}

/// Why an [EventStream] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// The front end sent `shutdown`; the session ended on purpose.
    Shutdown,
    /// The peer closed the connection and no reconnect policy applied.
    PeerClosed,
    /// Every reconnect attempt failed and the budget is spent.
    ReconnectExhausted,
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shutdown => f.write_str("the app-server session was shut down"),
            Self::PeerClosed => f.write_str("the app server closed the connection"),
            Self::ReconnectExhausted => {
                f.write_str("the app server did not come back within the reconnect budget")
            }
        }
    }
}

/// The pure mapping table from a wire message to a CLI event.
///
/// `None` means "the CLI does not render this": the handshake reply is consumed
/// by [AppClient::connect], and `plan_updated` / `context_compacted` drive the
/// GUI's rail, not a terminal. Dropping them cannot leave a turn open, because
/// `turn_finished` is mapped.
pub fn translate(message: &ServerMessage) -> Option<CliEvent> {
    match message {
        ServerMessage::TurnStarted { turn_id, mode, .. } => Some(CliEvent::TurnStarted {
            turn_id: turn_id.clone(),
            mode: *mode,
        }),
        ServerMessage::MessageDelta { turn_id, text, .. } => Some(CliEvent::TextDelta {
            turn_id: turn_id.clone(),
            text: text.clone(),
        }),
        ServerMessage::Narration {
            task_id,
            call_id,
            text,
        } => Some(CliEvent::Narration {
            task_id: task_id.clone(),
            call_id: call_id.clone(),
            text: text.clone(),
        }),
        ServerMessage::ToolCallStarted {
            turn_id,
            call_id,
            name,
            args,
            ..
        } => Some(CliEvent::ToolStarted {
            turn_id: turn_id.clone(),
            call_id: call_id.clone(),
            name: name.clone(),
            args: args.clone(),
        }),
        ServerMessage::ToolCallFinished {
            turn_id,
            call_id,
            ok,
            duration_ms,
            exit_code,
            ..
        } => Some(CliEvent::ToolFinished {
            turn_id: turn_id.clone(),
            call_id: call_id.clone(),
            ok: *ok,
            duration_ms: *duration_ms,
            exit_code: *exit_code,
        }),
        ServerMessage::TurnFinished {
            turn_id, reason, ..
        } => Some(CliEvent::TurnFinished {
            turn_id: turn_id.clone(),
            reason: *reason,
        }),
        ServerMessage::Error {
            turn_id,
            code,
            message,
            retryable,
            ..
        } => Some(CliEvent::ServerError {
            turn_id: turn_id.clone(),
            code: code.clone(),
            message: message.clone(),
            retryable: *retryable,
        }),
        ServerMessage::HelloAck { .. }
        | ServerMessage::CommandAck { .. }
        | ServerMessage::ApprovalRequest { .. }
        | ServerMessage::PlanUpdated { .. }
        | ServerMessage::ContextCompacted { .. }
        | ServerMessage::Pong { .. }
        | ServerMessage::SessionCreated { .. }
        | ServerMessage::SessionList { .. } => None,
    }
}

/// The wire tag of a message, for error text.
fn tag_of(message: &ServerMessage) -> &'static str {
    match message {
        ServerMessage::HelloAck { .. } => "hello_ack",
        ServerMessage::TurnStarted { .. } => "turn_started",
        ServerMessage::MessageDelta { .. } => "message_delta",
        ServerMessage::Narration { .. } => "narration",
        ServerMessage::ToolCallStarted { .. } => "tool_call_started",
        ServerMessage::ToolCallFinished { .. } => "tool_call_finished",
        ServerMessage::PlanUpdated { .. } => "plan_updated",
        ServerMessage::ContextCompacted { .. } => "context_compacted",
        ServerMessage::Error { .. } => "error",
        ServerMessage::CommandAck { .. } => "command_ack",
        ServerMessage::ApprovalRequest { .. } => "approval_request",
        ServerMessage::TurnFinished { .. } => "turn_finished",
        ServerMessage::Pong { .. } => "pong",
        ServerMessage::SessionCreated { .. } => "session_created",
        ServerMessage::SessionList { .. } => "session_list",
    }
}

// ---------------------------------------------------------------------------
// Command constructors
// ---------------------------------------------------------------------------

/// `start_turn`: begin a turn with an explicit id the caller can cancel.
pub fn start_turn(
    turn_id: impl Into<String>,
    prompt: impl Into<String>,
    mode: AgentMode,
) -> ClientMessage {
    ClientMessage::StartTurn {
        id: None,
        turn_id: turn_id.into(),
        prompt: prompt.into(),
        mode,
    }
}

/// `cancel_turn`: stop a running turn, optionally naming why.
pub fn cancel_turn(turn_id: impl Into<String>, reason: Option<String>) -> ClientMessage {
    ClientMessage::CancelTurn {
        id: None,
        turn_id: turn_id.into(),
        reason,
    }
}

/// `approve_tool`: answer a pending approval; `approve = false` denies it.
pub fn approve_tool(call_id: impl Into<String>, approve: bool) -> ClientMessage {
    ClientMessage::ApproveTool {
        id: None,
        call_id: call_id.into(),
        decision: if approve {
            Decision::Approve
        } else {
            Decision::Deny
        },
    }
}

/// `set_mode`: change the mode the next turn runs in.
pub fn set_mode(mode: AgentMode) -> ClientMessage {
    ClientMessage::SetMode { id: None, mode }
}

/// `shutdown`: ask the kernel to end the session gracefully.
pub fn shutdown() -> ClientMessage {
    ClientMessage::Shutdown { id: None }
}

// ---------------------------------------------------------------------------
// Reconnect policy
// ---------------------------------------------------------------------------

/// How hard a broken connection is retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// How many attempts a single outage gets. 0 disables reconnection.
    pub max_attempts: u32,
    /// The first backoff; each further attempt doubles it.
    pub base_delay: Duration,
    /// The ceiling for one wait, so a long outage does not sleep for hours.
    pub max_delay: Duration,
}

impl ReconnectPolicy {
    /// A policy with an explicit attempt budget and first delay.
    pub fn new(max_attempts: u32, base_delay: Duration) -> Self {
        Self {
            max_attempts,
            base_delay,
            max_delay: Duration::from_secs(30),
        }
    }

    /// Never reconnect.
    pub fn disabled() -> Self {
        Self::new(0, Duration::ZERO)
    }

    /// The wait before attempt `attempt` (1-based): exponential, capped.
    pub fn delay_for(&self, attempt: u32) -> Duration {
        if attempt == 0 {
            return Duration::ZERO;
        }
        let factor = 1u32 << (attempt.min(16) - 1);
        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self::new(3, Duration::from_millis(250))
    }
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// What the handshake learned from `hello_ack`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hello {
    protocol_version: ProtocolVersion,
    server_version: String,
}

/// A connected front end.
///
/// The transport lives in a background task ([AppClient] keeps only the two
/// channel ends), so commands and the event stream are usable at the same time.
/// Dropping the client aborts that task.
pub struct AppClient {
    commands: mpsc::Sender<ClientMessage>,
    events: Option<mpsc::Receiver<CliEvent>>,
    task: JoinHandle<()>,
}

impl AppClient {
    /// Attach to `transport`: send `hello`, require `hello_ack`, then start the
    /// driver. No reconnection is attempted.
    pub async fn connect<E>(transport: E) -> Result<Self, ClientError>
    where
        E: ClientTransport + 'static,
    {
        let reconnect: Option<fn() -> Result<E, TransportError>> = None;
        start(transport, reconnect, ReconnectPolicy::disabled()).await
    }

    /// Attach, and rebuild the connection from `factory` after a break.
    ///
    /// The first endpoint comes from the same factory, so the value it returns
    /// must be a transport that is ready to send `hello` on.
    pub async fn connect_reconnecting<E, F>(
        mut factory: F,
        policy: ReconnectPolicy,
    ) -> Result<Self, ClientError>
    where
        E: ClientTransport + 'static,
        F: FnMut() -> Result<E, TransportError> + Send + 'static,
    {
        let first = factory().map_err(ClientError::Transport)?;
        start(first, Some(factory), policy).await
    }

    /// The event stream. Call once per client; a second call returns an empty,
    /// already-closed stream instead of panicking.
    pub fn subscribe(&mut self) -> EventStream {
        match self.events.take() {
            Some(rx) => EventStream { rx },
            None => {
                let (_tx, rx) = mpsc::channel(1);
                EventStream { rx }
            }
        }
    }

    /// Queue a command; returns once the driver has taken it, not when the kernel
    /// has acted on it.
    pub async fn send_command(&self, command: ClientMessage) -> Result<(), ClientError> {
        self.commands
            .send(command)
            .await
            .map_err(|_| ClientError::Transport(TransportError::Closed))
    }

    /// Ask the kernel to end the session (the `shutdown` command).
    pub async fn shutdown(&self) -> Result<(), ClientError> {
        self.send_command(shutdown()).await
    }

    /// Whether the driver has stopped (the stream is closed or the turn ended).
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for AppClient {
    fn drop(&mut self) {
        // Closing the command channel would end the loop at the next command
        // poll, but a driver parked waiting for an event would linger; abort is
        // the only way to release a blocking reader promptly.
        self.task.abort();
    }
}

/// The receiving half of an [AppClient].
pub struct EventStream {
    rx: mpsc::Receiver<CliEvent>,
}

impl EventStream {
    /// The next event, or `None` once the stream is over.
    pub async fn recv(&mut self) -> Option<CliEvent> {
        self.rx.recv().await
    }
}

/// What one `select!` poll resolved to.
enum Step {
    Command(Option<ClientMessage>),
    Event(Result<Option<ServerMessage>, TransportError>),
}

/// Perform the handshake on `transport` in place.
///
/// A major mismatch is [ClientError::Handshake] whether the peer said so with an
/// `error` event or (defensively) with a `hello_ack` carrying another major; both
/// messages name the two versions.
async fn handshake<E: ClientTransport>(transport: &mut E) -> Result<Hello, ClientError> {
    transport
        .send_command(ClientMessage::Hello {
            id: None,
            protocol_version: PROTOCOL_VERSION,
            client_name: Some(CLIENT_NAME.to_string()),
        })
        .await
        .map_err(ClientError::Transport)?;

    match transport
        .recv_event()
        .await
        .map_err(ClientError::Transport)?
    {
        Some(ServerMessage::HelloAck {
            protocol_version,
            server_version,
            ..
        }) => {
            if !protocol_version.is_compatible_with(PROTOCOL_VERSION) {
                return Err(ClientError::Handshake {
                    code: "incompatible_protocol_version".to_string(),
                    message: format!(
                        "the server speaks protocol {protocol_version}, this CLI speaks {PROTOCOL_VERSION}; major versions must match (a minor mismatch is fine)"
                    ),
                });
            }
            Ok(Hello {
                protocol_version,
                server_version,
            })
        }
        Some(ServerMessage::Error { code, message, .. }) => {
            Err(ClientError::Handshake { code, message })
        }
        Some(other) => Err(ClientError::Unexpected {
            message: format!("expected hello_ack first, received {}", tag_of(&other)),
        }),
        None => Err(ClientError::Unavailable {
            message:
                "the peer closed before answering hello; no app server is attached to this CLI"
                    .to_string(),
        }),
    }
}

/// Handshake, then spawn the driver.
async fn start<E, F>(
    mut transport: E,
    reconnect: Option<F>,
    policy: ReconnectPolicy,
) -> Result<AppClient, ClientError>
where
    E: ClientTransport + 'static,
    F: FnMut() -> Result<E, TransportError> + Send + 'static,
{
    let hello = handshake(&mut transport).await?;

    let (command_tx, command_rx) = mpsc::channel(COMMAND_QUEUE);
    let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE);

    // The handshake result is the stream's first event: a front end can print
    // which build and which version it is talking to before the first delta.
    if event_tx
        .send(CliEvent::Connected {
            protocol_version: hello.protocol_version,
            server_version: hello.server_version,
        })
        .await
        .is_err()
    {
        return Err(ClientError::Transport(TransportError::Closed));
    }

    let task = tokio::spawn(drive(transport, reconnect, policy, command_rx, event_tx));
    Ok(AppClient {
        commands: command_tx,
        events: Some(event_rx),
        task,
    })
}

/// One connection's worth of work, plus the reconnect loop around it.
async fn drive<E, F>(
    mut transport: E,
    mut reconnect: Option<F>,
    policy: ReconnectPolicy,
    mut commands: mpsc::Receiver<ClientMessage>,
    events: mpsc::Sender<CliEvent>,
) where
    E: ClientTransport + 'static,
    F: FnMut() -> Result<E, TransportError> + Send + 'static,
{
    let mut closing = false;
    let mut attempt: u32 = 0;

    loop {
        // One connection: move commands out, events in, until it breaks.
        loop {
            let step = tokio::select! {
                biased;
                command = commands.recv() => Step::Command(command),
                event = transport.recv_event() => Step::Event(event),
            };
            match step {
                // The front end dropped the client; nothing left to serve.
                Step::Command(None) => return,
                Step::Command(Some(command)) => {
                    let is_shutdown = matches!(command, ClientMessage::Shutdown { .. });
                    if is_shutdown {
                        closing = true;
                    }
                    if transport.send_command(command).await.is_err() {
                        break;
                    }
                }
                Step::Event(Ok(Some(message))) => {
                    if let Some(event) = translate(&message) {
                        if events.send(event).await.is_err() {
                            return;
                        }
                    }
                }
                Step::Event(Ok(None)) | Step::Event(Err(_)) => break,
            }
        }

        if closing {
            // A shutdown the peer never acknowledged still ends the session on
            // purpose; reconnecting here would resurrect what was just stopped.
            let _ = events
                .send(CliEvent::Closed {
                    reason: CloseReason::Shutdown,
                })
                .await;
            return;
        }

        let Some(factory) = reconnect.as_mut() else {
            let _ = events
                .send(CliEvent::Closed {
                    reason: CloseReason::PeerClosed,
                })
                .await;
            return;
        };

        // Bounded, exponential: emit the wait, sleep it, then handshake afresh.
        loop {
            if attempt >= policy.max_attempts {
                let _ = events
                    .send(CliEvent::Closed {
                        reason: CloseReason::ReconnectExhausted,
                    })
                    .await;
                return;
            }
            attempt += 1;
            let delay = policy.delay_for(attempt);
            if events
                .send(CliEvent::Reconnecting {
                    attempt,
                    delay_ms: delay.as_millis() as u64,
                })
                .await
                .is_err()
            {
                return;
            }
            tokio::time::sleep(delay).await;

            let mut fresh = match factory() {
                Ok(fresh) => fresh,
                Err(_) => continue,
            };
            // The whole handshake, not a bare hello: the new peer may speak a
            // different minor, and a mismatch must fail the attempt.
            match handshake(&mut fresh).await {
                Ok(hello) => {
                    if events
                        .send(CliEvent::Reconnected {
                            attempt,
                            protocol_version: hello.protocol_version,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    transport = fresh;
                    attempt = 0;
                    break;
                }
                Err(_) => continue,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Wiring: close ask over the protocol, with the one-shot fallback
// ---------------------------------------------------------------------------

/// Whether this process was launched as a protocol front end.
pub fn attach_requested() -> bool {
    std::env::var(ATTACH_ENV)
        .map(|value| value.eq_ignore_ascii_case("stdio"))
        .unwrap_or(false)
}

/// Run one turn over the attached app server, if there is one.
///
/// * `Ok(true)` - the turn ran over the protocol (deltas and tool lines went to
///   stderr, because stdout carries the wire).
/// * `Ok(false)` - no attach was requested, or the handshake failed for a
///   connectivity reason; the caller keeps its one-shot path unchanged.
/// * `Err(_)` - a peer refused the handshake (an incompatible major version);
///   that is a deployment problem the user must see.
pub fn run_attached_turn(task: &str) -> anyhow::Result<bool> {
    if !attach_requested() {
        return Ok(false);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| anyhow::anyhow!("could not start the app-server runtime: {err}"))?;
    runtime.block_on(attached_turn(task))
}

async fn attached_turn(task: &str) -> anyhow::Result<bool> {
    let mut client = match AppClient::connect(LineClientTransport::stdio()).await {
        Ok(client) => client,
        Err(err) => {
            if let Some(reason) = err.one_shot_fallback() {
                eprintln!("close: app server unavailable ({reason}); running the turn in-process");
                return Ok(false);
            }
            return Err(anyhow::anyhow!("{err}"));
        }
    };

    let mut events = client.subscribe();
    let turn_id = uuid::Uuid::new_v4().to_string();
    client
        .send_command(start_turn(turn_id, task, AgentMode::Do))
        .await?;

    // How the turn ended. The stream ending on its own is not "the turn
    // finished": a failed turn and a dropped connection both used to fall out of
    // this loop and report success (CLI-004).
    let mut ended: Option<TurnEndReason> = None;
    while let Some(event) = events.recv().await {
        match event {
            CliEvent::Connected {
                protocol_version,
                server_version,
            } => eprintln!(
                "close: attached to app server {server_version} (protocol {protocol_version})"
            ),
            CliEvent::TurnStarted { turn_id, mode } => {
                eprintln!("close: turn {turn_id} started ({mode:?})")
            }
            CliEvent::TextDelta { text, .. } => eprint!("{text}"),
            CliEvent::Narration { text, .. } => eprintln!("\n[narration] {text}"),
            CliEvent::ToolStarted {
                name,
                args,
                call_id,
                ..
            } => eprintln!(
                "\n[tool] {name} {call_id} {}",
                args.preview.lines().next().unwrap_or_default()
            ),
            CliEvent::ToolFinished {
                call_id,
                ok,
                duration_ms,
                exit_code,
                ..
            } => eprintln!(
                "[tool] {call_id} ok={ok} {duration_ms}ms exit={}",
                exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "-".to_string())
            ),
            CliEvent::ServerError { code, message, .. } => eprintln!("[error] {code}: {message}"),
            CliEvent::TurnFinished { turn_id, reason } => {
                eprintln!(
                    "\nclose: turn {turn_id} finished ({})",
                    reason_label(reason)
                );
                ended = Some(reason);
                break;
            }
            CliEvent::Reconnecting { attempt, delay_ms } => {
                eprintln!("close: connection lost; reconnect attempt {attempt} in {delay_ms}ms")
            }
            CliEvent::Reconnected { attempt, .. } => {
                eprintln!("close: reconnected (attempt {attempt})")
            }
            CliEvent::Closed { reason } => {
                eprintln!("close: {reason}");
                break;
            }
        }
    }
    match ended {
        Some(TurnEndReason::Completed) => Ok(true),
        // A user-requested cancel is a successful command, not a failure.
        Some(TurnEndReason::Cancelled) => Ok(true),
        Some(TurnEndReason::Error) => {
            anyhow::bail!("the attached turn failed — see the errors above")
        }
        None => anyhow::bail!(
            "the app server closed the event stream before the turn finished; the result is unknown"
        ),
    }
}

/// The three turn endings, in the words a terminal user expects.
fn reason_label(reason: TurnEndReason) -> &'static str {
    match reason {
        TurnEndReason::Completed => "completed",
        TurnEndReason::Cancelled => "cancelled",
        TurnEndReason::Error => "error",
    }
}
// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
//
// Most cases drive the real close-app-server in-memory transport: the script is
// written with the crate's server-side API (Transport::send) and read back by
// this module's client-side adaptor, which is exactly the two ends of a pipe.
// Where a test needs to observe what the *client* wrote, or to keep an
// unbounded script arriving later (shutdown, live forwarding), it uses
// Scripted, a two-channel endpoint with the same contract.

#[cfg(test)]
mod tests {
    use super::*;
    use close_app_server::server::{EventSink, Handler, HandlerError, Server};
    use close_app_server::Transport as ServerTransport;
    use close_app_server::{CompactLevel, PlanItem, PlanStatus, TurnStream};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    fn ack() -> ServerMessage {
        ServerMessage::HelloAck {
            request_id: None,
            protocol_version: PROTOCOL_VERSION,
            server_version: "2.2.0".to_string(),
            capabilities: close_app_server::capabilities(),
        }
    }

    fn turn_started(seq: u64) -> ServerMessage {
        ServerMessage::TurnStarted {
            request_id: None,
            turn_id: "turn-1".to_string(),
            seq,
            mode: AgentMode::Do,
        }
    }

    fn delta(seq: u64, text: &str) -> ServerMessage {
        ServerMessage::MessageDelta {
            turn_id: "turn-1".to_string(),
            seq,
            text: text.to_string(),
        }
    }

    fn tool_started(seq: u64, call_id: &str, name: &str) -> ServerMessage {
        ServerMessage::ToolCallStarted {
            turn_id: "turn-1".to_string(),
            seq,
            call_id: call_id.to_string(),
            name: name.to_string(),
            args: ToolCallArgs::summarize("{\"cmd\":\"cargo test\"}"),
        }
    }

    fn tool_finished(seq: u64, call_id: &str, ok: bool) -> ServerMessage {
        ServerMessage::ToolCallFinished {
            turn_id: "turn-1".to_string(),
            seq,
            call_id: call_id.to_string(),
            ok,
            duration_ms: 12,
            exit_code: Some(2),
            result: None,
        }
    }

    fn turn_finished(seq: u64, reason: TurnEndReason) -> ServerMessage {
        ServerMessage::TurnFinished {
            turn_id: "turn-1".to_string(),
            seq,
            reason,
            detail: None,
        }
    }

    /// Play the kernel: queue the script into the transport's outbound side.
    async fn memory(script: Vec<ServerMessage>) -> MemoryTransport {
        let mut transport = MemoryTransport::new();
        for message in script {
            ServerTransport::send(&mut transport, message)
                .await
                .expect("queue the scripted event");
        }
        transport
    }

    async fn drain(stream: &mut EventStream) -> Vec<CliEvent> {
        let mut seen = Vec::new();
        while let Some(event) = stream.recv().await {
            let terminal = matches!(event, CliEvent::Closed { .. });
            seen.push(event);
            if terminal {
                break;
            }
        }
        seen
    }

    fn kinds(events: &[CliEvent]) -> Vec<&'static str> {
        events
            .iter()
            .map(|event| match event {
                CliEvent::Connected { .. } => "connected",
                CliEvent::TurnStarted { .. } => "turn_started",
                CliEvent::TextDelta { .. } => "text_delta",
                CliEvent::Narration { .. } => "narration",
                CliEvent::ToolStarted { .. } => "tool_started",
                CliEvent::ToolFinished { .. } => "tool_finished",
                CliEvent::TurnFinished { .. } => "turn_finished",
                CliEvent::ServerError { .. } => "server_error",
                CliEvent::Reconnecting { .. } => "reconnecting",
                CliEvent::Reconnected { .. } => "reconnected",
                CliEvent::Closed { .. } => "closed",
            })
            .collect()
    }

    fn joined_text(events: &[CliEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                CliEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Two channels with the same contract as a pipe, plus a command log.
    struct Scripted {
        events: mpsc::UnboundedReceiver<ServerMessage>,
        commands: Arc<Mutex<Vec<ClientMessage>>>,
    }

    fn scripted(
        script: Vec<ServerMessage>,
    ) -> (
        Scripted,
        Arc<Mutex<Vec<ClientMessage>>>,
        mpsc::UnboundedSender<ServerMessage>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        for message in script {
            tx.send(message).expect("script a message");
        }
        let commands = Arc::new(Mutex::new(Vec::new()));
        (
            Scripted {
                events: rx,
                commands: commands.clone(),
            },
            commands,
            tx,
        )
    }

    /// A script that is closed once drained: the peer has left.
    fn closed_script(script: Vec<ServerMessage>) -> (Scripted, Arc<Mutex<Vec<ClientMessage>>>) {
        let (transport, commands, sender) = scripted(script);
        drop(sender);
        (transport, commands)
    }

    impl ClientTransport for Scripted {
        fn send_command(
            &mut self,
            command: ClientMessage,
        ) -> impl Future<Output = Result<(), TransportError>> + Send {
            async move {
                self.commands.lock().expect("command log").push(command);
                Ok(())
            }
        }

        fn recv_event(
            &mut self,
        ) -> impl Future<Output = Result<Option<ServerMessage>, TransportError>> + Send {
            async move { Ok(self.events.recv().await) }
        }
    }

    #[tokio::test]
    async fn handshake_sends_hello_and_reports_a_closed_peer() {
        let mut transport = LineClientTransport::new(&b""[..], Vec::new());
        let err = handshake(&mut transport)
            .await
            .expect_err("a closed pipe cannot handshake");
        assert!(matches!(err, ClientError::Unavailable { .. }));
        assert!(
            err.one_shot_fallback().is_some(),
            "nothing answered, so the one-shot path may run"
        );

        let written = transport.into_writer();
        let line = String::from_utf8(written).expect("utf8");
        let value: serde_json::Value =
            serde_json::from_str(line.trim_end()).expect("one JSON frame");
        assert_eq!(value["type"], "hello");
        assert_eq!(value["protocol_version"], PROTOCOL_VERSION.to_string());
        assert!(value["client_name"]
            .as_str()
            .expect("client name")
            .starts_with("close-cli/"));
    }

    #[tokio::test]
    async fn handshake_accepts_a_matching_minor_version() {
        let mut transport = MemoryTransport::new();
        ServerTransport::send(
            &mut transport,
            ServerMessage::HelloAck {
                request_id: None,
                protocol_version: ProtocolVersion::new(1, 7),
                capabilities: vec![],
                server_version: "2.2.0".to_string(),
            },
        )
        .await
        .expect("queue hello_ack");

        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();
        match events.recv().await.expect("first event") {
            CliEvent::Connected {
                protocol_version,
                server_version,
            } => {
                assert_eq!(protocol_version, ProtocolVersion::new(1, 7));
                assert_eq!(server_version, "2.2.0");
            }
            other => panic!("expected connected, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn handshake_rejects_a_different_major_version_from_the_ack() {
        let mut transport = MemoryTransport::new();
        ServerTransport::send(
            &mut transport,
            ServerMessage::HelloAck {
                request_id: None,
                protocol_version: ProtocolVersion::new(2, 0),
                capabilities: vec![],
                server_version: "3.0.0".to_string(),
            },
        )
        .await
        .expect("queue hello_ack");

        let err = match AppClient::connect(transport).await {
            Ok(_) => panic!("a major mismatch must not connect"),
            Err(err) => err,
        };
        assert!(
            matches!(&err, ClientError::Handshake { code, .. } if code == "incompatible_protocol_version")
        );
        let text = err.to_string();
        assert!(
            text.contains("2.0"),
            "error names the server version: {text}"
        );
        assert!(
            text.contains(&PROTOCOL_VERSION.to_string()),
            "error names the client version: {text}"
        );
        assert!(
            err.one_shot_fallback().is_none(),
            "an incompatible peer is not a reason to run silently in-process"
        );
    }

    #[tokio::test]
    async fn handshake_forwards_the_servers_protocol_error() {
        let transport = memory(vec![ServerMessage::Error {
            request_id: None,
            turn_id: None,
            seq: 0,
            code: "incompatible_protocol_version".to_string(),
            message: "incompatible close-app-server protocol: client speaks 1.0, server speaks 2.0"
                .to_string(),
            retryable: false,
            hint: None,
        }])
        .await;

        let err = match AppClient::connect(transport).await {
            Ok(_) => panic!("the refusal must surface"),
            Err(err) => err,
        };
        match &err {
            ClientError::Handshake { code, message } => {
                assert_eq!(code, "incompatible_protocol_version");
                assert!(message.contains("1.0") && message.contains("2.0"));
            }
            other => panic!("expected a handshake refusal, got {other:?}"),
        }
        assert!(err.one_shot_fallback().is_none());
        assert!(err.to_string().contains("incompatible_protocol_version"));
    }

    #[tokio::test]
    async fn event_order_follows_the_wire() {
        let transport = memory(vec![
            ack(),
            turn_started(1),
            delta(2, "hel"),
            tool_started(3, "c-1", "read_file"),
            tool_finished(4, "c-1", true),
            delta(5, "lo"),
            turn_finished(6, TurnEndReason::Completed),
        ])
        .await;

        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;

        assert_eq!(
            kinds(&seen),
            vec![
                "connected",
                "turn_started",
                "text_delta",
                "tool_started",
                "tool_finished",
                "text_delta",
                "turn_finished",
                "closed",
            ]
        );
        assert_eq!(joined_text(&seen), "hello");
        assert!(matches!(
            seen.last(),
            Some(CliEvent::Closed {
                reason: CloseReason::PeerClosed
            })
        ));
    }

    #[tokio::test]
    async fn tool_events_carry_the_call_details() {
        let transport = memory(vec![
            ack(),
            tool_started(1, "c-9", "run_shell"),
            tool_finished(2, "c-9", false),
        ])
        .await;
        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;

        match &seen[1] {
            CliEvent::ToolStarted {
                call_id,
                name,
                args,
                ..
            } => {
                assert_eq!(call_id, "c-9");
                assert_eq!(name, "run_shell");
                assert!(args.preview.contains("cargo test"));
                assert_eq!(args.bytes, "{\"cmd\":\"cargo test\"}".len());
                assert!(!args.truncated);
            }
            other => panic!("expected tool_started, got {other:?}"),
        }
        match &seen[2] {
            CliEvent::ToolFinished {
                call_id,
                ok,
                duration_ms,
                exit_code,
                ..
            } => {
                assert_eq!(call_id, "c-9");
                assert!(!ok);
                assert_eq!(*duration_ms, 12);
                assert_eq!(*exit_code, Some(2));
            }
            other => panic!("expected tool_finished, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn narration_events_translate_with_their_ids() {
        let transport = memory(vec![
            ack(),
            ServerMessage::Narration {
                task_id: Some("t-1".into()),
                call_id: None,
                text: "Checking the external tool".into(),
            },
            ServerMessage::Narration {
                task_id: None,
                call_id: Some("c-9".into()),
                text: "Reading the config".into(),
            },
        ])
        .await;
        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;
        assert_eq!(kinds(&seen), vec!["connected", "narration", "narration", "closed"]);
        match &seen[1] {
            CliEvent::Narration { task_id, call_id, text } => {
                assert_eq!(task_id.as_deref(), Some("t-1"));
                assert_eq!(call_id.as_deref(), None);
                assert_eq!(text, "Checking the external tool");
            }
            other => panic!("expected narration, got {other:?}"),
        }
        match &seen[2] {
            CliEvent::Narration { task_id, call_id, text } => {
                assert_eq!(task_id.as_deref(), None);
                assert_eq!(call_id.as_deref(), Some("c-9"));
                assert_eq!(text, "Reading the config");
            }
            other => panic!("expected narration, got {other:?}"),
        }
        // Narration never joins the assistant text.
        assert_eq!(joined_text(&seen), "");
    }

    #[tokio::test]
    async fn unicode_text_is_preserved() {
        let transport = memory(vec![ack(), delta(1, "\u{628a}\u{4e8b}\u{4ef6}\u{7ffb}\u{8bd1}\u{6210}\u{534f}\u{8bae}\u{6d88}\u{606f} \u{1f680}")]).await;
        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;
        assert_eq!(joined_text(&seen), "\u{628a}\u{4e8b}\u{4ef6}\u{7ffb}\u{8bd1}\u{6210}\u{534f}\u{8bae}\u{6d88}\u{606f} \u{1f680}");
    }

    #[tokio::test]
    async fn unmapped_events_are_ignored() {
        let transport = memory(vec![
            ack(),
            ServerMessage::PlanUpdated {
                turn_id: "turn-1".to_string(),
                seq: 1,
                items: vec![PlanItem {
                    id: "1".to_string(),
                    title: "wire the client".to_string(),
                    status: PlanStatus::InProgress,
                }],
            },
            ServerMessage::ContextCompacted {
                turn_id: "turn-1".to_string(),
                seq: 2,
                tokens_before: 120_000,
                tokens_after: 40_000,
                level: CompactLevel::MiddleDeletion,
            },
            delta(3, "kept"),
        ])
        .await;

        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;
        assert_eq!(kinds(&seen), vec!["connected", "text_delta", "closed"]);
        assert_eq!(joined_text(&seen), "kept");
    }

    #[tokio::test]
    async fn unknown_wire_tag_is_skipped_and_counted() {
        let mut wire = String::from("{\"type\":\"future_event\",\"x\":1}\n");
        wire.push_str(
            &serde_json::to_string(&delta(2, "after the unknown tag")).expect("serialize"),
        );
        wire.push('\n');

        let mut transport = LineClientTransport::new(wire.as_bytes(), Vec::new());
        let message = transport
            .recv_event()
            .await
            .expect("read")
            .expect("one known event survives");
        assert!(matches!(message, ServerMessage::MessageDelta { .. }));
        assert_eq!(transport.skipped_unknown(), 1);
    }

    #[tokio::test]
    async fn commands_encode_to_the_documented_wire_tags() {
        let mut transport = LineClientTransport::new(&b""[..], Vec::new());
        let commands = [
            start_turn("t-1", "\u{6574}\u{7406}\u{4ed3}\u{5e93}", AgentMode::Do),
            cancel_turn("t-1", Some("\u{7528}\u{6237}\u{505c}\u{6b62}".to_string())),
            approve_tool("c-1", false),
            set_mode(AgentMode::Plan),
            shutdown(),
        ];
        for command in &commands {
            transport
                .send_command(command.clone())
                .await
                .expect("encode");
        }

        let written = transport.into_writer();
        let text = String::from_utf8(written).expect("utf8");
        let frames: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("one frame per line"))
            .collect();
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[0]["type"], "start_turn");
        assert_eq!(frames[0]["turn_id"], "t-1");
        assert_eq!(frames[0]["prompt"], "\u{6574}\u{7406}\u{4ed3}\u{5e93}");
        assert_eq!(frames[0]["mode"], "do");
        assert_eq!(frames[1]["type"], "cancel_turn");
        assert_eq!(frames[1]["reason"], "\u{7528}\u{6237}\u{505c}\u{6b62}");
        assert_eq!(frames[2]["type"], "approve_tool");
        assert_eq!(frames[2]["decision"], "deny");
        assert_eq!(frames[3]["type"], "set_mode");
        assert_eq!(frames[3]["mode"], "plan");
        assert_eq!(frames[4]["type"], "shutdown");
    }

    #[tokio::test]
    async fn commands_are_forwarded_in_order() {
        let (transport, log, _keep_open) = scripted(vec![ack()]);
        let mut client = AppClient::connect(transport).await.expect("handshake");

        let commands = vec![
            start_turn("t-1", "\u{6574}\u{7406}\u{4ed3}\u{5e93} \u{1f680}", AgentMode::Do),
            cancel_turn("t-1", Some("\u{7528}\u{6237}\u{505c}\u{6b62}".to_string())),
            approve_tool("c-1", true),
            set_mode(AgentMode::Plan),
            shutdown(),
        ];
        for command in &commands {
            client.send_command(command.clone()).await.expect("queue");
        }
        while log.lock().expect("command log").len() < commands.len() + 1 {
            tokio::task::yield_now().await;
        }

        let seen = log.lock().expect("command log").clone();
        assert!(matches!(
            &seen[0],
            ClientMessage::Hello {
                protocol_version,
                ..
            } if *protocol_version == PROTOCOL_VERSION
        ));
        assert_eq!(&seen[1..], &commands[..]);
    }

    #[tokio::test]
    async fn reconnect_rehandshakes_and_resumes_the_stream() {
        let transcripts = vec![
            vec![ack(), turn_started(1), delta(2, "one")],
            vec![
                ack(),
                delta(2, "two"),
                turn_finished(3, TurnEndReason::Completed),
            ],
        ];
        let mut logs = Vec::new();
        let mut queue = VecDeque::new();
        for transcript in transcripts {
            let (transport, log) = closed_script(transcript);
            logs.push(log);
            queue.push_back(transport);
        }
        let mut queue = queue.into_iter();
        let factory = move || queue.next().ok_or(TransportError::Closed);

        let mut client = AppClient::connect_reconnecting(
            factory,
            ReconnectPolicy::new(2, Duration::from_millis(1)),
        )
        .await
        .expect("first handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;

        assert_eq!(
            kinds(&seen),
            vec![
                "connected",
                "turn_started",
                "text_delta",
                "reconnecting",
                "reconnected",
                "text_delta",
                "turn_finished",
                "reconnecting",
                "reconnecting",
                "closed",
            ]
        );
        assert_eq!(joined_text(&seen), "onetwo");
        assert!(matches!(
            seen.last(),
            Some(CliEvent::Closed {
                reason: CloseReason::ReconnectExhausted
            })
        ));
        assert_eq!(logs.len(), 2);
        for log in &logs {
            assert!(
                log.lock()
                    .expect("command log")
                    .iter()
                    .any(|command| matches!(command, ClientMessage::Hello { .. })),
                "every connection must be re-handshaked, not resumed"
            );
        }
    }

    #[tokio::test]
    async fn reconnect_gives_up_after_the_budget() {
        let (first, log) = closed_script(vec![ack()]);
        let mut first = Some(first);
        let factory = move || match first.take() {
            Some(transport) => Ok(transport),
            None => Err(TransportError::Closed),
        };

        let mut client = AppClient::connect_reconnecting(
            factory,
            ReconnectPolicy::new(2, Duration::from_millis(1)),
        )
        .await
        .expect("first handshake");
        let mut events = client.subscribe();
        let seen = drain(&mut events).await;

        assert_eq!(
            kinds(&seen),
            vec!["connected", "reconnecting", "reconnecting", "closed"]
        );
        let attempts: Vec<u32> = seen
            .iter()
            .filter_map(|event| match event {
                CliEvent::Reconnecting { attempt, .. } => Some(*attempt),
                _ => None,
            })
            .collect();
        assert_eq!(attempts, vec![1, 2], "the budget is finite and counted");
        assert!(matches!(
            seen.last(),
            Some(CliEvent::Closed {
                reason: CloseReason::ReconnectExhausted
            })
        ));
        assert!(log
            .lock()
            .expect("command log")
            .iter()
            .any(|command| matches!(command, ClientMessage::Hello { .. })));
    }

    #[tokio::test]
    async fn shutdown_ends_the_stream_without_reconnecting() {
        let (transport, log, sender) = scripted(vec![ack()]);
        let mut client = AppClient::connect(transport).await.expect("handshake");
        let mut events = client.subscribe();

        client.shutdown().await.expect("queue shutdown");
        while !log
            .lock()
            .expect("command log")
            .iter()
            .any(|command| matches!(command, ClientMessage::Shutdown { .. }))
        {
            tokio::task::yield_now().await;
        }
        // The kernel acknowledged by ending the session.
        drop(sender);

        let seen = drain(&mut events).await;
        assert_eq!(kinds(&seen), vec!["connected", "closed"]);
        assert!(matches!(
            seen.last(),
            Some(CliEvent::Closed {
                reason: CloseReason::Shutdown
            })
        ));
    }

    #[test]
    fn only_connectivity_failures_fall_back_to_one_shot() {
        let unavailable = ClientError::Unavailable {
            message: "no server on stdin".to_string(),
        };
        let garbled = ClientError::Unexpected {
            message: "expected hello_ack first, received turn_started".to_string(),
        };
        let broken = ClientError::Transport(TransportError::Closed);
        let refused = ClientError::Handshake {
            code: "incompatible_protocol_version".to_string(),
            message: "client speaks 1.0, server speaks 2.0".to_string(),
        };

        assert!(unavailable.one_shot_fallback().is_some());
        assert!(garbled.one_shot_fallback().is_some());
        assert!(broken.one_shot_fallback().is_some());
        assert!(
            refused.one_shot_fallback().is_none(),
            "a refused handshake must be reported, not hidden by a local turn"
        );
        assert!(refused
            .to_string()
            .contains("incompatible_protocol_version"));
        assert!(ReconnectPolicy::disabled().delay_for(1).is_zero());
    }

    #[tokio::test]
    async fn real_server_session_replays_through_the_client() {
        struct TurnHandler;

        impl Handler for TurnHandler {
            async fn handle(
                &mut self,
                command: ClientMessage,
                sink: EventSink,
            ) -> Result<(), HandlerError> {
                let turn_id = match command {
                    ClientMessage::StartTurn { turn_id, .. } => turn_id,
                    _ => return Ok(()),
                };
                let mut stream = TurnStream::new(turn_id, AgentMode::Do);
                for message in [
                    stream.turn_started().expect("first event"),
                    stream.delta("hel").expect("open turn"),
                    stream.delta("lo").expect("open turn"),
                    stream.finish(TurnEndReason::Completed).expect("open turn"),
                ] {
                    sink.emit(message).await.map_err(|_| {
                        HandlerError::new("sink_closed", "the session closed during the turn")
                    })?;
                }
                Ok(())
            }
        }

        // A real server loop consumes the client's commands and writes the wire.
        let mut server_side = MemoryTransport::new();
        server_side.queue_client(ClientMessage::Hello {
            id: None,
            protocol_version: PROTOCOL_VERSION,
            client_name: Some("close-cli".to_string()),
        });
        server_side.queue_client(start_turn("turn-1", "greet", AgentMode::Do));
        let mut server = Server::new(server_side, TurnHandler);
        server.run().await.expect("server loop");
        let (mut server_side, _handler) = server.into_parts();

        // Replay exactly what the server wrote into a fresh memory transport:
        // to the front end that is a pipe with bytes already waiting.
        let mut client_side = MemoryTransport::new();
        while let Some(message) = server_side.pop_outbound() {
            ServerTransport::send(&mut client_side, message)
                .await
                .expect("replay the server frame");
        }

        let mut client = AppClient::connect(client_side)
            .await
            .expect("handshake over the replayed wire");
        let mut events = client.subscribe();
        let mut text = String::new();
        let mut finished = None;
        while let Some(event) = events.recv().await {
            match event {
                CliEvent::TextDelta { text: chunk, .. } => text.push_str(&chunk),
                CliEvent::TurnFinished { reason, .. } => {
                    finished = Some(reason);
                    break;
                }
                CliEvent::Closed { .. } => break,
                _ => {}
            }
        }
        assert_eq!(text, "hello");
        assert_eq!(finished, Some(TurnEndReason::Completed));
    }
}
