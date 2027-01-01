//! v5.3.1 - Cruise Mode: a runtime-level auto-continuation loop.
//!
//! Cruise Mode is not a prompt instruction and not a provider branch. A session
//! carries one boolean (persisted in the session store); while it is on, the
//! front end asks this module at every turn boundary whether the conversation
//! should run another round.
//!
//! # Two layers
//!
//! * The model-stop-aware state machine is `decide_round`. It takes a
//!   `RoundEnding` (what the round actually was) and never continues just
//!   because a checklist still has an open item. When the model finishes its
//!   turn, hands control back to the user, or reports a block, the chain stops
//!   and says so; only a round that ended without a final reply (empty output,
//!   step/output cap, wall-clock round boundary) is relayed into another round.
//! * The legacy `decide` wrapper keeps the older terminal-only behaviour for
//!   callers that only pass `CruiseFacts`. It is retained so existing front
//!   ends keep compiling; new callers use `decide_round`.
//!
//! # Chain state
//!
//! The session's on/off switch is separate from the chain state
//! (`CruiseChainState`): a model stop, a user stop, a failure or a guardrail
//! pauses the chain (the mode stays on and can be resumed with `/cruise
//! resume` or a new user message); only an explicit off switches the mode off.
//!
//! # Guardrails
//!
//! Guardrails defend against a loop and are configurable (`CruiseLimits`): at
//! most `max_rounds` automatic rounds (0 = unlimited, default 200), at most
//! `max_stalls` consecutive relay rounds without observable activity (0 =
//! unlimited, default 3) and a per-chain token budget (0 = unlimited, default
//! 5,000,000). There is no wall-clock cap on the chain and no 24-hour ceiling.
//! The per-turn `max_turn_secs` deadline is a round boundary, not a chain
//! killer: a round that hits it after doing observable work continues in a
//! fresh round; a round that hits it without doing anything pauses the chain.
//!
//! The continuation input is the neutral user message `CRUISE_CONTINUE_PROMPT`;
//! it is written to the transcript as an ordinary user turn, so the model is
//! never taught about Cruise through a system prompt and every provider/model
//! works the same way.

use serde::{Deserialize, Serialize};

use crate::turn_outcome::{Terminal, TRUNCATED_ANSWER_NOTE};

/// The neutral user message that opens every automatic continuation round.
pub const CRUISE_CONTINUE_PROMPT: &str = "Continue";

/// Default maximum number of consecutive automatic continuation rounds in one
/// chain (0 = unlimited). A protection against a runaway loop, not a target.
pub const CRUISE_MAX_CONTINUATIONS: u32 = 200;

/// Default maximum number of consecutive relay rounds that showed no progress.
pub const CRUISE_MAX_STALLS: u32 = 3;

/// Default token budget (prompt + completion) for one Cruise chain.
pub const CRUISE_TOKEN_BUDGET: u64 = 5_000_000;

/// Configurable Cruise guardrails. Zero disables a guardrail (unlimited).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CruiseLimits {
    /// Maximum automatic continuation rounds in one chain (0 = unlimited).
    pub max_rounds: u32,
    /// Maximum consecutive relay rounds without observable activity (0 = unlimited).
    pub max_stalls: u32,
    /// Prompt + completion token budget for one chain (0 = unlimited).
    pub token_budget: u64,
}

impl Default for CruiseLimits {
    fn default() -> Self {
        Self {
            max_rounds: CRUISE_MAX_CONTINUATIONS,
            max_stalls: CRUISE_MAX_STALLS,
            token_budget: CRUISE_TOKEN_BUDGET,
        }
    }
}

impl CruiseLimits {
    pub fn new(max_rounds: u32, max_stalls: u32, token_budget: u64) -> Self {
        Self {
            max_rounds,
            max_stalls,
            token_budget,
        }
    }

    /// Human-readable one-line summary of the guardrails in force.
    pub fn describe(&self) -> String {
        let rounds = if self.max_rounds == 0 {
            "unlimited".to_string()
        } else {
            self.max_rounds.to_string()
        };
        let stalls = if self.max_stalls == 0 {
            "unlimited".to_string()
        } else {
            self.max_stalls.to_string()
        };
        let budget = if self.token_budget == 0 {
            "unlimited".to_string()
        } else {
            self.token_budget.to_string()
        };
        format!("rounds {rounds}, stalls {stalls}, tokens {budget}")
    }
}

/// Per-session Cruise bookkeeping for the current chain.
///
/// Kept by the front end (TUI worker / GUI runtime) and serialized into the
/// persisted chain record so a restart or a reopened conversation restores the
/// counters. The session's on/off flag lives in the session store, not here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CruiseGuard {
    /// Automatic continuation rounds already started in this chain.
    pub continuations: u32,
    /// Consecutive relay rounds that showed no observable progress.
    pub stalls: u32,
    /// Prompt + completion tokens accumulated across this chain.
    pub tokens_used: u64,
    /// Wall-clock time spent inside rounds of this chain.
    pub elapsed_ms: u64,
}

impl CruiseGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a new chain (a real user message or a fresh Cruise switch-on).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The state of the continuation chain, separate from the mode switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CruiseChainState {
    /// No active chain: the mode is off, or the last chain completed.
    Idle,
    /// A chain is active and may start another automatic round.
    Running,
    /// A chain stopped and waits for the user or `/cruise resume`.
    Paused,
}

impl CruiseChainState {
    pub fn as_wire(&self) -> &'static str {
        match self {
            CruiseChainState::Idle => "idle",
            CruiseChainState::Running => "running",
            CruiseChainState::Paused => "paused",
        }
    }
}

/// Persisted chain record for one conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CruiseChainRecord {
    /// Chain state after the last boundary.
    pub state: CruiseChainState,
    /// Why the chain stopped, when it is not running.
    pub stop_reason: Option<CruiseStopReason>,
    /// Counters of the chain.
    pub guard: CruiseGuard,
    /// One English sentence explaining the last transition.
    pub note: String,
}

