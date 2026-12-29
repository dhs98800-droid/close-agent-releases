//! Events the kernel emits towards a front end, plus the state machines that
//! keep them consistent.
//!
//! # Wire shape
//!
//! Every message is a JSON object tagged with `type` in `snake_case`
//! (for example `{"type":"message_delta",...}`), matching the tag convention the
//! Web GUI already uses for its event stream. The tag set of [`ServerMessage`] is
//! closed: an unknown tag is an error, not something to ignore, because silently
//! dropping an event would leave the front end with a turn that never finishes.
//!
//! # Ordering and gaps
//!
//! Events that belong to a turn carry `turn_id` and a `seq` that starts at 1 and
//! increases by one per event **within that turn**. `seq` is not a transport
//! detail: a sender may drop queued messages under memory pressure (see
//! [`crate::transport`]), and a front end detects the gap by comparing `seq`
//! instead of silently rendering a broken transcript. `seq: 0` is reserved for
//! messages that are not part of any turn, such as the protocol-level
//! [`ServerMessage::Error`] produced by a failed handshake.
//!
//! A turn is bracketed by [`ServerMessage::TurnStarted`] and
//! [`ServerMessage::TurnFinished`]. [`TurnStream`] enforces that bracket, so a
//! cancelled turn cannot keep emitting deltas and an unstarted turn cannot emit
//! anything at all.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::AgentMode;

/// How many characters of tool arguments a [`ToolCallArgs`] preview keeps.
///
/// Arguments can be megabytes of file contents; a front end only shows a one-line
/// summary, so the protocol caps the preview instead of forwarding the payload.
pub const TOOL_ARGS_PREVIEW_CHARS: usize = 200;

/// How many characters of the COMPLETE arguments the protocol carries when the
/// payload is small enough to travel.
///
/// A front end that renders one honest line needs the whole argument object: a
/// patch's `+17 -0` is COUNTED from the payload, and a truncated payload would
/// produce a number nobody measured. So arguments up to this budget travel in
/// full; larger ones fall back to the preview alone.
pub const TOOL_ARGS_FULL_CHARS: usize = 8192;

/// How many characters of a tool's outcome text the protocol carries.
///
/// The front end shows the failure reason on the call's own line, so the text
/// has to travel; this is the cap that keeps a megabyte of stdout out of the
/// frame.
pub const TOOL_RESULT_TEXT_CHARS: usize = 4096;

/// A bounded summary of a tool call's arguments.
///
/// Front ends render tool cards from this, never from the full arguments: the
/// kernel keeps the real payload locally. The one exception is [`full`]: a
/// call whose arguments fit in [`TOOL_ARGS_FULL_CHARS`] travels complete, so a
/// front end can count a diff instead of guessing it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallArgs {
    /// The leading characters of the serialized arguments.
    pub preview: String,
    /// Byte length of the *original* serialized arguments, before truncation.
    pub bytes: usize,
    /// Whether `preview` is shorter than the original arguments.
    pub truncated: bool,
    /// The COMPLETE serialized arguments, when they fit in
    /// [`TOOL_ARGS_FULL_CHARS`].
    ///
    /// `None` for a call whose arguments are larger: the preview is all the
    /// protocol carries for it, and a front end must not count a diff it only
    /// saw part of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<String>,
}

impl ToolCallArgs {
    /// Summarize `raw` using [`TOOL_ARGS_PREVIEW_CHARS`].
    pub fn summarize(raw: &str) -> Self {
        Self::summarize_with(raw, TOOL_ARGS_PREVIEW_CHARS)
    }

    /// Summarize `raw`, keeping at most `limit` characters.
    ///
    /// Truncation is on a character boundary, so a multi-byte script is never cut
    /// in the middle of a code point. The complete arguments travel too when
    /// they fit in [`TOOL_ARGS_FULL_CHARS`].
    pub fn summarize_with(raw: &str, limit: usize) -> Self {
        let preview: String = raw.chars().take(limit).collect();
        let full = if raw.chars().count() <= TOOL_ARGS_FULL_CHARS {
            Some(raw.to_string())
        } else {
            None
        };
        Self {
            truncated: raw.chars().count() > limit,
            bytes: raw.len(),
            preview,
            full,
        }
    }
}

