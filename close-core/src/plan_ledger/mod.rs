//! v3.0.6 — the PLAN LEDGER: a checklist whose tick marks are earned.
//!
//! The defect this module replaces
//! -------------------------------
//! Before 3.0.6 the todo tool was a dumb store: the model sent a list, the list
//! was written, and the render counted "completed" items — whatever the model
//! *said*. A step could be ticked with nothing behind it, the "progress" was a
//! restatement of the model's own claim, a plan could be rewritten silently
//! between two steps, and none of it outlived a context compaction (the list
//! lived in the transcript, and compaction rewrites the transcript).
//!
//! The rules this module implements, and where each one comes from
//! ---------------------------------------------------------------
//! * A completed step needs evidence from the real turn. A tick must point at an
//!   action that happened after the step started: a file the journal saw change,
//!   a command that exited 0, a read-back of a file this turn wrote. The model's
//!   word is not evidence. Source: Lightman et al., "Let's Verify Step by Step"
//!   (arXiv:2305.20050) §4.1 — process supervision, which scores *each
//!   intermediate step*, consistently beats outcome supervision, which only
//!   scores the final result.
//! * A plan step owns an evidence slot. ReWOO builds plans as consecutive
//!   (Plan, #E) tuples: the step carries a slot that a Worker fills with "real
//!   evidence or observations". This module is that pairing, made checkable.
//!   Source: Xu et al., "ReWOO" (arXiv:2305.18323) §2.1.
//! * Progress is computed, never stated. done / live items, where "done" means
//!   "completed AND evidenced", recomputed on every edit. Source: Ma et al.,
//!   "AgentBoard" (arXiv:2401.13178) §2.2 — a progress rate computed from a
//!   state-to-goal matching score over annotated subgoals, because a success/fail
//!   bit "fails to capture the nuances of partial task completion".
//! * A repaired plan records WHY. A structural edit (add / remove / reorder /
//!   merge) is refused unless the caller states a reason, and the reason is
//!   appended to an append-only change log. Source: Shinn et al., "Reflexion"
//!   (arXiv:2303.11366) §3 "Self-reflection"/"Memory" — verbal self-reflection
//!   ("it should have taken a different action") stored in memory and re-read on
//!   later trials.
//! * The ledger is re-stated on every request, so it survives compaction, which
//!   only rewrites messages. Source: Liu et al., "From Plan to Action"
//!   (arXiv:2604.12147) §5.3.2 / Table 1 "Periodic Plan Reminder" — re-injecting
//!   the plan every five steps "reduce[s] plan violations and improve[s]
//!   performance".
//! * Plan-vs-execution disagreement is written down with a type, so a later
//!   reader can tell a plan fault from an execution fault. Source: Deshpande et
//!   al., "TRAIL" (arXiv:2505.08638) §3.3 "Planning and Coordination Errors" —
//!   Goal Deviation and Task Orchestration Errors are separate categories from
//!   tool/system faults.
//!
//! Why a file and not the transcript: the GUI already persists the panel per
//! session, but a ledger read out of the transcript dies with the transcript.
//! This one lives in plans/ledger/<task>.json and is re-injected into every
//! request, so compaction cannot take it away.

use std::cell::RefCell;

use std::collections::HashMap;

use std::path::PathBuf;

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Bumped when the on-disk shape changes incompatibly.
pub const LEDGER_VERSION: u32 = 1;

/// How many actions one plan remembers (the evidence window).
pub const MAX_ACTIONS: usize = 240;

/// How many change-log entries one plan remembers.
pub const MAX_CHANGES: usize = 120;

/// Hard cap on the block injected into one request, in characters.
pub const PROMPT_BLOCK_MAX_CHARS: usize = 1400;

/// Items rendered in that block (the rest are summarised in one line).
pub const PROMPT_BLOCK_MAX_ITEMS: usize = 12;

/// Todo lifecycle: pending to in_progress to completed (or cancelled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

/// One requested row, as the model sent it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

/// The checklist as the GUI and the older callers see it.
///
/// Kept as a plain view (items plus the summary line) so render and summary stay
/// byte-compatible with 3.0.5 for the timeline and the panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoList {
    pub items: Vec<TodoItem>,
}

/// What kind of real thing happened. Only these count as a step's evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// The journal saw a file appear, change or disappear.
    FileChanged,
    /// A command ran and exited 0.
    CommandOk,
    /// A command ran and did not exit 0.
    CommandFailed,
    /// A file this turn wrote was read back.
    ReadBack,
}

/// One action observed in the turn, exactly as the loop saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    /// Monotonic within a plan. The step's watermark is compared against it.
    pub seq: u64,
    pub tool: String,
    pub kind: ActionKind,
    /// The path the journal changed, or the command line that ran.
    pub target: String,
    pub ok: bool,
    /// "exit_code=0", "created", "modified" — one word for the log.
    pub detail: String,
}

