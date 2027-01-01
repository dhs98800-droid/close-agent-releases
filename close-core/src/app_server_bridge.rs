//! Bridge from the close-core event model to the close-app-server wire protocol
//! (and back again, for commands).
//!
//! # Why this module exists
//!
//! close-app-server owns the vocabulary a front end speaks: [ServerMessage] out,
//! [ClientMessage] in, every message tagged and sequence numbered. The kernel does
//! not speak that vocabulary directly - it publishes its own events (LoopEvent,
//! tool results, phase changes) and takes plain calls. This module is the one place
//! that translates between the two, so neither side has to learn the other's
//! shapes.
//!
//! It is deliberately **pure**: no IO, no clock, no subscribers, no globals, no
//! interior mutability. One call in, one value out, the same answer every time.
//! That is what makes the translation table unit-testable, and it is why the
//! caller - not the bridge - owns all mutable state, including the counters in
//! [BridgeStats].
//!
//! # The mapping table
//!
//! | core event | wire message |
//! |---|---|
//! | [CoreEvent::TurnStarted] | [ServerMessage::TurnStarted] |
//! | [CoreEvent::TextDelta] | [ServerMessage::MessageDelta] |
//! | [CoreEvent::ToolCallStarted] | [ServerMessage::ToolCallStarted] |
//! | [CoreEvent::ToolCallFinished] | [ServerMessage::ToolCallFinished] |
//! | [CoreEvent::PlanUpdated] | [ServerMessage::PlanUpdated] |
//! | [CoreEvent::ContextCompacted] | [ServerMessage::ContextCompacted] |
//! | [CoreEvent::Error] | [ServerMessage::Error] |
//! | [CoreEvent::TurnFinished] | [ServerMessage::TurnFinished] |
//!
//! Four core events are mapped to nothing **on purpose**; they are documented on
//! [CoreEvent] and reported as [EventMapping::Skipped] with a reason, so a caller
//! that expected a message can see exactly what was dropped and why.
//!
//! # Sequence numbers
//!
//! Every turn-scoped protocol message carries a per-turn seq that starts at 1 and
//! increases by one per event. A pure function cannot invent that number, so each
//! [CoreEvent] carries the seq the kernel assigned and the bridge passes it
//! through untouched. Ordering is the caller's contract, not the bridge's.
//!
//! # No panics
//!
//! Nothing here panics and nothing here unwraps. A malformed payload (a blank
//! turn_id, a blank error code) becomes [EventMapping::Failed] with the defect
//! named, and [map_event] - which answers Option - turns that into None. Counting
//! a failure separately from a deliberate skip is the whole point of
//! [BridgeStats::failed].

use std::time::Duration;

use close_app_server::{
    TOOL_RESULT_TEXT_CHARS,
    AgentMode, ClientMessage, CompactLevel, Decision, PlanItem, ServerMessage, ToolCallArgs,
    TurnEndReason,
};

use crate::agent::AgentPhase;
use crate::context_budget::Pressure;
use crate::event::CompactReason;
use crate::history_reduction::Level;
use crate::tool::{ToolCall, ToolResult};
use crate::turn_outcome::Terminal;