impl Default for CruiseChainRecord {
    fn default() -> Self {
        Self {
            state: CruiseChainState::Idle,
            stop_reason: None,
            guard: CruiseGuard::default(),
            note: String::new(),
        }
    }
}

/// What the just-finished round can show for itself (legacy facts).
#[derive(Debug, Clone, Default)]
pub struct CruiseFacts {
    /// The turn ended in the cancelled state.
    pub cancelled: bool,
    /// Open checklist item or active Atelier mission work remains for this
    /// session. Filled by the caller from the store before `decide`.
    pub pending_work: bool,
    /// Tool calls issued in the round.
    pub tool_calls: usize,
    /// Files changed in the round (from the turn evidence).
    pub files_changed: usize,
    /// Commands run in the round (from the turn evidence).
    pub commands_run: usize,
    /// Prompt + completion tokens spent in the round.
    pub tokens: u64,
}

/// How a round ended, from the model's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundEnding {
    /// The model finished its turn: explicit completion or backed final answer.
    ModelCompleted,
    /// The model ended its turn with a reply or is waiting for the user.
    AwaitingUser,
    /// The model reported that it is blocked / cannot continue.
    ModelBlocked,
    /// The round ended without a final reply (empty output, guard, step cap).
    Unanswered,
    /// The round hit the per-turn wall clock (`max_turn_secs`).
    TimeLimit,
    /// The round failed (provider, tool, window, write, ...).
    Failed,
    /// The user stopped the round.
    Stopped,
}

/// Facts of one finished round for `decide_round`.
#[derive(Debug, Clone)]
pub struct CruiseRoundFacts {
    /// How the round ended.
    pub ending: RoundEnding,
    /// Open checklist item or active mission work remains for this session.
    /// Informational only: it never forces a continuation on its own.
    pub pending_work: bool,
    /// Tool calls issued in the round.
    pub tool_calls: usize,
    /// Files changed in the round.
    pub files_changed: usize,
    /// Commands run in the round.
    pub commands_run: usize,
    /// Prompt + completion tokens spent in the round.
    pub tokens: u64,
    /// Wall-clock time spent in the round.
    pub duration_ms: u64,
    /// Explicit progress signal for this round, supplied by the caller from
    /// the turn evidence: a file really changed, a command produced output or
    /// a changed exit code, or a tool returned a result not seen earlier in
    /// the round. Repeated identical failures are NOT progress. When a round
    /// was closed by a convergence guard, callers should be conservative and
    /// only count real file changes or non-skipped commands.
    pub progress: bool,
}

impl Default for CruiseRoundFacts {
    fn default() -> Self {
        Self {
            ending: RoundEnding::Unanswered,
            pending_work: false,
            tool_calls: 0,
            files_changed: 0,
            commands_run: 0,
            tokens: 0,
            duration_ms: 0,
            progress: false,
        }
    }
}

impl CruiseRoundFacts {
    /// Whether the round showed observable progress worth resetting the stall
    /// counter. Uses the explicit signal; the tool/file/command counts are
    /// informational only (a tool call that failed identically is not progress).
    pub fn showed_progress(&self) -> bool {
        self.progress
    }
}

/// Why Cruise stopped continuing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CruiseStopReason {
    /// `Done`: the model finished the task. Chain is idle, mode stays on.
    Completed,
    /// The model ended its turn and is waiting for the user.
    AwaitingUser,
    /// The model reported it is blocked.
    Blocked,
    /// The user stopped the round / paused the chain.
    Cancelled,
    /// The turn failed.
    Failed,
    /// The automatic continuation round limit was reached.
    MaxContinuations,
    /// Too many consecutive rounds showed no progress.
    NoProgress,
    /// The per-chain token budget was reached.
    TokenBudget,
    /// A round hit the per-turn wall clock without progress.
    TimeLimit,
    /// The previous process ended before the chain finished (reopen recovery).
    Interrupted,
}

impl CruiseStopReason {
    /// Stable wire spelling (snake_case).
    pub fn as_wire(&self) -> &'static str {
        match self {
            CruiseStopReason::Completed => "completed",
            CruiseStopReason::AwaitingUser => "awaiting_user",
            CruiseStopReason::Blocked => "blocked",
            CruiseStopReason::Cancelled => "cancelled",
            CruiseStopReason::Failed => "failed",
            CruiseStopReason::MaxContinuations => "max_continuations",
            CruiseStopReason::NoProgress => "no_progress",
            CruiseStopReason::TokenBudget => "token_budget",
            CruiseStopReason::TimeLimit => "time_limit",
            CruiseStopReason::Interrupted => "interrupted",
        }
    }

    /// Legacy off/on view used by the terminal-only `decide` wrapper: only a
    /// completed task leaves the mode enabled, the rest switch it off.
    /// `decide_round` reports the chain state instead: a paused chain keeps
    /// the mode on.
    pub fn keeps_enabled(&self) -> bool {
        matches!(self, CruiseStopReason::Completed)
    }

    /// One-line, user-visible (English ASCII) explanation for a stop.
    pub fn note(&self) -> String {
        match self {
            CruiseStopReason::Completed => {
                "Cruise stopped: the model finished its turn.".to_string()
            }
            CruiseStopReason::AwaitingUser => {
                "Cruise paused: the model ended its turn and is waiting for you.".to_string()
            }
            CruiseStopReason::Blocked => {
                "Cruise paused: the model reported it is blocked.".to_string()
            }
            CruiseStopReason::Cancelled => {
                "Cruise paused: you stopped the turn.".to_string()
            }
            CruiseStopReason::Failed => "Cruise paused: the round failed.".to_string(),
            // Legacy notes carry no numbers: the configured values live in
            // the caller's CruiseLimits and decide_round's result.note has the
            // exact figures. Display layers should show result.note.
            CruiseStopReason::MaxContinuations => {
                "Cruise paused: round limit reached.".to_string()
            }
            CruiseStopReason::NoProgress => {
                "Cruise paused: no progress for consecutive rounds.".to_string()
            }
            CruiseStopReason::TokenBudget => {
                "Cruise paused: token budget reached.".to_string()
            }
            CruiseStopReason::TimeLimit => {
                "Cruise paused: the round hit the per-turn time limit without progress.".to_string()
            }
            CruiseStopReason::Interrupted => {
                "Cruise paused: the previous session ended before the chain finished.".to_string()
            }
        }
    }
}