/// How much history a compaction pass removed.
///
/// The variants mirror `close_core::history_reduction::Level` so a front end can
/// show the same wording the kernel logs, and so escalation is visible: the
/// kernel starts at [`CompactLevel::ProtectedSkeleton`] and only reaches
/// [`CompactLevel::MinimalGenuine`] when lighter passes did not free enough
/// context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactLevel {
    /// Drop redundant structure but keep every message body.
    ProtectedSkeleton,
    /// Also drop attachment payloads.
    AttachmentFree,
    /// Also delete middle turns, keeping head and tail.
    MiddleDeletion,
    /// Also replace every tool result with a one-line stub.
    AllToolResults,
    /// Last resort: keep only the genuine recent exchange.
    MinimalGenuine,
}

impl CompactLevel {
    /// Every level, in escalation order.
    pub const ALL: [Self; 5] = [
        Self::ProtectedSkeleton,
        Self::AttachmentFree,
        Self::MiddleDeletion,
        Self::AllToolResults,
        Self::MinimalGenuine,
    ];

    /// The stable `snake_case` label used on the wire and in logs.
    pub fn label(self) -> &'static str {
        match self {
            Self::ProtectedSkeleton => "protected_skeleton",
            Self::AttachmentFree => "attachment_free",
            Self::MiddleDeletion => "middle_deletion",
            Self::AllToolResults => "all_tool_results",
            Self::MinimalGenuine => "minimal_genuine",
        }
    }

    /// Position in the escalation order, starting at 0.
    pub fn severity(self) -> u8 {
        match self {
            Self::ProtectedSkeleton => 0,
            Self::AttachmentFree => 1,
            Self::MiddleDeletion => 2,
            Self::AllToolResults => 3,
            Self::MinimalGenuine => 4,
        }
    }
}

impl fmt::Display for CompactLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The lifecycle state of one plan item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// Known, not started.
    Pending,
    /// The item the agent is working on right now.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Cannot proceed without something the agent does not have.
    Blocked,
}

impl PlanStatus {
    /// Whether `self` may become `next`.
    ///
    /// The graph is deliberately acyclic in the direction that matters:
    /// `Completed` is terminal, so a finished step can never silently reopen and
    /// make progress reporting oscillate. Re-queueing unfinished work is allowed
    /// (`InProgress` or `Blocked` back to `Pending`).
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Pending, Self::InProgress | Self::Blocked)
                | (
                    Self::InProgress,
                    Self::Completed | Self::Blocked | Self::Pending
                )
                | (Self::Blocked, Self::Pending | Self::InProgress)
        )
    }
}

impl fmt::Display for PlanStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Blocked => "blocked",
        };
        f.write_str(label)
    }
}

/// One step of the plan the agent is following.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    /// Stable identifier; the front end keys rows by it.
    pub id: String,
    /// Short human-readable title.
    pub title: String,
    /// Current lifecycle state.
    pub status: PlanStatus,
}

impl PlanItem {
    /// Build a pending item.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            status: PlanStatus::Pending,
        }
    }
}

/// Why a plan transition was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    /// Two items shared an id.
    #[error("duplicate plan item id `{id}`")]
    DuplicateId {
        /// The repeated id.
        id: String,
    },
    /// A transition named an id the plan does not contain.
    #[error("unknown plan item `{id}`")]
    UnknownItem {
        /// The id that was not found.
        id: String,
    },
    /// The item exists but may not move to the requested state.
    #[error("plan item `{id}` cannot move from {from} to {to}")]
    IllegalTransition {
        /// The item being moved.
        id: String,
        /// Its current state.
        from: PlanStatus,
        /// The refused target state.
        to: PlanStatus,
    },
    /// A second item was promoted while one was already in progress.
    #[error("plan item `{id}` cannot start: `{active}` is already in progress")]
    AlreadyActive {
        /// The item that was asked to start.
        id: String,
        /// The item that currently holds the active slot.
        active: String,
    },
}