/// One event the kernel can publish, in the shape the bridge consumes.
///
/// This is the kernel side of the translation, built from the types close-core
/// already has: [ToolCall] and [ToolResult] from the tool registry, [Level] from
/// history_reduction, [CompactReason] from event, [Pressure] from context_budget,
/// [Terminal] from turn_outcome and [AgentPhase] from agent. Nothing is invented:
/// where close-core has no type yet (a task plan, a session mode) the event
/// carries the protocol's own type and says so.
///
/// # Deliberately unmapped variants
///
/// These variants exist because the kernel really publishes them, and the
/// protocol has no tag for them. A front end that needs them must read the
/// kernel's own stream; inventing a message tag here would change a wire contract
/// this crate does not own.
///
/// * [CoreEvent::ContextPressure] - a UI meter ("context 71% full"). It is
///   advisory and repeats on every request, so forwarding it would flood the turn
///   without adding state the front end can act on.
/// * [CoreEvent::AdvisorConsulted] - second-model review telemetry; it is
///   log-facing, and the protocol's transcript has no advisor row.
/// * [CoreEvent::PhaseChanged] - loop bookkeeping. On the wire a turn is bracketed
///   by turn_started / turn_finished; an intermediate phase is not a state a front
///   end may act on.
/// * [CoreEvent::ToolProgress] - a line streamed by
///   [crate::tool::Tool::run_with_progress]. The protocol carries a bounded
///   argument preview and a final outcome, not a live tool output stream.
#[derive(Debug, Clone)]
pub enum CoreEvent {
    /// A turn began; seq is the turn's first number (1 for a fresh turn).
    TurnStarted {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// The mode the turn runs in.
        mode: AgentMode,
    },
    /// A chunk of assistant text. Empty chunks are legal and are mapped, so a
    /// provider that emits one cannot silently break the sequence.
    TextDelta {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// The text chunk, verbatim; Unicode is never rewritten.
        text: String,
    },
    /// A tool call is about to run.
    ToolCallStarted {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// The registry's own call record; the bridge summarises its arguments.
        call: ToolCall,
    },
    /// A tool call finished.
    ToolCallFinished {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// The registry's result: success becomes ok, duration_ms is the fallback
        /// duration, and the exit_code=N line in output becomes the protocol's
        /// exit_code.
        result: ToolResult,
        /// The loop's own measurement of the dispatch, when it took one.
        ///
        /// This differs from [ToolResult::duration_ms] because the registry times
        /// the tool *body* while the loop times the whole dispatch, including the
        /// wait on the approval card (crate::approval). When present it wins; when
        /// absent the registry's number is used.
        elapsed: Option<Duration>,
    },
    /// The plan changed; the payload is a full snapshot, not a delta.
    ///
    /// close-core has no task-plan type yet, so the items are the protocol's
    /// [PlanItem]. The bridge does not validate them: Plan's "at most one item in
    /// progress" invariant belongs to whoever built the snapshot, and a bridge
    /// that silently dropped a second active row would hide that bug.
    PlanUpdated {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// Every item, in display order.
        items: Vec<PlanItem>,
    },
    /// History was compacted mid-turn.
    ///
    /// Mirrors [crate::event::LoopEvent::ContextCompacted] plus the two facts the
    /// wire needs: the token counts around the pass, and the reduction rung
    /// ([Level], which the protocol mirrors 1:1 as [CompactLevel]). The reason has
    /// **no** wire field - the protocol does not distinguish an automatic pass
    /// from a manual one - so the mapping drops it; it stays available to the
    /// caller's log.
    ContextCompacted {
        /// The turn this event belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// Token count before the pass, as the kernel measured it.
        tokens_before: u64,
        /// Token count after the pass.
        tokens_after: u64,
        /// Which reduction rung ran.
        level: Level,
        /// Who asked for it. Log-only; see the variant docs.
        reason: CompactReason,
    },
    /// Something went wrong.
    ///
    /// A failure does **not** end the turn (a tool error is reported and the loop
    /// continues), so this maps to a turn-scoped error and not to turn_finished.
    /// A None turn_id is the protocol's protocol-level error (a failed handshake),
    /// which carries seq 0; the bridge preserves both as given.
    Error {
        /// The turn the error belongs to, when it is turn-scoped.
        turn_id: Option<String>,
        /// Per-turn sequence number, or 0 for a protocol-level error.
        seq: u64,
        /// Stable machine-readable code, e.g. provider_timeout.
        code: String,
        /// Human-readable explanation.
        message: String,
        /// Whether retrying the operation could succeed.
        retryable: bool,
    },
    /// The turn ended; no further event carries this turn_id.
    TurnFinished {
        /// The turn that ended.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// How the turn settled, as turn_outcome::classify decided it.
        terminal: Terminal,
    },
    /// Context pressure rose (LoopEvent::ContextPressure). Skipped on purpose; see
    /// the enum docs.
    ContextPressure {
        /// The turn this pressure was measured in.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// The policy level reached.
        pressure: Pressure,
        /// Tokens the transcript is estimated to occupy.
        used: u64,
        /// The window being budgeted against.
        window: u64,
    },
    /// The advisor was consulted (LoopEvent::AdvisorConsulted). Skipped on
    /// purpose; see the enum docs.
    AdvisorConsulted {
        /// The turn the review belongs to.
        turn_id: String,
        /// Per-turn sequence number assigned by the kernel.
        seq: u64,
        /// The advisor model's identifier.
        model: String,
        /// The advisor's verdict, as it reported it.
        verdict: String,
        /// How long the consult took, in milliseconds.
        latency_ms: u64,
    },
    /// The loop's phase machine moved (AgentPhase). Skipped on purpose; see the
    /// enum docs.
    PhaseChanged {
        /// The turn, when the phase belongs to one (Idle does not).
        turn_id: Option<String>,
        /// The phase the loop entered.
        phase: AgentPhase,
    },
    /// A tool streamed a progress line. Skipped on purpose; see the enum docs.
    ToolProgress {
        /// The turn the call belongs to.
        turn_id: String,
        /// The call_id from ToolCallStarted.
        call_id: String,
        /// One streamed output line, verbatim.
        line: String,
    },
}

/// One command the kernel can act on, in the shape the bridge produces.
///
/// close-core has no client-command type yet, so this DTO lives here and carries
/// the protocol's [AgentMode] and [Decision] rather than a duplicate enum: two
/// spellings of "plan vs do" on one machine is exactly the drift this bridge
/// exists to prevent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreCommand {
    /// Begin a turn with the user's prompt.
    StartTurn {
        /// Caller-chosen turn identifier.
        turn_id: String,
        /// The user's request, verbatim.
        prompt: String,
        /// The mode the turn starts in; set_mode may change it later.
        mode: AgentMode,
    },
    /// Stop a running turn.
    CancelTurn {
        /// The turn to stop.
        turn_id: String,
        /// Why it was stopped, for the transcript.
        reason: Option<String>,
    },
    /// Answer a pending tool approval.
    ApproveTool {
        /// The call_id from tool_call_started.
        call_id: String,
        /// The user's answer.
        decision: Decision,
    },
    /// Change the mode of the session.
    SetMode {
        /// The new mode, applied to the next turn.
        mode: AgentMode,
    },
}

/// What [classify_event] decided for one core event.
///
/// The three arms are what the counters in [BridgeStats] count, and the strings
/// are the audit trail: a skip says why the event was dropped, a failure says what
/// was wrong with it. Neither is silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventMapping {
    /// The event became a protocol message.
    Message(ServerMessage),
    /// The event has no protocol counterpart on purpose.
    Skipped(&'static str),
    /// The event should have mapped, but its payload was unusable.
    Failed(&'static str),
}

impl EventMapping {
    /// The message, when the event mapped; None for a skip or a failure.
    pub fn into_message(self) -> Option<ServerMessage> {
        match self {
            Self::Message(message) => Some(message),
            Self::Skipped(_) | Self::Failed(_) => None,
        }
    }
}

/// How many events a bridge session translated, skipped and failed.
///
/// The counters are held by the **caller**, not by the bridge, because the bridge
/// has no state: create one per connection (or per process), pass it to
/// [BridgeStats::record_event], and read it whenever something looks wrong. A
/// rising skipped count is the signal "the kernel published an event no front end
/// saw"; a non-zero failed count is the signal "an event reached the bridge in a
/// shape it could not express" - that one is always a bug worth fixing, unlike a
/// skip, which is often deliberate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BridgeStats {
    /// Events that became a protocol message.
    pub mapped: usize,
    /// Events that were deliberately not mapped (see [CoreEvent]).
    pub skipped: usize,
    /// Events that should have mapped but carried an unusable payload.
    pub failed: usize,
}