/// What the front end should do after a round settles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CruiseDecision {
    /// Start the next round with `CRUISE_CONTINUE_PROMPT` (or a queued user
    /// message, which the caller prefers). `round` is the 1-based round number
    /// in this chain.
    Continue { round: u32 },
    /// Do not start another round. `reason.keeps_enabled()` tells whether the
    /// session's Cruise flag stays on (`Completed`) or must be switched off.
    Stop { reason: CruiseStopReason },
}

/// Result of `decide_round`: the action, the chain state after it and a
/// clear English sentence explaining why the chain continued or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CruiseRoundResult {
    /// What the caller should do next.
    pub decision: CruiseDecision,
    /// Chain state after this decision.
    pub state: CruiseChainState,
    /// Stop reason when the chain stopped (`None` when it continues).
    pub stop_reason: Option<CruiseStopReason>,
    /// One-line English explanation of this transition (never empty).
    pub note: String,
}

impl CruiseRoundResult {
    /// True when the caller should start another round.
    pub fn continues(&self) -> bool {
        matches!(self.decision, CruiseDecision::Continue { .. })
    }
}

/// Legacy: decide whether Cruise continues after a settled turn using only the
/// terminal state and coarse facts.
///
/// Kept for callers that do not pass a `RoundEnding` yet. New callers use
/// `decide_round`, which respects a model's own stop (final reply, waiting
/// for input, blocked) and never continues because of a leftover todo item.
/// `facts.pending_work` must already include both sources (open checklist
/// items and an active Atelier mission). The guard is updated in place.
///
/// Deprecated: this wrapper carries the old terminal-only rules (open todos
/// relay, NeedsInput always relays, fixed constants). It will be removed once
/// every front end calls `decide_round`; do not build new UI on it.
#[deprecated(
    note = "legacy terminal-only wrapper; use decide_round with RoundEnding and CruiseLimits"
)]
pub fn decide(guard: &mut CruiseGuard, terminal: &Terminal, facts: &CruiseFacts) -> CruiseDecision {
    if facts.cancelled || matches!(terminal, Terminal::Cancelled) {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::Cancelled,
        };
    }
    if matches!(terminal, Terminal::Failed { .. }) {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::Failed,
        };
    }
    if matches!(terminal, Terminal::Blocked) {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::Blocked,
        };
    }
    // "Done" with nothing left to do is a finished task, not a relay state.
    if matches!(terminal, Terminal::Done) && !facts.pending_work {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::Completed,
        };
    }
    // Done with open work, or NeedsInput (a relay state): check guardrails.
    let progress = facts.tool_calls > 0 || facts.files_changed > 0 || facts.commands_run > 0;
    if progress {
        guard.stalls = 0;
    } else {
        guard.stalls = guard.stalls.saturating_add(1);
    }
    guard.tokens_used = guard.tokens_used.saturating_add(facts.tokens);
    if guard.stalls >= CRUISE_MAX_STALLS {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::NoProgress,
        };
    }
    if guard.tokens_used >= CRUISE_TOKEN_BUDGET {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::TokenBudget,
        };
    }
    if guard.continuations >= CRUISE_MAX_CONTINUATIONS {
        return CruiseDecision::Stop {
            reason: CruiseStopReason::MaxContinuations,
        };
    }
    guard.continuations = guard.continuations.saturating_add(1);
    CruiseDecision::Continue {
        round: guard.continuations,
    }
}