/// The pointer a completed step carries into the action log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub seq: u64,
    pub kind: ActionKind,
    pub tool: String,
    pub target: String,
}

/// One step of the plan, with the evidence it has earned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    /// Stable across revisions (a slug of the content, de-duplicated).
    pub id: String,
    pub content: String,
    pub status: TodoStatus,
    /// Non-empty only for a completion the harness accepted.
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    /// The action sequence number when this step last became in_progress.
    /// A completion may only cite actions with a sequence above it.
    #[serde(default)]
    pub watermark: u64,
    /// Why the last claim was rejected, if it was. Model-visible.
    #[serde(default)]
    pub note: String,
}

/// One append-only record of a plan mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanChange {
    pub revision: u64,
    pub seq: u64,
    /// created | plan_edited | completion_accepted | completion_rejected | regressed
    pub kind: String,
    pub detail: String,
    /// WHY. Empty only for events that are not edits (an accepted tick).
    pub reason: String,
}

/// The plan of one task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub task_id: String,
    #[serde(default)]
    pub revision: u64,
    /// Monotonic action counter (also the clock the watermarks use).
    #[serde(default)]
    pub seq: u64,
    /// Highest action seq the store has already discarded (MAX_ACTIONS).
    ///
    /// v3.0.6 (P1): the action log is a bounded ring. Once it prunes, a step
    /// whose watermark is older than this can never find its evidence again, and
    /// saying "nothing happened" about it is a lie the model then acts on.
    #[serde(default)]
    pub pruned_through: u64,
    #[serde(default)]
    pub items: Vec<PlanItem>,
    #[serde(default)]
    pub changes: Vec<PlanChange>,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub version: u32,
}

/// The computed progress of a plan. Never stored: always derived.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Completed AND evidenced.
    pub done: usize,
    /// Live items (cancelled ones are not part of the plan any more).
    pub total: usize,
    pub cancelled: usize,
    pub in_progress: usize,
    /// done / total, rounded down. 0 when the plan is empty.
    pub percent: u32,
}

/// What the caller asked for.
#[derive(Debug, Clone, Default)]
pub struct PlanRequest {
    pub items: Vec<TodoItem>,
    /// Required for a structural edit; ignored otherwise.
    pub reason: String,
}

/// What happened, in the terms the user reads.
#[derive(Debug, Clone, Default)]
pub struct ApplyReport {
    pub revision: u64,
    pub progress: Progress,
    /// Completion claims the harness refused, one sentence each.
    pub rejected: Vec<String>,
    /// The structural delta, when there was one.
    pub structural: Option<String>,
    pub render: String,
}

/// A structural edit without a reason. The plan is NOT changed.
#[derive(Debug, Clone)]
pub struct Refused {
    pub message: String,
}

/// What a step's wording says it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// run / test / build / verify / compile / lint / check
    Command,
    /// read / inspect / look / search / review
    Read,
    /// write / edit / create / implement / fix / update
    Change,
}

/// The structural difference between the stored plan and the request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Delta {
    added: Vec<String>,
    removed: Vec<String>,
    reordered: bool,
}

// ─────────────────────────── the process-wide store ─────────────────────────

static STORE: Mutex<Option<HashMap<String, Plan>>> = Mutex::new(None);

thread_local! {
    /// The task THIS THREAD is serving. A tool call runs on the thread that
    /// invoked it, and run_tool installs this scope around the call, so a plan
    /// and its evidence can never be keyed to two different ids. Thread-local
    /// (not global) so two conversations in one process cannot cross.
    static CURRENT_TASK: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// A unit test may point persistence at its own temp dir. Nothing else in a
    /// unit-test build writes a ledger: cargo test must never touch the
    /// developer's real ~/.local/share/close/plans.
    static TEST_LEDGER_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Make a task id the one this thread serves, until the guard drops.
pub struct TaskScope {
    previous: Option<String>,
}

mod model;
mod plan;
mod store;

use model::clip;
use model::dedupe;
use model::item_id;
use model::norm;
use model::reason_or;
use model::target_named_in;
use plan::command_of;
use plan::derive_actions;
use plan::exit_code_of;
use plan::is_command_tool;
pub use store::clear_current_task;
pub use store::current_task;
use store::ledger_dir;
use store::ledger_path;
pub use store::list_for;
use store::load_from_disk;
pub use store::observe;
use store::persist_enabled;
pub use store::plan_for;
pub use store::prompt_block_for;
pub use store::reset;
pub use store::reset_all;
pub use store::resolve_task;
use store::save_to_disk;
pub use store::set_current_task;
pub use store::set_for;
use store::store;
pub use store::store_plan;
use store::with_existing_plan_mut;
use store::with_plan_mut;
pub use store::write;

#[cfg(test)]
mod durability_tests;
#[cfg(test)]
mod p1_tests;
#[cfg(test)]
mod p2b_p2_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v312_p2_plan_tests;