impl BridgeStats {
    /// A zeroed counter set.
    pub const fn new() -> Self {
        Self {
            mapped: 0,
            skipped: 0,
            failed: 0,
        }
    }

    /// Translate one event, count the outcome, and return the message if any.
    ///
    /// This is [classify_event] plus accounting; use [map_event] when the counters
    /// are not wanted.
    pub fn record_event(&mut self, event: &CoreEvent) -> Option<ServerMessage> {
        match classify_event(event) {
            EventMapping::Message(message) => {
                self.mapped += 1;
                Some(message)
            }
            EventMapping::Skipped(_) => {
                self.skipped += 1;
                None
            }
            EventMapping::Failed(_) => {
                self.failed += 1;
                None
            }
        }
    }

    /// Every event seen, in all three arms.
    pub const fn total(&self) -> usize {
        self.mapped + self.skipped + self.failed
    }

    /// Whether every event was translated: no skips and no failures.
    ///
    /// A clean bridge is not the same as a correct one - a deliberate skip is
    /// still a clean run - so read mapped alongside this when the question is "did
    /// the turn reach the front end".
    pub const fn is_clean(&self) -> bool {
        self.skipped == 0 && self.failed == 0
    }
}

/// Map one core event to a protocol message.
///
/// Returns None both for an event that has no protocol counterpart on purpose and
/// for one whose payload was unusable; use [classify_event] or
/// [BridgeStats::record_event] when that difference matters.
pub fn map_event(event: &CoreEvent) -> Option<ServerMessage> {
    classify_event(event).into_message()
}