/// Decide whether Cruise continues after a settled round.
///
/// The model's own ending is respected: `ModelCompleted`, `AwaitingUser`,
/// `ModelBlocked`, `Stopped` and `Failed` stop the chain (their reasons are
/// reported in the result note); only `Unanswered` and `TimeLimit` rounds are
/// relayed into another round, subject to the guardrails in `limits`.
/// Tokens and elapsed time are accounted for every ending, including stops.
/// The guard is updated in place.
pub fn decide_round(
    guard: &mut CruiseGuard,
    limits: &CruiseLimits,
    facts: &CruiseRoundFacts,
) -> CruiseRoundResult {
    guard.tokens_used = guard.tokens_used.saturating_add(facts.tokens);
    guard.elapsed_ms = guard.elapsed_ms.saturating_add(facts.duration_ms);
    let progress = facts.showed_progress();

    let stop = |reason: CruiseStopReason, state: CruiseChainState, note: String| {
        CruiseRoundResult {
            decision: CruiseDecision::Stop { reason },
            state,
            stop_reason: Some(reason),
            note,
        }
    };

    match facts.ending {
        RoundEnding::Stopped => {
            return stop(
                CruiseStopReason::Cancelled,
                CruiseChainState::Paused,
                "Cruise paused: you stopped the turn. Send a message or /cruise resume to continue."
                    .to_string(),
            );
        }
        RoundEnding::Failed => {
            return stop(
                CruiseStopReason::Failed,
                CruiseChainState::Paused,
                "Cruise paused: the round failed. Send a message or /cruise resume to try again."
                    .to_string(),
            );
        }
        RoundEnding::ModelBlocked => {
            return stop(
                CruiseStopReason::Blocked,
                CruiseChainState::Paused,
                "Cruise paused: the model reported it is blocked. Send a message or /cruise resume to continue."
                    .to_string(),
            );
        }
        RoundEnding::ModelCompleted => {
            let note = if facts.pending_work {
                "Cruise stopped: the model finished its turn; checklist items remain open."
                    .to_string()
            } else {
                "Cruise stopped: the model finished its turn.".to_string()
            };
            return stop(CruiseStopReason::Completed, CruiseChainState::Idle, note);
        }
        RoundEnding::AwaitingUser => {
            return stop(
                CruiseStopReason::AwaitingUser,
                CruiseChainState::Paused,
                "Cruise paused: the model ended its turn and is waiting for you. Reply or /cruise resume to continue."
                    .to_string(),
            );
        }
        RoundEnding::TimeLimit => {
            if !progress {
                guard.stalls = guard.stalls.saturating_add(1);
                return stop(
                    CruiseStopReason::TimeLimit,
                    CruiseChainState::Paused,
                    "Cruise paused: the round hit the per-turn time limit (max_turn_secs) without progress."
                        .to_string(),
                );
            }
            guard.stalls = 0;
        }
        RoundEnding::Unanswered => {
            if progress {
                guard.stalls = 0;
            } else {
                guard.stalls = guard.stalls.saturating_add(1);
            }
        }
    }

    if limits.max_stalls > 0 && guard.stalls >= limits.max_stalls {
        return stop(
            CruiseStopReason::NoProgress,
            CruiseChainState::Paused,
            format!(
                "Cruise paused: no progress for {} consecutive rounds.",
                guard.stalls
            ),
        );
    }
    if limits.token_budget > 0 && guard.tokens_used >= limits.token_budget {
        return stop(
            CruiseStopReason::TokenBudget,
            CruiseChainState::Paused,
            format!(
                "Cruise paused: token budget reached ({} / {} tokens).",
                guard.tokens_used, limits.token_budget
            ),
        );
    }
    if limits.max_rounds > 0 && guard.continuations >= limits.max_rounds {
        return stop(
            CruiseStopReason::MaxContinuations,
            CruiseChainState::Paused,
            format!(
                "Cruise paused: round limit reached ({} automatic rounds). Raise cruise_max_rounds or use /cruise resume for a fresh chain.",
                limits.max_rounds
            ),
        );
    }
    guard.continuations = guard.continuations.saturating_add(1);
    let round = guard.continuations;
    let count = if limits.max_rounds > 0 {
        format!("{round}/{}", limits.max_rounds)
    } else {
        round.to_string()
    };
    let note = match facts.ending {
        RoundEnding::TimeLimit => format!(
            "Cruise round {count}: the round hit the per-turn time limit with progress - continuing in a new round."
        ),
        _ => format!(
            "Cruise round {count}: the last round ended without a final reply - continuing."
        ),
    };
    CruiseRoundResult {
        decision: CruiseDecision::Continue { round },
        state: CruiseChainState::Running,
        stop_reason: None,
        note,
    }
}

/// Classify a finished turn for `decide_round`.
///
/// * a cancelled turn or a `Cancelled` terminal is a user stop;
/// * `Done` is the model finishing its turn;
/// * `Blocked` is the model reporting a block;
/// * `Failed` is a failure, except stage `timeout` which is the per-turn wall
///   clock (a round boundary, not a chain failure);
/// * `NeedsInput` is split by how the loop ended: a capped/truncated round or
///   one with no visible reply is `Unanswered` (relay); a round the model
///   ended with a visible reply is `AwaitingUser` (respect the model's stop).
pub fn classify_ending(
    terminal: &Terminal,
    cancelled: bool,
    answer: &str,
    ended_by: &str,
) -> RoundEnding {
    if cancelled || matches!(terminal, Terminal::Cancelled) {
        return RoundEnding::Stopped;
    }
    match terminal {
        // v5.3.1 (merge of B-05 and Cruise): a short visible reply that the
        // loop settles as the model's answer (ended_by "answered") is not the
        // model declaring the task finished. Cruise treats it like any other
        // visible reply and pauses, waiting for the user.
        Terminal::Done if ended_by == "answered" && !visible_reply(answer).is_empty() => {
            RoundEnding::AwaitingUser
        }
        Terminal::Done => RoundEnding::ModelCompleted,
        Terminal::Blocked => RoundEnding::ModelBlocked,
        Terminal::Failed { stage, .. } if stage == "timeout" => RoundEnding::TimeLimit,
        Terminal::Failed { .. } => RoundEnding::Failed,
        Terminal::Cancelled => RoundEnding::Stopped,
        Terminal::NeedsInput => {
            if ended_by == "blocked" {
                return RoundEnding::ModelBlocked;
            }
            if ended_by == "cap" || answer.contains(TRUNCATED_ANSWER_NOTE) {
                return RoundEnding::Unanswered;
            }
            if visible_reply(answer).is_empty() {
                RoundEnding::Unanswered
            } else {
                RoundEnding::AwaitingUser
            }
        }
    }
}

/// The model's own visible text of a reply, without the harness notes the loop
/// appends after `\n\n[Close]`.
pub fn visible_reply(answer: &str) -> &str {
    let head = answer.split("\n\n[Close]").next().unwrap_or(answer);
    head.trim()
}

/// Read a `todo_write` arguments payload and answer whether it contains open
/// items (`pending` / `in_progress`). Returns `None` when the payload is not a
/// todo list, so a malformed tool row is skipped instead of looking like an
/// empty checklist.
///
/// `args` may be a JSON object, a JSON string containing one (how tool rows
/// persist the arguments), or a missing/null value.
pub fn open_items_in_todo_args(args: &serde_json::Value) -> Option<bool> {
    let parsed;
    let v = match args {
        serde_json::Value::String(s) => {
            parsed = serde_json::from_str::<serde_json::Value>(s).ok()?;
            &parsed
        }
        other => other,
    };
    let items = v.get("items")?.as_array()?;
    Some(items.iter().any(|it| {
        let status = it
            .get("status")
            .and_then(|s| s.as_str())
            .unwrap_or("pending");
        matches!(status.trim(), "" | "pending" | "in_progress")
    }))
}