/// A plan: ordered items plus the invariant that at most one item is in progress.
///
/// The invariant is what makes a single "current step" chip in the UI truthful.
/// `Plan` is deliberately not `Deserialize`: an unchecked deserialize would let a
/// wire payload carry two active steps, so a plan is only ever built through
/// [`Plan::new`]. The wire form of a plan is the plain item list carried by
/// [`ServerMessage::PlanUpdated`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    items: Vec<PlanItem>,
}

impl Plan {
    /// Build a plan, rejecting duplicate ids and more than one active item.
    pub fn new(items: Vec<PlanItem>) -> Result<Self, PlanError> {
        let plan = Self { items };
        plan.validate()?;
        Ok(plan)
    }

    /// All items, in display order.
    pub fn items(&self) -> &[PlanItem] {
        &self.items
    }

    /// The single item in progress, if any.
    pub fn active(&self) -> Option<&PlanItem> {
        self.items
            .iter()
            .find(|item| item.status == PlanStatus::InProgress)
    }

    /// Whether every item is completed. An empty plan is complete.
    pub fn is_complete(&self) -> bool {
        self.items
            .iter()
            .all(|item| item.status == PlanStatus::Completed)
    }

    /// Move item `id` to `status`.
    ///
    /// Moving an item to the state it already has is a successful no-op, so a
    /// retried command is harmless. Any other illegal move is
    /// [`PlanError::IllegalTransition`], and promoting a second item while one is
    /// active is [`PlanError::AlreadyActive`].
    pub fn transition(&mut self, id: &str, status: PlanStatus) -> Result<(), PlanError> {
        let index = self
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| PlanError::UnknownItem { id: id.to_string() })?;
        let from = self.items[index].status;
        if from == status {
            return Ok(());
        }
        if !from.can_transition_to(status) {
            return Err(PlanError::IllegalTransition {
                id: id.to_string(),
                from,
                to: status,
            });
        }
        if status == PlanStatus::InProgress {
            if let Some(active) = self
                .items
                .iter()
                .find(|i| i.status == PlanStatus::InProgress)
            {
                return Err(PlanError::AlreadyActive {
                    id: id.to_string(),
                    active: active.id.clone(),
                });
            }
        }
        self.items[index].status = status;
        Ok(())
    }

    fn validate(&self) -> Result<(), PlanError> {
        for (index, item) in self.items.iter().enumerate() {
            if self.items[..index].iter().any(|seen| seen.id == item.id) {
                return Err(PlanError::DuplicateId {
                    id: item.id.clone(),
                });
            }
        }
        let active: Vec<&PlanItem> = self
            .items
            .iter()
            .filter(|item| item.status == PlanStatus::InProgress)
            .collect();
        if let Some((first, rest)) = active.split_first() {
            if let Some(second) = rest.first() {
                return Err(PlanError::AlreadyActive {
                    id: second.id.clone(),
                    active: first.id.clone(),
                });
            }
        }
        Ok(())
    }
}

/// Why a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEndReason {
    /// The agent finished its loop.
    Completed,
    /// A client sent `cancel_turn` (or the user pressed stop).
    Cancelled,
    /// The loop stopped because of an unrecoverable error; an
    /// [`ServerMessage::Error`] with details precedes this event.
    Error,
}

/// The measured result of one tool call.
///
/// Not `Copy`: it carries the outcome TEXT, which is a string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutcome {
    /// Whether the tool reported success.
    pub ok: bool,
    /// Wall-clock time the call took, in milliseconds.
    pub duration_ms: u64,
    /// Process exit code, when the tool ran a process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The outcome text: the error message when the call failed, otherwise the
    /// head of its output.
    ///
    /// Bounded by [`TOOL_RESULT_TEXT_CHARS`]. A front end shows the reason on
    /// the call's own line, so the text travels with the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