/// Map one core event, naming why it did not map when it did not.
pub fn classify_event(event: &CoreEvent) -> EventMapping {
    match event {
        CoreEvent::TurnStarted {
            turn_id,
            seq,
            mode,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => EventMapping::Message(ServerMessage::TurnStarted {
                request_id: None,
                turn_id,
                seq: *seq,
                mode: *mode,
            }),
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::TextDelta {
            turn_id,
            seq,
            text,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => EventMapping::Message(ServerMessage::MessageDelta {
                turn_id,
                seq: *seq,
                text: text.clone(),
            }),
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::ToolCallStarted {
            turn_id,
            seq,
            call,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => {
                if call.id.trim().is_empty() {
                    return EventMapping::Failed(
                        "tool_call_started needs a non-empty call_id so its finish can be matched",
                    );
                }
                EventMapping::Message(ServerMessage::ToolCallStarted {
                    turn_id,
                    seq: *seq,
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    args: ToolCallArgs::summarize(&call.arguments.to_string()),
                })
            }
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::ToolCallFinished {
            turn_id,
            seq,
            result,
            elapsed,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => EventMapping::Message(ServerMessage::ToolCallFinished {
                turn_id,
                seq: *seq,
                call_id: result.call_id.clone(),
                ok: result.success,
                duration_ms: elapsed
                    .map(duration_to_millis)
                    .unwrap_or(result.duration_ms),
                exit_code: exit_code_of(result),
                result: result_text(result),
            }),
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::PlanUpdated {
            turn_id,
            seq,
            items,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => EventMapping::Message(ServerMessage::PlanUpdated {
                turn_id,
                seq: *seq,
                items: items.clone(),
            }),
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::ContextCompacted {
            turn_id,
            seq,
            tokens_before,
            tokens_after,
            level,
            reason: _,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => EventMapping::Message(ServerMessage::ContextCompacted {
                turn_id,
                seq: *seq,
                tokens_before: *tokens_before,
                tokens_after: *tokens_after,
                level: compact_level(*level),
            }),
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::Error {
            turn_id,
            seq,
            code,
            message,
            retryable,
        } => {
            // A blank turn id is only a defect when an id was claimed at all: None
            // is the protocol-level error and stays legal.
            if let Some(turn_id) = turn_id.as_deref() {
                if let Err(defect) = usable_turn_id(turn_id) {
                    return EventMapping::Failed(defect);
                }
            }
            if code.trim().is_empty() {
                return EventMapping::Failed(
                    "error needs a stable machine-readable code; a front end cannot match a blank one",
                );
            }
            EventMapping::Message(ServerMessage::Error {
                request_id: None,
                turn_id: turn_id.clone(),
                seq: *seq,
                code: code.clone(),
                message: message.clone(),
                retryable: *retryable,
                hint: None,
            })
        }
        CoreEvent::TurnFinished {
            turn_id,
            seq,
            terminal,
        } => match usable_turn_id(turn_id) {
            Ok(turn_id) => EventMapping::Message(ServerMessage::TurnFinished {
                turn_id,
                seq: *seq,
                reason: turn_end_reason(terminal),
                detail: None,
            }),
            Err(defect) => EventMapping::Failed(defect),
        },
        CoreEvent::ContextPressure { .. } => {
            EventMapping::Skipped("context pressure is a UI meter; the protocol has no tag for it")
        }
        CoreEvent::AdvisorConsulted { .. } => EventMapping::Skipped(
            "advisor telemetry has no protocol tag; it stays on the kernel's own stream",
        ),
        CoreEvent::PhaseChanged { .. } => EventMapping::Skipped(
            "agent phases are loop bookkeeping; the wire brackets a turn with turn_started/turn_finished",
        ),
        CoreEvent::ToolProgress { .. } => EventMapping::Skipped(
            "streamed tool output has no protocol tag; tool_call_started carries an args preview and tool_call_finished the outcome",
        ),
    }
}

/// Map one client command to a core command.
///
/// Returns None for the two commands the kernel never sees:
///
/// * [ClientMessage::Hello] is answered by [close_app_server::negotiate] before any
///   kernel state exists;
/// * [ClientMessage::Shutdown] ends the server process, which is the transport's
///   job, not a turn's.
///
/// A None here is therefore a routing decision, not a dropped message.
///
/// This does **not** validate: [ClientMessage::validate] owns the "empty turn id /
/// empty prompt" rules, and running them twice would give two places to disagree.
pub fn map_command(command: &ClientMessage) -> Option<CoreCommand> {
    match command {
        ClientMessage::StartTurn {
            turn_id,
            prompt,
            mode,
            ..
        } => Some(CoreCommand::StartTurn {
            turn_id: turn_id.clone(),
            prompt: prompt.clone(),
            mode: *mode,
        }),
        ClientMessage::CancelTurn {
            turn_id, reason, ..
        } => Some(CoreCommand::CancelTurn {
            turn_id: turn_id.clone(),
            reason: reason.clone(),
        }),
        ClientMessage::ApproveTool {
            call_id, decision, ..
        } => Some(CoreCommand::ApproveTool {
            call_id: call_id.clone(),
            decision: *decision,
        }),
        ClientMessage::ApprovalResponse { id, decision } => Some(CoreCommand::ApproveTool {
            call_id: id.clone(),
            decision: if decision.is_allow() {
                Decision::Approve
            } else {
                Decision::Deny
            },
        }),
        ClientMessage::SetMode { mode, .. } => Some(CoreCommand::SetMode { mode: *mode }),
        // v1.2 daemon command: the embedded bridge is single-session, so the
        // session id is ignored and the prompt maps onto StartTurn.
        ClientMessage::SubmitTurn {
            turn_id,
            prompt,
            mode,
            ..
        } => Some(CoreCommand::StartTurn {
            turn_id: turn_id.clone(),
            prompt: prompt.clone(),
            mode: *mode,
        }),
        ClientMessage::Hello { .. }
        | ClientMessage::Resume { .. }
        | ClientMessage::Shutdown { .. }
        | ClientMessage::Authenticate { .. }
        | ClientMessage::Ping { .. }
        | ClientMessage::CreateSession { .. }
        | ClientMessage::ListSessions { .. }
        | ClientMessage::Unknown => None,
    }
}

/// Convert a measured [Duration] to the protocol's whole milliseconds.
///
/// The kernel times a dispatch with Instant::elapsed(), a Duration; the wire speaks
/// whole milliseconds. Two properties matter here:
///
/// * **saturating, not wrapping** - a plain as-u64 cast wraps past roughly 584
///   million years, and a wrapped duration would report a fast call for a call
///   that never returned; a saturated u64::MAX is obviously wrong instead of
///   plausibly wrong;
/// * **truncating, not rounding** - sub-millisecond work reports 0 ms, which is
///   truthful at this resolution and keeps a 0.6 ms call from reading as 1 ms.
pub fn duration_to_millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// The process exit code a tool result reports, if it reports one.
///
/// The single source of that rule is [crate::agent::parse_exit_code], which reads
/// the exit_code=N line the exec tools print. A built-in tool that ran no process
/// answers None - never a fake 0, because "did not run a process" and "ran and
/// exited 0" are different facts on the wire.
pub fn exit_code_of(result: &ToolResult) -> Option<i32> {
    // P2-34: only an exec tool's output carries a process exit code. Scanning
    // ANY tool's text for "exit_code=" let a read_file / grep of a log, test
    // fixture or source line report a process exit code that never existed on
    // the wire. The tool name is the discriminator, and the same list the
    // agent loop uses for evidence commands decides it.
    if !crate::agent::is_evidence_command_tool(&result.name) {
        return None;
    }
    crate::agent::parse_exit_code(&result.output)
}

/// The outcome text a front end shows on the call's OWN line.
///
/// A failed call's output carries its error message ("Error: read_file: path
/// not found: ..."), and a successful call's output carries what it produced.
/// The text is bounded by [TOOL_RESULT_TEXT_CHARS] so a megabyte of stdout
/// stays out of the frame; the front end clips the reason to one line anyway.
pub fn result_text(result: &ToolResult) -> Option<String> {
    let text = result.output.trim();
    if text.is_empty() {
        return None;
    }
    Some(text.chars().take(TOOL_RESULT_TEXT_CHARS).collect())
}

/// The protocol's compaction rung for a kernel reduction [Level].
///
/// The two ladders are the same five rungs in the same order - close-app-server
/// documents its CompactLevel as mirroring this enum - so the mapping is 1:1 with
/// no guessing.
fn compact_level(level: Level) -> CompactLevel {
    match level {
        Level::ProtectedSkeleton => CompactLevel::ProtectedSkeleton,
        Level::AttachmentFree => CompactLevel::AttachmentFree,
        Level::MiddleDeletion => CompactLevel::MiddleDeletion,
        Level::AllToolResults => CompactLevel::AllToolResults,
        Level::MinimalGenuine => CompactLevel::MinimalGenuine,
    }
}

/// The wire's end reason for a settled turn.
///
/// The protocol has three reasons: completed, cancelled and error. [Terminal] has
/// five: done, needs_input, blocked, failed and cancelled. Only a user stop is a
/// cancelled turn; done is completed; needs_input / blocked are also completed,
/// because the loop ran to its end and stopped for a reason it stated. A broken
/// turn is the wire's error reason — never cancelled: a cancelled turn and a
/// provider failure are different outcomes, and reporting failure as cancelled
/// left the topbar pill contradicting GET /api/state ("failed").
fn turn_end_reason(terminal: &Terminal) -> TurnEndReason {
    match terminal {
        Terminal::Cancelled => TurnEndReason::Cancelled,
        Terminal::Failed { .. } => TurnEndReason::Error,
        Terminal::Done | Terminal::NeedsInput | Terminal::Blocked => TurnEndReason::Completed,
    }
}

/// A turn id usable on the wire, or the defect that makes it unusable.
///
/// The protocol requires a non-empty turn_id on every turn-scoped message and keys
/// the front end's transcript by it, so a blank one is a defect rather than a
/// value to pass through.
fn usable_turn_id(turn_id: &str) -> Result<String, &'static str> {
    if turn_id.trim().is_empty() {
        return Err("turn-scoped event needs a non-empty turn_id");
    }
    Ok(turn_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use close_app_server::PlanStatus;

    fn call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args,
        }
    }

    fn result(call_id: &str, success: bool, output: &str, duration_ms: u64) -> ToolResult {
        ToolResult {
            call_id: call_id.to_string(),
            name: "run_shell".to_string(),
            success,
            output: output.to_string(),
            duration_ms,
        }
    }

    fn finished(result: ToolResult, elapsed: Option<Duration>) -> CoreEvent {
        CoreEvent::ToolCallFinished {
            turn_id: "t1".to_string(),
            seq: 4,
            result,
            elapsed,
        }
    }

    #[test]
    fn turn_started_maps_with_mode_and_seq() {
        let ev = CoreEvent::TurnStarted {
            turn_id: "t1".to_string(),
            seq: 1,
            mode: AgentMode::Plan,
        };
        assert_eq!(
            map_event(&ev),
            Some(ServerMessage::TurnStarted {
                request_id: None,
                turn_id: "t1".to_string(),
                seq: 1,
                mode: AgentMode::Plan,
            })
        );
    }

    #[test]
    fn text_delta_maps_verbatim() {
        let ev = CoreEvent::TextDelta {
            turn_id: "t1".to_string(),
            seq: 2,
            text: "hello".to_string(),
        };
        assert_eq!(
            map_event(&ev),
            Some(ServerMessage::MessageDelta {
                turn_id: "t1".to_string(),
                seq: 2,
                text: "hello".to_string(),
            })
        );
    }

    #[test]
    fn unicode_text_survives_unrewritten() {
        let text = "\u{5df2}\u{5b8c}\u{6210} OK \u{65e5}\u{672c}\u{8a9e} \u{90e8}\u{5206}";
        let ev = CoreEvent::TextDelta {
            turn_id: "\u{56de}\u{5408}-1".to_string(),
            seq: 3,
            text: text.to_string(),
        };
        match map_event(&ev) {
            Some(ServerMessage::MessageDelta {
                turn_id,
                text: got,
                seq,
            }) => {
                assert_eq!(turn_id, "\u{56de}\u{5408}-1");
                assert_eq!(got, text);
                assert_eq!(got.chars().count(), text.chars().count());
                assert_eq!(seq, 3);
            }
            other => panic!("expected a delta, got {other:?}"),
        }
    }

    #[test]
    fn empty_text_delta_is_still_mapped() {
        // An empty chunk is legal on the wire; dropping it would make the front
        // end see a seq gap it cannot explain.
        let ev = CoreEvent::TextDelta {
            turn_id: "t1".to_string(),
            seq: 5,
            text: String::new(),
        };
        assert_eq!(
            map_event(&ev),
            Some(ServerMessage::MessageDelta {
                turn_id: "t1".to_string(),
                seq: 5,
                text: String::new(),
            })
        );
    }

    #[test]
    fn tool_call_started_summarises_arguments() {
        let args = serde_json::json!({"command": "ls -la", "note": "runtime"});
        let raw = args.to_string();
        let ev = CoreEvent::ToolCallStarted {
            turn_id: "t1".to_string(),
            seq: 3,
            call: call("c1", "run_shell", args),
        };
        match map_event(&ev) {
            Some(ServerMessage::ToolCallStarted {
                call_id,
                name,
                args: preview,
                turn_id,
                seq,
            }) => {
                assert_eq!(call_id, "c1");
                assert_eq!(name, "run_shell");
                assert_eq!(turn_id, "t1");
                assert_eq!(seq, 3);
                assert_eq!(preview.preview, raw);
                assert_eq!(preview.bytes, raw.len());
                assert!(!preview.truncated);
            }
            other => panic!("expected tool_call_started, got {other:?}"),
        }
    }

    #[test]
    fn small_tool_arguments_travel_complete_so_a_front_end_can_count_the_diff() {
        // R24: a front end that renders ONE honest line counts a patch's
        // "+17 -0" from the payload. A 200-character preview cannot give it
        // that number, so small arguments travel in full.
        let args = serde_json::json!({"patch": "*** Begin Patch\n*** Add File: a.txt\n+one\n+two\n*** End Patch"});
        let raw = args.to_string();
        let ev = CoreEvent::ToolCallStarted {
            turn_id: "t1".to_string(),
            seq: 3,
            call: call("c1", "apply_patch", args),
        };
        match map_event(&ev) {
            Some(ServerMessage::ToolCallStarted { args: summary, .. }) => {
                assert_eq!(summary.full.as_deref(), Some(raw.as_str()));
                assert!(!summary.truncated);
            }
            other => panic!("expected tool_call_started, got {other:?}"),
        }
    }

    #[test]
    fn huge_tool_arguments_keep_only_the_preview() {
        // R24: a payload that does not fit the budget is NOT sent whole - and
        // a front end must not count a diff it only saw part of.
        let args = serde_json::json!({"body": "x".repeat(close_app_server::TOOL_ARGS_FULL_CHARS + 10)});
        let ev = CoreEvent::ToolCallStarted {
            turn_id: "t1".to_string(),
            seq: 3,
            call: call("c1", "write_file", args),
        };
        match map_event(&ev) {
            Some(ServerMessage::ToolCallStarted { args: summary, .. }) => {
                assert!(summary.full.is_none());
                assert!(summary.truncated);
            }
            other => panic!("expected tool_call_started, got {other:?}"),
        }
    }

    #[test]
    fn a_failed_tool_finish_carries_its_reason() {
        // R24: the failure reason belongs at the END of the call's own line,
        // so the text has to travel with the outcome.
        let ev = finished(
            result("c1", false, "Error: read_file: path not found: /tmp/x.txt", 12),
            None,
        );
        match map_event(&ev) {
            Some(ServerMessage::ToolCallFinished { result, ok, .. }) => {
                assert!(!ok);
                assert_eq!(
                    result.as_deref(),
                    Some("Error: read_file: path not found: /tmp/x.txt")
                );
            }
            other => panic!("expected tool_call_finished, got {other:?}"),
        }
    }

    #[test]
    fn long_tool_arguments_are_truncated_on_a_character_boundary() {
        let args = serde_json::json!({"body": "\u{4e2d}".repeat(400)});
        let raw = args.to_string();
        let ev = CoreEvent::ToolCallStarted {
            turn_id: "t1".to_string(),
            seq: 3,
            call: call("c1", "write_file", args),
        };
        match map_event(&ev) {
            Some(ServerMessage::ToolCallStarted { args: preview, .. }) => {
                assert!(preview.truncated);
                assert_eq!(
                    preview.preview.chars().count(),
                    close_app_server::TOOL_ARGS_PREVIEW_CHARS
                );
                assert_eq!(preview.bytes, raw.len());
            }
            other => panic!("expected tool_call_started, got {other:?}"),
        }
    }

    #[test]
    fn successful_tool_finish_passes_ok_and_duration_without_exit_code() {
        let ev = finished(result("c1", true, "ok", 42), None);
        match map_event(&ev) {
            Some(ServerMessage::ToolCallFinished {
                call_id,
                ok,
                duration_ms,
                exit_code,
                ..
            }) => {
                assert_eq!(call_id, "c1");
                assert!(ok);
                assert_eq!(duration_ms, 42);
                assert_eq!(exit_code, None);
            }
            other => panic!("expected tool_call_finished, got {other:?}"),
        }
    }

    #[test]
    fn failed_tool_finish_passes_the_child_exit_code() {
        let ev = finished(result("c1", false, "exit_code=2\nstderr:\nboom", 17), None);
        match map_event(&ev) {
            Some(ServerMessage::ToolCallFinished {
                ok,
                exit_code,
                duration_ms,
                ..
            }) => {
                assert!(!ok);
                assert_eq!(exit_code, Some(2));
                assert_eq!(duration_ms, 17);
            }
            other => panic!("expected tool_call_finished, got {other:?}"),
        }
    }

    #[test]
    fn negative_exit_code_is_passed_through_unchanged() {
        // -1 is what the kernel records for "ran, status unknown".
        let ev = finished(result("c1", false, "exit_code=-1\n", 3), None);
        match map_event(&ev) {
            Some(ServerMessage::ToolCallFinished { exit_code, .. }) => {
                assert_eq!(exit_code, Some(-1));
            }
            other => panic!("expected tool_call_finished, got {other:?}"),
        }
    }

    #[test]
    fn loop_measured_elapsed_wins_over_the_registry_duration() {
        // 1.5 s must arrive as 1500 ms: a seconds/micros mix-up here is the
        // classic "0 ms tool" bug, so the unit is pinned.
        let ev = finished(result("c1", true, "ok", 7), Some(Duration::from_millis(1500)));
        match map_event(&ev) {
            Some(ServerMessage::ToolCallFinished { duration_ms, .. }) => {
                assert_eq!(duration_ms, 1500)
            }
            other => panic!("expected tool_call_finished, got {other:?}"),
        }
    }

    #[test]
    fn sub_millisecond_elapsed_truncates_to_zero() {
        let ev = finished(result("c1", true, "ok", 7), Some(Duration::from_micros(400)));
        match map_event(&ev) {
            Some(ServerMessage::ToolCallFinished { duration_ms, .. }) => assert_eq!(duration_ms, 0),
            other => panic!("expected tool_call_finished, got {other:?}"),
        }
    }

    #[test]
    fn duration_conversion_saturates_on_overflow() {
        assert_eq!(duration_to_millis(Duration::MAX), u64::MAX);
        assert_eq!(
            duration_to_millis(Duration::from_millis(u64::MAX)),
            u64::MAX
        );
        assert_eq!(duration_to_millis(Duration::from_secs(1)), 1000);
        assert_eq!(duration_to_millis(Duration::from_micros(999)), 0);
    }

    #[test]
    fn exit_code_helper_reports_none_without_the_marker() {
        assert_eq!(exit_code_of(&result("c1", true, "ok", 1)), None);
        assert_eq!(
            exit_code_of(&result("c1", true, "exit_code=0\n", 1)),
            Some(0)
        );
    }

    #[test]
    fn plan_updated_passes_the_snapshot_through() {
        let items = vec![
            PlanItem {
                id: "1".to_string(),
                title: "Read event definitions".to_string(),
                status: PlanStatus::Completed,
            },
            PlanItem::new("2", "Write bridge"),
        ];
        let ev = CoreEvent::PlanUpdated {
            turn_id: "t1".to_string(),
            seq: 6,
            items: items.clone(),
        };
        match map_event(&ev) {
            Some(ServerMessage::PlanUpdated {
                items: got,
                turn_id,
                seq,
            }) => {
                assert_eq!(got, items);
                assert_eq!(turn_id, "t1");
                assert_eq!(seq, 6);
            }
            other => panic!("expected plan_updated, got {other:?}"),
        }
    }

    #[test]
    fn context_compacted_maps_tokens_and_rung() {
        let ev = CoreEvent::ContextCompacted {
            turn_id: "t1".to_string(),
            seq: 7,
            tokens_before: 9_000,
            tokens_after: 4_000,
            level: Level::MiddleDeletion,
            reason: CompactReason::Auto,
        };
        assert_eq!(
            map_event(&ev),
            Some(ServerMessage::ContextCompacted {
                turn_id: "t1".to_string(),
                seq: 7,
                tokens_before: 9_000,
                tokens_after: 4_000,
                level: CompactLevel::MiddleDeletion,
            })
        );
    }

    #[test]
    fn compaction_reason_is_dropped_but_never_changes_the_message() {
        // The protocol has no field for auto vs manual; both must still map, and
        // map identically, so a manual pass is not silently swallowed.
        let build = |reason| CoreEvent::ContextCompacted {
            turn_id: "t1".to_string(),
            seq: 8,
            tokens_before: 100,
            tokens_after: 50,
            level: Level::ProtectedSkeleton,
            reason,
        };
        let auto = map_event(&build(CompactReason::Auto));
        let manual = map_event(&build(CompactReason::Manual));
        assert!(auto.is_some());
        assert_eq!(auto, manual);
    }

    #[test]
    fn every_reduction_rung_maps_to_its_protocol_twin() {
        for (core, wire) in [
            (Level::ProtectedSkeleton, CompactLevel::ProtectedSkeleton),
            (Level::AttachmentFree, CompactLevel::AttachmentFree),
            (Level::MiddleDeletion, CompactLevel::MiddleDeletion),
            (Level::AllToolResults, CompactLevel::AllToolResults),
            (Level::MinimalGenuine, CompactLevel::MinimalGenuine),
        ] {
            assert_eq!(compact_level(core), wire);
            assert_eq!(compact_level(core).label(), core.label());
        }
    }

    #[test]
    fn error_keeps_retryable_and_turn_scope() {
        let ev = CoreEvent::Error {
            turn_id: Some("t1".to_string()),
            seq: 9,
            code: "provider_timeout".to_string(),
            message: "provider did not respond within 30s".to_string(),
            retryable: true,
        };
        assert_eq!(
            map_event(&ev),
            Some(ServerMessage::Error {
                request_id: None,
                turn_id: Some("t1".to_string()),
                seq: 9,
                code: "provider_timeout".to_string(),
                message: "provider did not respond within 30s".to_string(),
                retryable: true,
                hint: None,
            })
        );

        let hard = CoreEvent::Error {
            turn_id: Some("t1".to_string()),
            seq: 10,
            code: "auth_failed".to_string(),
            message: "bad key".to_string(),
            retryable: false,
        };
        match map_event(&hard) {
            Some(ServerMessage::Error { retryable, .. }) => assert!(!retryable),
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn protocol_level_error_keeps_no_turn_and_seq_zero() {
        let ev = CoreEvent::Error {
            turn_id: None,
            seq: 0,
            code: "incompatible_protocol_version".to_string(),
            message: "client speaks 2.0, server speaks 1.0".to_string(),
            retryable: false,
        };
        match map_event(&ev) {
            Some(ServerMessage::Error { turn_id, seq, .. }) => {
                assert_eq!(turn_id, None);
                assert_eq!(seq, 0);
            }
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn blank_error_code_is_a_failure_not_a_message() {
        let ev = CoreEvent::Error {
            turn_id: None,
            seq: 0,
            code: "  ".to_string(),
            message: "something".to_string(),
            retryable: false,
        };
        assert_eq!(map_event(&ev), None);
        assert!(matches!(
            classify_event(&ev),
            EventMapping::Failed(reason) if reason.contains("code")
        ));
    }

    #[test]
    fn turn_finished_reasons_follow_the_terminal() {
        let build = |terminal| CoreEvent::TurnFinished {
            turn_id: "t1".to_string(),
            seq: 11,
            terminal,
        };
        match map_event(&build(Terminal::Done)) {
            Some(ServerMessage::TurnFinished { reason, .. }) => {
                assert_eq!(reason, TurnEndReason::Completed)
            }
            other => panic!("expected turn_finished, got {other:?}"),
        }
        match map_event(&build(Terminal::Cancelled)) {
            Some(ServerMessage::TurnFinished { reason, .. }) => {
                assert_eq!(reason, TurnEndReason::Cancelled)
            }
            other => panic!("expected turn_finished, got {other:?}"),
        }
        // A failed turn is an ERROR ending, never cancelled: GET /api/state
        // reports "failed" for the same turn, and the two must not disagree.
        match map_event(&build(Terminal::Failed {
            stage: "provider".to_string(),
            cause: "HTTP 401 Unauthorized".to_string(),
        })) {
            Some(ServerMessage::TurnFinished { reason, .. }) => {
                assert_eq!(reason, TurnEndReason::Error)
            }
            other => panic!("expected turn_finished, got {other:?}"),
        }
        // NeedsInput / Blocked ended normally: the wire has no third reason, and an
        // unclosed turn would be worse than a coarse one.
        for terminal in [Terminal::NeedsInput, Terminal::Blocked] {
            match map_event(&build(terminal.clone())) {
                Some(ServerMessage::TurnFinished { reason, .. }) => {
                    assert_eq!(reason, TurnEndReason::Completed)
                }
                other => panic!("expected turn_finished for {terminal:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn ui_only_events_are_skipped_with_a_reason() {
        let skipped = [
            CoreEvent::ContextPressure {
                turn_id: "t1".to_string(),
                seq: 1,
                pressure: Pressure::Warn,
                used: 7_000,
                window: 10_000,
            },
            CoreEvent::AdvisorConsulted {
                turn_id: "t1".to_string(),
                seq: 2,
                model: "advisor".to_string(),
                verdict: "ok".to_string(),
                latency_ms: 120,
            },
            CoreEvent::PhaseChanged {
                turn_id: None,
                phase: AgentPhase::Executing,
            },
            CoreEvent::ToolProgress {
                turn_id: "t1".to_string(),
                call_id: "c1".to_string(),
                line: "compiling".to_string(),
            },
        ];
        for event in skipped {
            assert_eq!(map_event(&event), None);
            match classify_event(&event) {
                EventMapping::Skipped(reason) => assert!(!reason.is_empty()),
                other => panic!("expected a skip for {event:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn stats_count_mapped_skipped_and_total() {
        let mut stats = BridgeStats::new();
        assert_eq!(stats, BridgeStats::default());

        let mapped = CoreEvent::TurnStarted {
            turn_id: "t1".to_string(),
            seq: 1,
            mode: AgentMode::Do,
        };
        assert!(stats.record_event(&mapped).is_some());
        assert_eq!(stats.mapped, 1);

        let skipped = CoreEvent::PhaseChanged {
            turn_id: Some("t1".to_string()),
            phase: AgentPhase::Requesting,
        };
        assert!(stats.record_event(&skipped).is_none());
        assert_eq!(stats.skipped, 1);
        assert!(!stats.is_clean());

        assert_eq!(stats.total(), 2);
        assert_eq!(stats.failed, 0);
    }

    #[test]
    fn blank_turn_id_fails_and_is_counted_as_failed_not_skipped() {
        let ev = CoreEvent::TextDelta {
            turn_id: "   ".to_string(),
            seq: 2,
            text: "x".to_string(),
        };
        assert_eq!(map_event(&ev), None);
        assert!(matches!(
            classify_event(&ev),
            EventMapping::Failed(reason) if reason.contains("turn_id")
        ));
        let mut stats = BridgeStats::new();
        assert!(stats.record_event(&ev).is_none());
        assert_eq!(stats.failed, 1);
        assert_eq!(stats.skipped, 0);
        assert_eq!(stats.mapped, 0);
    }

    #[test]
    fn blank_call_id_fails() {
        let ev = CoreEvent::ToolCallStarted {
            turn_id: "t1".to_string(),
            seq: 3,
            call: call("", "run_shell", serde_json::json!({})),
        };
        assert_eq!(map_event(&ev), None);
        assert!(matches!(
            classify_event(&ev),
            EventMapping::Failed(reason) if reason.contains("call_id")
        ));
    }

    #[test]
    fn command_start_turn_maps() {
        let cmd = ClientMessage::StartTurn {
            id: None,
            turn_id: "t1".to_string(),
            prompt: "Translate events into protocol messages".to_string(),
            mode: AgentMode::Do,
        };
        assert_eq!(
            map_command(&cmd),
            Some(CoreCommand::StartTurn {
                turn_id: "t1".to_string(),
                prompt: "Translate events into protocol messages".to_string(),
                mode: AgentMode::Do,
            })
        );
    }

    #[test]
    fn command_cancel_turn_keeps_the_reason() {
        assert_eq!(
            map_command(&ClientMessage::CancelTurn {
                id: None,
                turn_id: "t1".to_string(),
                reason: Some("user stopped".to_string()),
            }),
            Some(CoreCommand::CancelTurn {
                turn_id: "t1".to_string(),
                reason: Some("user stopped".to_string()),
            })
        );
        assert_eq!(
            map_command(&ClientMessage::CancelTurn {
                id: None,
                turn_id: "t1".to_string(),
                reason: None,
            }),
            Some(CoreCommand::CancelTurn {
                turn_id: "t1".to_string(),
                reason: None,
            })
        );
    }

    #[test]
    fn command_approve_tool_keeps_both_decisions() {
        for decision in [Decision::Approve, Decision::Deny] {
            assert_eq!(
                map_command(&ClientMessage::ApproveTool {
                    id: None,
                    call_id: "c1".to_string(),
                    decision,
                }),
                Some(CoreCommand::ApproveTool {
                    call_id: "c1".to_string(),
                    decision,
                })
            );
        }
    }

    #[test]
    fn command_set_mode_maps() {
        assert_eq!(
            map_command(&ClientMessage::SetMode {
                id: None,
                mode: AgentMode::Plan
            }),
            Some(CoreCommand::SetMode {
                mode: AgentMode::Plan
            })
        );
    }

    #[test]
    fn handshake_and_shutdown_have_no_core_command() {
        assert_eq!(
            map_command(&ClientMessage::Hello {
                id: None,
                protocol_version: close_app_server::PROTOCOL_VERSION,
                client_name: Some("test".to_string()),
            }),
            None
        );
        assert_eq!(
            map_command(&ClientMessage::Shutdown { id: None }),
            None
        );
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-34: exit_code_of scanned ANY tool's text for "exit_code=", so a
    /// read_file of a log or a source line reported a process exit code that
    /// never existed. Only exec tools carry a process exit code.
    #[test]
    fn p2_34_non_exec_tool_output_never_reports_an_exit_code() {
        let read = ToolResult {
            call_id: "c1".to_string(),
            name: "read_file".to_string(),
            success: true,
            output: "exit_code=7\nthis is just a log line".to_string(),
            duration_ms: 1,
        };
        assert_eq!(
            exit_code_of(&read),
            None,
            "a read_file result is not a process exit status"
        );
        let shell = ToolResult {
            name: "run_shell".to_string(),
            ..read
        };
        assert_eq!(exit_code_of(&shell), Some(7), "the exec tool's code is still reported");
    }
}