/// True when an active Atelier mission is linked to `session_id` and still has
/// unresolved root contracts.
pub fn session_mission_open(session_id: &str) -> bool {
    let Some(id) = crate::atelier::mission_for_session(session_id) else {
        return false;
    };
    match crate::atelier::open_mission(&id) {
        Ok((_, _, st)) => st.status == "active" && !st.all_roots_resolved(),
        Err(_) => false,
    }
}

/// Combined pending-work check: an open checklist item from the session store
/// or open Atelier mission work linked to the session.
pub fn has_pending_work(session_id: &str, todo_open: bool) -> bool {
    todo_open || session_mission_open(session_id)
}

#[cfg(test)]
mod tests {
    #![allow(deprecated)]
    use super::*;

    fn facts(tool_calls: usize, files: usize, commands: usize, pending: bool) -> CruiseFacts {
        CruiseFacts {
            cancelled: false,
            pending_work: pending,
            tool_calls,
            files_changed: files,
            commands_run: commands,
            tokens: 100,
        }
    }

    fn round(ending: RoundEnding, tool_calls: usize, tokens: u64) -> CruiseRoundFacts {
        CruiseRoundFacts {
            ending,
            pending_work: false,
            tool_calls,
            files_changed: 0,
            commands_run: 0,
            tokens,
            duration_ms: 250,
            progress: tool_calls > 0,
        }
    }

    fn limits() -> CruiseLimits {
        CruiseLimits::default()
    }

    // ---- legacy decide() keeps its documented terminal-only behaviour ----

    #[test]
    fn legacy_done_without_open_work_completes_and_keeps_cruise_enabled() {
        let mut g = CruiseGuard::new();
        let d = decide(&mut g, &Terminal::Done, &facts(2, 1, 1, false));
        assert_eq!(
            d,
            CruiseDecision::Stop {
                reason: CruiseStopReason::Completed
            }
        );
        assert!(CruiseStopReason::Completed.keeps_enabled());
        assert_eq!(g.continuations, 0);
    }

    #[test]
    fn legacy_done_with_open_todos_continues_until_limit_then_stops() {
        let mut g = CruiseGuard::new();
        for round_no in 1..=CRUISE_MAX_CONTINUATIONS {
            let d = decide(&mut g, &Terminal::Done, &facts(1, 0, 0, true));
            assert_eq!(d, CruiseDecision::Continue { round: round_no }, "round {round_no}");
        }
        let d = decide(&mut g, &Terminal::Done, &facts(1, 0, 0, true));
        assert_eq!(
            d,
            CruiseDecision::Stop {
                reason: CruiseStopReason::MaxContinuations
            }
        );
        assert!(!CruiseStopReason::MaxContinuations.keeps_enabled());
        assert!(!CruiseStopReason::MaxContinuations.note().is_empty());
        assert!(CruiseStopReason::MaxContinuations.note().is_ascii());
    }

    #[test]
    fn legacy_needs_input_is_a_relay_state_and_continues() {
        let mut g = CruiseGuard::new();
        let d = decide(&mut g, &Terminal::NeedsInput, &facts(1, 0, 0, false));
        assert_eq!(d, CruiseDecision::Continue { round: 1 });
        assert!(g.continuations == 1);
    }

    #[test]
    fn legacy_three_consecutive_no_progress_rounds_stop_cruise() {
        let mut g = CruiseGuard::new();
        assert_eq!(
            decide(&mut g, &Terminal::NeedsInput, &facts(0, 0, 0, false)),
            CruiseDecision::Continue { round: 1 }
        );
        assert_eq!(g.stalls, 1);
        assert_eq!(
            decide(&mut g, &Terminal::NeedsInput, &facts(0, 0, 0, false)),
            CruiseDecision::Continue { round: 2 }
        );
        assert_eq!(g.stalls, 2);
        let d = decide(&mut g, &Terminal::NeedsInput, &facts(0, 0, 0, false));
        assert_eq!(
            d,
            CruiseDecision::Stop {
                reason: CruiseStopReason::NoProgress
            }
        );
        assert_eq!(g.stalls, 3);
    }

    #[test]
    fn legacy_progress_resets_the_stall_counter() {
        let mut g = CruiseGuard::new();
        let _ = decide(&mut g, &Terminal::NeedsInput, &facts(0, 0, 0, false));
        let _ = decide(&mut g, &Terminal::NeedsInput, &facts(0, 0, 0, false));
        assert_eq!(g.stalls, 2);
        assert_eq!(
            decide(&mut g, &Terminal::Done, &facts(0, 1, 0, true)),
            CruiseDecision::Continue { round: 3 }
        );
        assert_eq!(g.stalls, 0);
        let _ = decide(&mut g, &Terminal::NeedsInput, &facts(0, 0, 0, false));
        assert_eq!(g.stalls, 1);
    }

    #[test]
    fn legacy_token_budget_stops_the_chain() {
        let mut g = CruiseGuard::new();
        g.tokens_used = CRUISE_TOKEN_BUDGET - 50;
        let mut f = facts(1, 0, 0, true);
        f.tokens = 60;
        let d = decide(&mut g, &Terminal::Done, &f);
        assert_eq!(
            d,
            CruiseDecision::Stop {
                reason: CruiseStopReason::TokenBudget
            }
        );
        assert_eq!(g.tokens_used, CRUISE_TOKEN_BUDGET + 10);
    }