impl ToolOutcome {
    /// A successful call with no process exit code (built-in tools).
    pub fn succeeded(duration_ms: u64) -> Self {
        Self {
            ok: true,
            duration_ms,
            exit_code: None,
            result: None,
        }
    }

    /// A failed shell call.
    pub fn failed(exit_code: i32, duration_ms: u64) -> Self {
        Self {
            ok: false,
            duration_ms,
            exit_code: Some(exit_code),
            result: None,
        }
    }
}

/// A message the kernel sends to a front end.
///
/// The `hello_ack` handshake reply shares this enum because both are server
/// output; every other variant is a turn event, and their tags are stable
/// (see [`crate::protocol`] for the versioning policy).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Handshake accepted. Sent exactly once, first.
    HelloAck {
        /// The request id of the `hello`, when it had one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The version both sides will speak for the rest of the session.
        protocol_version: crate::ProtocolVersion,
        /// Human-readable build version of the server, for logs.
        server_version: String,
        /// What this build implements, from [crate::capability::capabilities].
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// A turn began; its `seq` is 1.
    TurnStarted {
        /// The correlation id of the `start_turn` that created the turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// The mode the turn runs in.
        mode: AgentMode,
    },
    /// A chunk of assistant text.
    MessageDelta {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// The text chunk; chunks concatenate in `seq` order.
        text: String,
    },
    /// v5.0.0: a model-authored narration side note.
    ///
    /// The core strips `<narration>...</narration>` from the answer; this
    /// message carries the cleaned note beside the transcript. It is additive:
    /// an older peer that does not know the tag rejects it, so senders only emit
    /// it to peers that negotiated a version understanding `narration`;
    /// `seq` keeps the per-turn ordering with `message_delta`.
    Narration {
        /// The turn/task the note belongs to; `null` when unknown.
        #[serde(default)]
        task_id: Option<String>,
        /// The tool call the note is tied to, when any.
        #[serde(default)]
        call_id: Option<String>,
        /// The cleaned narration sentence (already stripped from the answer).
        text: String,
    },
    /// A tool call is about to run.
    ToolCallStarted {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// Identifier the approval and finish events refer to.
        call_id: String,
        /// Tool name, as registered in the tool registry.
        name: String,
        /// Bounded argument summary.
        args: ToolCallArgs,
    },
    /// A tool call finished.
    ToolCallFinished {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// The identifier from `tool_call_started`.
        call_id: String,
        /// Whether the tool reported success.
        ok: bool,
        /// Wall-clock duration in milliseconds.
        duration_ms: u64,
        /// Process exit code when the tool ran a process.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// The call's outcome text: the error message when it failed, otherwise
        /// the head of its output.
        ///
        /// Bounded by [`TOOL_RESULT_TEXT_CHARS`]. A front end shows the reason
        /// on the call's own line, so the text has to travel with the outcome.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
    },
    /// The plan changed; the payload is a full snapshot, not a delta.
    PlanUpdated {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// Every item, in display order.
        items: Vec<PlanItem>,
    },
    /// History was compacted mid-turn.
    ContextCompacted {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// Token count before compaction.
        tokens_before: u64,
        /// Token count after compaction.
        tokens_after: u64,
        /// How aggressive the pass was.
        level: CompactLevel,
    },
    /// Something went wrong.
    ///
    /// The four stable fields are `code`, `retriable`, `hint` and the request id;
    /// `message` is for a human. See [crate::error].
    Error {
        /// The request id of the command that failed, when it had one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The turn the error belongs to, when it is turn-scoped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        /// Per-turn sequence number, or 0 for a protocol-level error.
        seq: u64,
        /// Stable machine-readable code, e.g. `incompatible_protocol_version`.
        code: String,
        /// Human-readable explanation.
        message: String,
        /// Whether retrying the operation could succeed.
        retryable: bool,
        /// What to do next, when there is something useful to say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
    },
    /// A command was accepted. Sent to clients that negotiated 1.1 or newer.
    CommandAck {
        /// The request id the command carried.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The command tag, e.g. `start_turn`.
        command: String,
        /// The turn the command named, when it named one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        /// True when the command was a no-op because its effect already existed:
        /// a repeated `start_turn`, a repeated `cancel_turn`, or a second
        /// `approval_response`.
        #[serde(default)]
        duplicate: bool,
    },
    /// A tool call needs an answer before it may run.
    ApprovalRequest {
        /// The turn this approval blocks.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// The approval id `approval_response` must name.
        id: String,
        /// Tool name, as registered in the tool registry.
        tool: String,
        /// Stable digest of the serialized arguments; the payload stays local.
        args_digest: String,
        /// Unix milliseconds after which an unanswered request is denied.
        expires_at: u64,
    },
    /// v1.2: answer to `ping`.
    Pong {
        /// The request id the ping carried.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// Always `"ok"` when the daemon is healthy.
        status: String,
        /// Server build version.
        version: String,
        /// Negotiated protocol version.
        protocol_version: crate::ProtocolVersion,
        /// Daemon uptime in milliseconds.
        uptime_ms: u64,
        /// Number of sessions known to the daemon.
        sessions: usize,
        /// Number of turns waiting in per-session queues.
        queue_depth: usize,
    },
    /// v1.2: answer to `create_session`.
    SessionCreated {
        /// Correlation id of the create_session command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The session id that now exists.
        session_id: String,
        /// Session title.
        title: String,
        /// ISO-8601 creation timestamp.
        created_at: String,
    },
    /// v1.2: answer to `list_sessions`.
    SessionList {
        /// Correlation id of the list_sessions command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// Session summaries, newest first.
        sessions: Vec<SessionSummary>,
    },
    /// The turn ended; no further event carries this `turn_id`.
    TurnFinished {
        /// The turn that ended.
        turn_id: String,
        /// Per-turn sequence number.
        seq: u64,
        /// Why it ended.
        reason: TurnEndReason,
        /// A stable extra fact about the ending, e.g. `approval_timeout`.
        ///
        /// Optional on purpose: a new `reason` value would break every older
        /// client's parser, while an optional field is ignored by them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// v1.2: one session summary in a `session_list` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    /// Working directory the daemon runs this session's turns in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Whether a turn is running right now.
    pub running: bool,
    /// Turns waiting behind the running one.
    pub queued: usize,
}

impl ServerMessage {
    /// Every `type` this crate can send, for the documentation check.
    ///
    /// v5.0.0 note: `narration` is an additive tag outside this 1.2 baseline
    /// list because `tests/doc_coverage.rs` requires every TAGS entry to have a
    /// row in `docs/v3/PROTOCOL.md`, which this crate does not own. Add
    /// `"narration"` here together with that documentation row.
    pub const TAGS: [&'static str; 15] = [
        "hello_ack",
        "turn_started",
        "message_delta",
        "tool_call_started",
        "tool_call_finished",
        "plan_updated",
        "context_compacted",
        "error",
        "command_ack",
        "approval_request",
        "turn_finished",
        "pong",
        "session_created",
        "session_list",
        // v5.0.0: a model-authored [SAY] note beside the dialogue.
        "narration",
    ];

    /// The turn this message belongs to, when it is turn-scoped.
    pub fn turn_id(&self) -> Option<&str> {
        match self {
            Self::HelloAck { .. }
            | Self::CommandAck { .. }
            | Self::Pong { .. }
            | Self::SessionCreated { .. }
            | Self::SessionList { .. }
            | Self::Narration { .. } => None,
            Self::ApprovalRequest { turn_id, .. } => Some(turn_id),
            Self::TurnStarted { turn_id, .. }
            | Self::MessageDelta { turn_id, .. }
            | Self::ToolCallStarted { turn_id, .. }
            | Self::ToolCallFinished { turn_id, .. }
            | Self::PlanUpdated { turn_id, .. }
            | Self::ContextCompacted { turn_id, .. }
            | Self::TurnFinished { turn_id, .. } => Some(turn_id),
            Self::Error { turn_id, .. } => turn_id.as_deref(),
        }
    }

    /// Whether this message closes a turn.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::TurnFinished { .. })
    }

    /// The per-turn sequence number, when the message is a turn event.
    pub fn seq(&self) -> Option<u64> {
        match self {
            Self::HelloAck { .. }
            | Self::CommandAck { .. }
            | Self::Pong { .. }
            | Self::SessionCreated { .. }
            | Self::SessionList { .. }
            | Self::Narration { .. } => None,
            Self::TurnStarted { seq, .. }
            | Self::MessageDelta { seq, .. }
            | Self::ToolCallStarted { seq, .. }
            | Self::ToolCallFinished { seq, .. }
            | Self::PlanUpdated { seq, .. }
            | Self::ContextCompacted { seq, .. }
            | Self::ApprovalRequest { seq, .. }
            | Self::TurnFinished { seq, .. } => Some(*seq),
            Self::Error { seq, .. } => Some(*seq),
        }
    }

    /// Attach (or clear) the correlation id, where the message has the field.
    ///
    /// The server calls this on the way out for the message that answers a
    /// command; all other events are correlated by `turn_id` + `seq`.
    pub fn set_request_id(&mut self, id: Option<String>) {
        match self {
            Self::HelloAck { request_id, .. }
            | Self::TurnStarted { request_id, .. }
            | Self::Error { request_id, .. }
            | Self::CommandAck { request_id, .. }
            | Self::Pong { request_id, .. }
            | Self::SessionCreated { request_id, .. }
            | Self::SessionList { request_id, .. } => *request_id = id,
            _ => {}
        }
    }
}