    #[test]
    fn legacy_cancelled_failed_and_blocked_turns_switch_cruise_off() {
        let mut g = CruiseGuard::new();
        let mut f = facts(1, 0, 0, true);
        assert_eq!(
            decide(&mut g, &Terminal::Cancelled, &f),
            CruiseDecision::Stop {
                reason: CruiseStopReason::Cancelled
            }
        );
        f.cancelled = true;
        assert_eq!(
            decide(&mut g, &Terminal::Done, &f),
            CruiseDecision::Stop {
                reason: CruiseStopReason::Cancelled
            }
        );
        f.cancelled = false;
        assert_eq!(
            decide(
                &mut g,
                &Terminal::Failed {
                    stage: "provider".into(),
                    cause: "boom".into()
                },
                &f
            ),
            CruiseDecision::Stop {
                reason: CruiseStopReason::Failed
            }
        );
        assert_eq!(
            decide(&mut g, &Terminal::Blocked, &f),
            CruiseDecision::Stop {
                reason: CruiseStopReason::Blocked
            }
        );
        for r in [
            CruiseStopReason::Cancelled,
            CruiseStopReason::Failed,
            CruiseStopReason::Blocked,
            CruiseStopReason::NoProgress,
            CruiseStopReason::TokenBudget,
            CruiseStopReason::MaxContinuations,
        ] {
            assert!(!r.keeps_enabled(), "{r:?} must switch Cruise off");
        }
        assert!(CruiseStopReason::Failed.note().contains("failed"));
        assert!(CruiseStopReason::Blocked.note().contains("blocked"));
    }

    #[test]
    fn legacy_guard_reset_starts_a_fresh_chain() {
        let mut g = CruiseGuard::new();
        g.continuations = 7;
        g.stalls = 2;
        g.tokens_used = 1234;
        g.elapsed_ms = 99;
        g.reset();
        assert_eq!(g, CruiseGuard::default());
        assert_eq!(
            decide(&mut g, &Terminal::NeedsInput, &facts(1, 0, 0, false)),
            CruiseDecision::Continue { round: 1 }
        );
    }

    // ---- new model-stop-aware state machine ----

    #[test]
    fn a_model_final_answer_stops_the_chain_even_with_open_todos() {
        let mut g = CruiseGuard::new();
        let mut f = round(RoundEnding::ModelCompleted, 2, 500);
        f.pending_work = true;
        let r = decide_round(&mut g, &limits(), &f);
        assert_eq!(
            r.decision,
            CruiseDecision::Stop {
                reason: CruiseStopReason::Completed
            }
        );
        assert_eq!(r.state, CruiseChainState::Idle);
        assert_eq!(r.stop_reason, Some(CruiseStopReason::Completed));
        assert!(r.note.contains("the model finished"));
        assert!(r.note.contains("checklist items remain open"), "note: {}", r.note);
        assert_eq!(g.continuations, 0);
        assert_eq!(g.tokens_used, 500, "tokens are accounted on a stop too");
        assert_eq!(g.elapsed_ms, 250);
    }

    #[test]
    fn a_model_final_answer_without_open_work_has_a_plain_note() {
        let mut g = CruiseGuard::new();
        let r = decide_round(&mut g, &limits(), &round(RoundEnding::ModelCompleted, 1, 10));
        assert!(r.note.contains("the model finished"));
        assert!(!r.note.contains("checklist"));
        assert_eq!(r.state, CruiseChainState::Idle);
    }

    #[test]
    fn model_waiting_for_the_user_pauses_and_keeps_the_mode() {
        let mut g = CruiseGuard::new();
        let r = decide_round(&mut g, &limits(), &round(RoundEnding::AwaitingUser, 1, 10));
        assert_eq!(
            r.decision,
            CruiseDecision::Stop {
                reason: CruiseStopReason::AwaitingUser
            }
        );
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("waiting for you"), "note: {}", r.note);
        assert!(!r.continues());
    }

    #[test]
    fn a_model_blocked_report_pauses_the_chain() {
        let mut g = CruiseGuard::new();
        let r = decide_round(&mut g, &limits(), &round(RoundEnding::ModelBlocked, 0, 0));
        assert_eq!(r.stop_reason, Some(CruiseStopReason::Blocked));
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("blocked"));
        assert_eq!(CruiseStopReason::Blocked.as_wire(), "blocked");
    }

    #[test]
    fn a_user_stop_pauses_the_chain_with_a_clear_reason() {
        let mut g = CruiseGuard::new();
        let r = decide_round(&mut g, &limits(), &round(RoundEnding::Stopped, 3, 70));
        assert_eq!(
            r.decision,
            CruiseDecision::Stop {
                reason: CruiseStopReason::Cancelled
            }
        );
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("you stopped"), "note: {}", r.note);
        assert_eq!(g.tokens_used, 70);
    }

    #[test]
    fn a_failed_round_pauses_the_chain() {
        let mut g = CruiseGuard::new();
        let r = decide_round(&mut g, &limits(), &round(RoundEnding::Failed, 0, 0));
        assert_eq!(r.stop_reason, Some(CruiseStopReason::Failed));
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("failed"), "note: {}", r.note);
    }

    #[test]
    fn an_unanswered_round_is_relayed_until_the_stall_limit_pauses_it() {
        let mut g = CruiseGuard::new();
        let lim = CruiseLimits::new(200, 3, 5_000_000);
        let r1 = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 0, 10));
        assert_eq!(r1.decision, CruiseDecision::Continue { round: 1 });
        assert_eq!(r1.state, CruiseChainState::Running);
        assert!(r1.note.contains("without a final reply"), "note: {}", r1.note);
        assert!(r1.note.contains("1/200"));
        assert_eq!(g.stalls, 1);
        let r2 = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 0, 10));
        assert_eq!(r2.decision, CruiseDecision::Continue { round: 2 });
        assert_eq!(g.stalls, 2);
        let r3 = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 0, 10));
        assert_eq!(r3.decision, CruiseDecision::Stop { reason: CruiseStopReason::NoProgress });
        assert_eq!(r3.state, CruiseChainState::Paused);
        assert!(r3.note.contains("no progress"), "note: {}", r3.note);
        assert!(r3.note.contains('3'), "note names the count: {}", r3.note);
        assert_eq!(g.tokens_used, 30);
        assert_eq!(g.elapsed_ms, 750);
    }

    #[test]
    fn progress_resets_the_stall_counter_in_the_new_machine() {
        let mut g = CruiseGuard::new();
        let lim = CruiseLimits::new(200, 3, 5_000_000);
        let _ = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 0, 10));
        let _ = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 0, 10));
        assert_eq!(g.stalls, 2);
        let r = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 1, 10));
        assert_eq!(r.decision, CruiseDecision::Continue { round: 3 });
        assert_eq!(g.stalls, 0);
        let _ = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 0, 10));
        assert_eq!(g.stalls, 1);
    }

    #[test]
    fn explicit_progress_controls_the_stall_counter_not_tool_call_counts() {
        let lim = CruiseLimits::new(200, 3, 5_000_000);
        // Repeated identical failing tool calls: tool_calls > 0 but the caller
        // reports progress = false. They must not reset the stall counter.
        let mut g = CruiseGuard::new();
        let mut failing = round(RoundEnding::Unanswered, 4, 10);
        failing.progress = false;
        let _ = decide_round(&mut g, &lim, &failing);
        assert_eq!(g.stalls, 1);
        let _ = decide_round(&mut g, &lim, &failing);
        assert_eq!(g.stalls, 2);
        let r = decide_round(&mut g, &lim, &failing);
        assert_eq!(r.stop_reason, Some(CruiseStopReason::NoProgress));
        assert_eq!(g.stalls, 3);

        // Real progress (a changed file / new result) resets the stall count
        // even when no tool-call count is reported.
        let mut g = CruiseGuard::new();
        let mut real = round(RoundEnding::Unanswered, 0, 10);
        real.progress = true;
        let _ = decide_round(&mut g, &lim, &failing);
        assert_eq!(g.stalls, 1);
        let r = decide_round(&mut g, &lim, &real);
        assert_eq!(r.decision, CruiseDecision::Continue { round: 2 });
        assert_eq!(g.stalls, 0);
    }

    #[test]
    fn a_timed_out_round_uses_the_explicit_progress_signal() {
        let lim = limits();
        let mut g = CruiseGuard::new();
        let mut f = round(RoundEnding::TimeLimit, 3, 10);
        f.progress = false;
        let r = decide_round(&mut g, &lim, &f);
        assert_eq!(r.stop_reason, Some(CruiseStopReason::TimeLimit));
        let mut g = CruiseGuard::new();
        let mut f = round(RoundEnding::TimeLimit, 0, 10);
        f.progress = true;
        let r = decide_round(&mut g, &lim, &f);
        assert_eq!(r.decision, CruiseDecision::Continue { round: 1 });
    }

    #[test]
    fn round_limit_is_configurable_and_zero_is_unlimited() {
        let mut g = CruiseGuard::new();
        let lim = CruiseLimits::new(2, 100, 0);
        let _ = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 1, 10));
        let _ = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 1, 10));
        let r = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 1, 10));
        assert_eq!(r.stop_reason, Some(CruiseStopReason::MaxContinuations));
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("2 automatic rounds"), "note: {}", r.note);

        let mut g = CruiseGuard::new();
        let unlimited = CruiseLimits::new(0, 0, 0);
        for round_no in 1..=50u32 {
            let r = decide_round(&mut g, &unlimited, &round(RoundEnding::Unanswered, 1, 10));
            assert_eq!(r.decision, CruiseDecision::Continue { round: round_no });
        }
        assert!(g.tokens_used > 0);
        assert_eq!(unlimited.describe(), "rounds unlimited, stalls unlimited, tokens unlimited");
    }

    #[test]
    fn token_budget_is_configurable_and_stops_with_the_numbers() {
        let mut g = CruiseGuard::new();
        let lim = CruiseLimits::new(100, 100, 1_000);
        let _ = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 1, 600));
        let r = decide_round(&mut g, &lim, &round(RoundEnding::Unanswered, 1, 600));
        assert_eq!(r.stop_reason, Some(CruiseStopReason::TokenBudget));
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("1200 / 1000"), "note: {}", r.note);
        assert_eq!(g.tokens_used, 1_200);
    }

    #[test]
    fn a_timed_out_round_with_progress_continues_in_a_new_round() {
        let mut g = CruiseGuard::new();
        let lim = limits();
        let r = decide_round(&mut g, &lim, &round(RoundEnding::TimeLimit, 2, 10));
        assert_eq!(r.decision, CruiseDecision::Continue { round: 1 });
        assert_eq!(r.state, CruiseChainState::Running);
        assert!(r.note.contains("time limit"), "note: {}", r.note);
        assert!(r.note.contains("with progress"), "note: {}", r.note);
    }

    #[test]
    fn a_timed_out_round_without_progress_pauses_without_retrying() {
        let mut g = CruiseGuard::new();
        let lim = limits();
        let r = decide_round(&mut g, &lim, &round(RoundEnding::TimeLimit, 0, 10));
        assert_eq!(r.stop_reason, Some(CruiseStopReason::TimeLimit));
        assert_eq!(r.state, CruiseChainState::Paused);
        assert!(r.note.contains("max_turn_secs"), "note: {}", r.note);
        assert_eq!(g.continuations, 0, "a hung round does not start another one");
    }

    #[test]
    fn classify_ending_covers_every_terminal() {
        assert_eq!(classify_ending(&Terminal::Done, false, "done", "marker"), RoundEnding::ModelCompleted);
        // v5.3.1 (B-05 x Cruise): a short reply settled as the model's answer
        // ("answered") pauses for the user instead of completing the chain.
        assert_eq!(
            classify_ending(&Terminal::Done, false, "Which file should I edit?", "answered"),
            RoundEnding::AwaitingUser
        );
        assert_eq!(classify_ending(&Terminal::Blocked, false, "blocked", "verdict"), RoundEnding::ModelBlocked);
        assert_eq!(
            classify_ending(
                &Terminal::Failed { stage: "timeout".into(), cause: "clock".into() },
                false,
                "",
                "timeout"
            ),
            RoundEnding::TimeLimit
        );
        assert_eq!(
            classify_ending(
                &Terminal::Failed { stage: "provider".into(), cause: "401".into() },
                false,
                "",
                "error"
            ),
            RoundEnding::Failed
        );
        assert_eq!(classify_ending(&Terminal::Cancelled, false, "", "cancel"), RoundEnding::Stopped);
        assert_eq!(classify_ending(&Terminal::Done, true, "x", "marker"), RoundEnding::Stopped);
        assert_eq!(
            classify_ending(&Terminal::NeedsInput, false, "Which file should I edit?", "guard"),
            RoundEnding::AwaitingUser
        );
        assert_eq!(
            classify_ending(&Terminal::NeedsInput, false, "partial", "cap"),
            RoundEnding::Unanswered
        );
        let truncated = format!("partial reply\n\n[Close] {}", TRUNCATED_ANSWER_NOTE);
        assert_eq!(
            classify_ending(&Terminal::NeedsInput, false, &truncated, "guard"),
            RoundEnding::Unanswered
        );
        let note_only = "\n\n[Close] Several rounds in a row produced neither tool calls nor any visible output, so the run was stopped.";
        assert_eq!(
            classify_ending(&Terminal::NeedsInput, false, note_only, "guard"),
            RoundEnding::Unanswered
        );
        assert_eq!(
            classify_ending(&Terminal::NeedsInput, false, "", "guard"),
            RoundEnding::Unanswered
        );
        assert_eq!(
            classify_ending(&Terminal::NeedsInput, false, "", "blocked"),
            RoundEnding::ModelBlocked
        );
    }

    #[test]
    fn visible_reply_strips_only_the_harness_note() {
        assert_eq!(visible_reply("hello\n\n[Close] note"), "hello");
        assert_eq!(visible_reply("  hello  "), "hello");
        assert_eq!(visible_reply("\n\n[Close] note"), "");
    }

    #[test]
    fn guard_and_record_round_trip_through_json() {
        let mut g = CruiseGuard::new();
        g.continuations = 4;
        g.stalls = 2;
        g.tokens_used = 9_000;
        g.elapsed_ms = 123_456;
        let rec = CruiseChainRecord {
            state: CruiseChainState::Paused,
            stop_reason: Some(CruiseStopReason::AwaitingUser),
            guard: g.clone(),
            note: "Cruise paused: the model ended its turn and is waiting for you.".into(),
        };
        let text = serde_json::to_string(&rec).expect("serialize");
        let back: CruiseChainRecord = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, rec);
        assert_eq!(back.state.as_wire(), "paused");
        assert_eq!(back.stop_reason.unwrap().as_wire(), "awaiting_user");
    }

    #[test]
    fn every_reason_wire_spelling_and_note_is_english_ascii() {
        for r in [
            CruiseStopReason::Completed,
            CruiseStopReason::AwaitingUser,
            CruiseStopReason::Blocked,
            CruiseStopReason::Cancelled,
            CruiseStopReason::Failed,
            CruiseStopReason::MaxContinuations,
            CruiseStopReason::NoProgress,
            CruiseStopReason::TokenBudget,
            CruiseStopReason::TimeLimit,
            CruiseStopReason::Interrupted,
        ] {
            assert!(r.as_wire().is_ascii(), "wire: {}", r.as_wire());
            let note = r.note();
            assert!(!note.is_empty(), "{r:?} needs a note");
            assert!(note.is_ascii(), "note must be ASCII: {note}");
            assert!(note.starts_with("Cruise "), "note: {note}");
        }
    }

    #[test]
    fn tool_config_defaults_and_overrides_feed_cruise_limits() {
        let t = crate::config::ToolConfig::default();
        assert_eq!(t.cruise_limits(), CruiseLimits::default());
        let mut t = t;
        t.cruise_max_rounds = 5;
        t.cruise_max_stalls = 0;
        t.cruise_token_budget = 1_234;
        assert_eq!(t.cruise_limits(), CruiseLimits::new(5, 0, 1_234));
    }

    #[test]
    fn limits_describe_names_unlimited_and_numbers() {
        let d = CruiseLimits::default().describe();
        assert!(d.contains("rounds 200"), "{d}");
        assert!(d.contains("stalls 3"), "{d}");
        assert!(d.contains("tokens 5000000"), "{d}");
    }

    #[test]
    fn constants_are_the_documented_guardrail_values() {
        assert_eq!(CRUISE_CONTINUE_PROMPT, "Continue");
        assert_eq!(CRUISE_MAX_CONTINUATIONS, 200);
        assert_eq!(CRUISE_MAX_STALLS, 3);
        assert_eq!(CRUISE_TOKEN_BUDGET, 5_000_000);
        assert!(CRUISE_CONTINUE_PROMPT.is_ascii());
        assert_eq!(CruiseLimits::default().max_rounds, CRUISE_MAX_CONTINUATIONS);
        assert_eq!(CruiseLimits::default().max_stalls, CRUISE_MAX_STALLS);
        assert_eq!(CruiseLimits::default().token_budget, CRUISE_TOKEN_BUDGET);
    }

    #[test]
    fn todo_args_report_open_items_and_malformed_payloads_are_skipped() {
        let open = serde_json::json!({
            "items": [
                {"content": "a", "status": "completed"},
                {"content": "b", "status": "pending"}
            ]
        });
        assert_eq!(open_items_in_todo_args(&open), Some(true));
        assert_eq!(
            open_items_in_todo_args(&serde_json::Value::String(open.to_string())),
            Some(true)
        );
        let in_progress = serde_json::json!({
            "items": [{"content": "a", "status": "in_progress"}]
        });
        assert_eq!(open_items_in_todo_args(&in_progress), Some(true));
        let closed = serde_json::json!({
            "items": [
                {"content": "a", "status": "completed"},
                {"content": "b", "status": "cancelled"}
            ]
        });
        assert_eq!(open_items_in_todo_args(&closed), Some(false));
        assert_eq!(
            open_items_in_todo_args(&serde_json::json!({"items": []})),
            Some(false)
        );
        assert_eq!(open_items_in_todo_args(&serde_json::json!({"other": 1})), None);
        assert_eq!(open_items_in_todo_args(&serde_json::json!("not json")), None);
        assert_eq!(open_items_in_todo_args(&serde_json::Value::Null), None);
    }
}