/// Why a [`TurnStream`] refused to produce an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// `turn_started` was emitted twice for one turn.
    #[error("turn_started was already emitted for this turn")]
    AlreadyStarted,
    /// An event was emitted before `turn_started`.
    #[error("turn_started must be emitted before any other event")]
    NotStarted,
    /// The turn already finished; the front end is expected to stop reading it.
    #[error("turn is finished; no further events are allowed")]
    Finished,
}

/// Produces one turn's events with a per-turn `seq` and a lifecycle guard.
///
/// A stream emits [`ServerMessage::TurnStarted`] once, then any number of events,
/// then exactly one [`ServerMessage::TurnFinished`]. After that every call fails
/// with [`StreamError::Finished`], which is what makes "cancel, then stop emitting
/// deltas" a property of the type rather than a convention callers must remember.
#[derive(Clone, Debug)]
pub struct TurnStream {
    turn_id: String,
    request_id: Option<String>,
    mode: AgentMode,
    next_seq: u64,
    started: bool,
    finished: bool,
}

impl TurnStream {
    /// Create the stream for `turn_id`. The first event must be
    /// [`Self::turn_started`].
    pub fn new(turn_id: impl Into<String>, mode: AgentMode) -> Self {
        Self {
            turn_id: turn_id.into(),
            request_id: None,
            mode,
            next_seq: 1,
            started: false,
            finished: false,
        }
    }

    /// Stamp the correlation id of the request that created this turn.
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// The turn this stream produces.
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// Whether `turn_started` has been emitted.
    pub fn is_started(&self) -> bool {
        self.started
    }

    /// Whether the turn has been closed.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// The `seq` the next event will carry.
    ///
    /// Exposed so a sender that drops a message can log the gap it created.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Emit `turn_started`. Fails if the turn already started or already ended.
    pub fn turn_started(&mut self) -> Result<ServerMessage, StreamError> {
        if self.finished {
            return Err(StreamError::Finished);
        }
        if self.started {
            return Err(StreamError::AlreadyStarted);
        }
        self.started = true;
        Ok(ServerMessage::TurnStarted {
            request_id: self.request_id.clone(),
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            mode: self.mode,
        })
    }

    /// Emit a text chunk.
    pub fn delta(&mut self, text: impl Into<String>) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::MessageDelta {
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            text: text.into(),
        })
    }

    /// v5.0.0: emit a model-authored narration side note.
    pub fn narration(
        &mut self,
        text: impl Into<String>,
        call_id: Option<String>,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        let _ = self.take_seq();
        Ok(ServerMessage::Narration {
            task_id: Some(self.turn_id.clone()),
            call_id,
            text: text.into(),
        })
    }

    /// Emit `tool_call_started`.
    pub fn tool_started(
        &mut self,
        call_id: impl Into<String>,
        name: impl Into<String>,
        args: ToolCallArgs,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::ToolCallStarted {
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            call_id: call_id.into(),
            name: name.into(),
            args,
        })
    }

    /// Emit `tool_call_finished`.
    pub fn tool_finished(
        &mut self,
        call_id: impl Into<String>,
        outcome: ToolOutcome,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::ToolCallFinished {
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            call_id: call_id.into(),
            ok: outcome.ok,
            duration_ms: outcome.duration_ms,
            exit_code: outcome.exit_code,
            result: outcome.result,
        })
    }

    /// Emit a full plan snapshot.
    pub fn plan_updated(&mut self, plan: &Plan) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::PlanUpdated {
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            items: plan.items().to_vec(),
        })
    }

    /// Emit `context_compacted`.
    pub fn context_compacted(
        &mut self,
        tokens_before: u64,
        tokens_after: u64,
        level: CompactLevel,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::ContextCompacted {
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            tokens_before,
            tokens_after,
            level,
        })
    }

    /// Emit a protocol approval request.
    ///
    /// The id is the one `approval_response` must carry; `expires_at` is Unix
    /// milliseconds, and an unanswered request is denied at that instant (see
    /// [crate::approval]).
    pub fn approval_request(
        &mut self,
        id: impl Into<String>,
        tool: impl Into<String>,
        args_digest: impl Into<String>,
        expires_at: u64,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::ApprovalRequest {
            turn_id: self.turn_id.clone(),
            seq: self.take_seq(),
            id: id.into(),
            tool: tool.into(),
            args_digest: args_digest.into(),
            expires_at,
        })
    }

    /// Emit a turn-scoped error.
    ///
    /// A tool failure does not end the turn, so this does not close the stream;
    /// call [`Self::finish`] for that.
    pub fn error(
        &mut self,
        code: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        Ok(ServerMessage::Error {
            request_id: None,
            turn_id: Some(self.turn_id.clone()),
            seq: self.take_seq(),
            code: code.into(),
            message: message.into(),
            retryable,
            hint: None,
        })
    }

    /// Emit `turn_finished` and close the stream.
    pub fn finish(&mut self, reason: TurnEndReason) -> Result<ServerMessage, StreamError> {
        self.finish_with_detail(reason, None)
    }

    /// Emit `turn_finished` with a stable extra fact, e.g. `approval_timeout`.
    pub fn finish_with_detail(
        &mut self,
        reason: TurnEndReason,
        detail: Option<String>,
    ) -> Result<ServerMessage, StreamError> {
        self.ensure_open()?;
        let seq = self.take_seq();
        self.finished = true;
        Ok(ServerMessage::TurnFinished {
            turn_id: self.turn_id.clone(),
            seq,
            reason,
            detail,
        })
    }

    fn ensure_open(&self) -> Result<(), StreamError> {
        if self.finished {
            return Err(StreamError::Finished);
        }
        if !self.started {
            return Err(StreamError::NotStarted);
        }
        Ok(())
    }

    fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }
}
