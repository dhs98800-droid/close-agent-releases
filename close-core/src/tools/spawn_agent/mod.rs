//! `spawn_agent` - spawn a sub-agent for a sub-task (depth = 2, concurrency capped).
//!
//! The sub-agent gets an independent context (only the delegated task + a brief
//! excerpt). It may spawn ONE further level of sub-agents (depth 2); a depth-2
//! agent cannot spawn deeper. It runs under a global concurrency semaphore so
//! parallel sub-agents are bounded.
//! Its file changes are journaled under its own task id and merged on return.
//!
//! Parallel isolation (see "Per-child worktrees" below): when ONE call
//! dispatches several sub-tasks from inside a git working tree, every child runs
//! in its own git worktree with its own branch and its own cwd, so two children
//! can no longer overwrite each other's files or fight over `.git/index`.

use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use std::sync::Arc;

use std::collections::HashMap;

use std::time::Instant;

use parking_lot::RwLock;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

use crate::worktree::{self, Worktree, WorktreeSpec};

use crate::subagent_pool::{
    summarize, BatchOutcome, CancelToken, PoolError, SubagentPool, SubagentTask, DEFAULT_MAX_QUEUE,
};

pub struct SpawnAgentTool;

/// Global number of currently-running sub-agents.
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// v1.0.61: recursion depth limit 2. The main agent (depth 0) can spawn
/// sub-agents (depth 1), and those may spawn one more level (depth 2);
/// depth-2 agents cannot spawn further.
const MAX_DEPTH: u32 = 2;

/// Default concurrency cap for cloud models (concurrency, not cumulative).
const CLOUD_CAP: u32 = 100;

/// Concurrency for a POOLED multi-task batch when neither the call nor the
/// config sets one. subagent_pool owns cap + queue + aggregation; 3 is the
/// documented default and keeps a small local model usable.
const DEFAULT_POOL_CONCURRENCY: usize = 3;

/// v1.0.57: default ReAct step budget for a sub-agent when neither the call, the
/// per-task override, nor the `[model].subagent_max_steps` config set one.
/// See `docs/adr/0005-subagent-max-steps.md`.
const DEFAULT_SUBAGENT_MAX_STEPS: usize = 40;

// v1.0.61: there is NO built-in sub-agent time limit. The parent agent's loop
// (steps/cancel) owns the lifetime; callers may optionally pass `timeout_secs`
// per call or per task to bound a specific delegation.

/// P12 task 3: marker prefix on the first line of a sub-agent tool result that
/// carries the report file path. The parent agent strips it to surface the
/// report as an artifact card in the UI.
pub const REPORT_MARKER: &str = "[subagent_report]";

thread_local! {
    static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    // P13 task 4: parent-agent context inherited by sub-agents (autonomy and
    // read-only flag). Captured BEFORE threads are spawned, so a thread-local is
    // fine here.
    static PARENT_CTX: std::cell::RefCell<Option<ParentContext>> = const { std::cell::RefCell::new(None) };
    /// v1.0.62 (CA-007): provider context is per-thread, not a process global.
    /// The spawning thread captures it and passes it EXPLICITLY to each child.
    static PARENT_PROVIDER: std::cell::RefCell<Option<(Arc<crate::provider::ProviderRegistry>, String)>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// Brief of the parent conversation, installed around tool calls that may
    /// fork or delegate so a forked child starts with parent context.
    static PARENT_BRIEF: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Installs a parent conversation brief for the duration of a tool call.
pub struct ParentBriefGuard {
    old: Option<String>,
}

/// P13 task 4: context a sub-agent inherits from its parent (autonomy only;
/// P16 retired the allowlist + confirm router).
#[derive(Clone)]
pub struct ParentContext {
    pub autonomy: crate::config::AutonomyLevel,
    /// Whether the parent is in read-only (Plan) mode. Sub-agents inherit it so
    /// Plan-mode exploration via explore agents stays read-only.
    pub read_only: bool,
    /// v1.0.57: the parent agent's own `max_steps`. A sub-agent whose budget is
    /// "follow parent" (0) inherits this. 0 = unknown → the default is used.
    pub max_steps: usize,
    /// v1.0.125 (review P1-3): the parent's intercept tier. A sub-agent that
    /// silently fell back to `smart` escaped a `block` or `off` policy the user
    /// had chosen — the parent's decision must travel with the spawn.
    pub intercept: crate::intercept::InterceptMode,
    /// v1.0.125: judge enabled, inherited the same way.
    pub judge_enabled: bool,
    /// v1.0.125: true when the parent runs inside a background job, where no user
    /// can be asked. A sub-agent of a bg job must deny, not wait.
    pub bg_scope: bool,
    /// v1.0.126: the conversation the parent belongs to. An approval raised by a
    /// sub-agent must be persisted in — and cancelled with — that conversation.
    pub session_id: String,
    /// v1.0.126: the parent's approval wait ceiling, so a sub-agent does not
    /// silently fall back to the 10-minute default under a shorter policy.
    pub approval_timeout_secs: u32,
    /// v3.0.6: the parent's judge deadline, inherited for the same reason: a
    /// sub-agent must not quietly use a different gate than its parent.
    pub judge_timeout_ms: u64,
    /// v1.0.126: true when this context came from a real Agent tool call.
    ///
    /// A default context (a direct tool invocation, a unit test) must not be
    /// mistaken for "the user explicitly chose smart": the proc runner uses this
    /// bit to decide whether to inherit the parent's tier or read the config.
    pub has_policy: bool,
}

/// v1.0.9: installs the parent agent's provider registry/id for the duration of
/// `run_from`, so sub-agents (on other threads) reuse the parent's model config.
pub struct ProviderInherit {
    old: Option<(Arc<crate::provider::ProviderRegistry>, String)>,
}

// ---------------------------------------------------------------------------
// Live sub-agent status store (v1.0.8)
//
// A sub-agent runs SYNCHRONOUSLY inside the parent's spawn_agent tool call, so
// it cannot stream events through the normal SSE bridge (the parent thread is
// blocked). Instead we publish a lightweight "latest activity" record to this
// global store; the GUI's /api/subagents poll (2s) reads it and renders a live
// viewer. Entries older than LIVE_TTL are pruned so a long session doesn't leak.
// ---------------------------------------------------------------------------

/// Cap on the retained log lines per sub-agent (prevents unbounded growth).
const LIVE_LOG_CAP: usize = 80;

/// How long a finished sub-agent entry stays visible in the live store.
const LIVE_TTL_SECS: u64 = 60 * 15;

#[derive(Clone)]
pub struct SubAgentLive {
    pub task_id: String,
    pub task: String,
    /// running | done | error | cancelled
    pub status: String,
    pub step: u32,
    pub tool_calls: u32,
    /// Last N activity lines (text deltas, tool names, results).
    pub log: Vec<String>,
    pub started: Instant,
    pub updated: Instant,
    /// Full report path once the sub-agent finishes (for "open report").
    pub report_path: String,
    /// R23-A: the conversation that dispatched this sub-agent.
    ///
    /// The store is process-wide because a sub-agent runs on its own thread, so
    /// without this field every conversation saw every other conversation's
    /// sub-agents. Empty means "no conversation" (a CLI run, a direct tool call)
    /// — such an entry belongs to no session and is served to none.
    pub session_id: String,
}

static LIVE: std::sync::OnceLock<RwLock<HashMap<String, SubAgentLive>>> =
    std::sync::OnceLock::new();

/// v1.0.125 (review P1-3): install the executing agent's context for the WHOLE
/// duration of a tool call, not only inside the `spawn_agent` branch.
///
/// Why a guard instead of `with_parent_ctx(closure)`: `run_tool` is a long
/// function with many early returns, and a guard restores the previous value on
/// every exit path including a panic. The practical effect is that any tool —
/// including one that spawns work itself — sees the policy of the agent that is
/// actually running it, which is what makes inheritance testable at all.
pub struct ParentCtxGuard {
    old: Option<ParentContext>,
}

/// What per-child isolation ONE sub-agent got.
struct ChildIsolation {
    /// Some(worktree) when the child got its own checkout.
    worktree: Option<Worktree>,
    /// Result line explaining what happened. None when isolation was never
    /// attempted, so a non-isolated batch keeps its exact pre-worktree output.
    line: Option<String>,
}

// ---------------------------------------------------------------------------
// Pooled batch execution
//
// spawn_agent used to start one thread per task and let every thread fight for
// a process-global slot: the queue was unbounded, a full queue could never be
// reported, and a batch had no aggregated verdict. The POLICY of how a batch
// runs now lives in subagent_pool; this module only describes each child
// (ChildSpec) and how to run one of them (run_child_sync). A single task keeps
// the historical direct path - it cannot queue, so a pool would be overhead.
// ---------------------------------------------------------------------------

/// Everything one child needs, captured on the CALLING thread.
///
/// Pool worker threads share no thread-local state with the parent, so the
/// budget, cancel flag, task id and cwd are all carried here.
///
/// Clone: a pooled batch runs its child from a copy whose timeout_secs is
/// cleared, because in that path the POOL owns the deadline (see
/// run_pooled_batch).
#[derive(Clone)]
struct ChildSpec {
    /// Position in the batch (dense, 0..n). Used as the pool task id.
    pos: usize,
    /// Original index in the caller's tasks array (the "Sub-agent N" label).
    idx: usize,
    task: String,
    custom_prompt: Option<String>,
    model_override: Option<String>,
    read_only_override: Option<bool>,
    max_steps: usize,
    timeout_secs: Option<u64>,
    /// Set on a timeout, or when the whole batch is cancelled.
    cancel: Arc<AtomicBool>,
    child_task_id: String,
    /// The worktree this child must run in, when isolation applied.
    cwd: Option<PathBuf>,
    worktree: Option<Worktree>,
    /// One-line note about where this child ran (its worktree, or the fallback
    /// reason). Rendered under its result header.
    isolation_line: Option<String>,
}

/// A started child: its worker thread, its result channel and the hooks needed
/// to time it out or cancel it.
struct ChildRun {
    handle: std::thread::JoinHandle<()>,
    rx: std::sync::mpsc::Receiver<Result<String, String>>,
    timeout_secs: Option<u64>,
    cancel: Arc<AtomicBool>,
    child_task_id: String,
    worktree: Option<Worktree>,
}

/// Deliver a pool task's cancellation to the child it runs.
///
/// Started with the child and stopped when the child returns. It exists because
/// the abort path must be the SAME one a user Stop takes -- cooperative cancel
/// flag plus this child's registered processes -- or a deadline would stop the
/// bookkeeping while the sub-agent kept its shell running.
struct TokenLink {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Prefix carried by a stopped child's error so the batch renderer can label
/// it CANCELLED instead of ERROR (and never as done).
const CANCELLED_RESULT_PREFIX: &str = "sub-agent cancelled:";

/// What happened to one child, as rendered to the model.
enum ChildEnd {
    Done(String),
    Failed(String),
    Cancelled,
    /// The child started and was stopped by cancellation / a pool deadline.
    Stopped(String),
}

/// One result row, in submission order.
struct ChildEndRow {
    /// Original index in the caller's tasks array.
    idx: usize,
    /// Where the child ran, or why it fell back to the shared cwd.
    isolation: Option<String>,
    ended: ChildEnd,
}

/// v1.0.90: restores the thread-local sub-agent depth on EVERY exit path,
/// panic included. A leaked incremented depth makes the calling agent look
/// like a sub-agent for the rest of the task (deeper spawns get refused and
/// the cancel-isolation rule changes underneath it).
struct DepthGuard(u32);

/// RAII holder for one concurrency slot; releases the slot on drop (including
/// during panic unwinding), so a panicking sub-agent can never leak a slot.
struct SlotGuard;

/// P13 task 4: core sub-agent execution with explicit providers/tools (also
/// used by tests). Inherits the parent's autonomy from the provided context.
#[cfg(test)]
fn run_sub_agent_inner(
    providers: Arc<crate::provider::ProviderRegistry>,
    tools: Arc<RwLock<crate::tool::ToolRegistry>>,
    provider_id: String,
    task: &str,
    parent_ctx: Option<ParentContext>,
    custom_prompt: Option<String>,
    read_only_override: Option<bool>,
    max_steps: usize,
) -> anyhow::Result<ToolOutput> {
    run_sub_agent_inner_scoped(
        providers,
        tools,
        provider_id,
        task,
        parent_ctx,
        custom_prompt,
        read_only_override,
        max_steps,
        None,
        None,
        None,
    )
}

// ---------------------------------------------------------------------------
// v3.0 R8-F3: finished sub-agents outlive the live store.
//
// The live store is process memory and drops a finished entry after 15
// minutes, so Completed emptied itself while the user was still reading it, and a
// restart lost the list entirely. One JSON line per finished sub-agent is the
// smallest thing that makes the list true across both — and it is what the
// 37-row paging case is measured on.
// ---------------------------------------------------------------------------

const HISTORY_FILE: &str = "subagents.jsonl";

/// A bounded log: this is a reading list, not an audit trail.
const HISTORY_CAP: usize = 200;

/// v3.0.3 R27: one writer at a time. Appends and the user's Clear both rewrite
/// this file; without the lock a sub-agent that finished between the read and
/// the atomic rename would lose its record.
static HISTORY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

mod context;
mod isolation;
mod pool;
mod runner;

pub use context::brief_from_messages;
pub use context::capture_parent_context;
pub use context::current_parent_brief;
pub use context::current_subagent_depth;
use context::effective_cap;
pub use context::inherited_provider;
pub use context::live_get;
use context::live_map;
use context::live_push;
pub use context::live_register;
use context::live_set_status;
pub use context::live_snapshot;
pub use context::live_snapshot_for;
use context::local_cap;
use context::resolve_cap;
use context::resolve_subagent_max_steps;
pub(crate) use context::run_fork_child;
pub use context::running_for_session;
pub use context::running_subagents;
pub use context::subagent_cap;
use context::sys_cpu_count;
use context::sys_mem_gb;
pub use context::with_parent_ctx;
use isolation::acquire_slot_blocking;
use isolation::append_line;
use isolation::child_claims_slot;
use isolation::child_end_from_result;
use isolation::cleanup_worktree;
pub use isolation::clear_unknown_session_records;
pub use isolation::finished_history;
pub use isolation::finished_history_for;
use isolation::first_line;
use isolation::history_path;
use isolation::history_tmp_path;
use isolation::isolate_child;
use isolation::isolation_repo;
use isolation::last_line;
use isolation::now_ms;
use isolation::record_finished;
use isolation::record_owner;
use isolation::release_slot;
use isolation::render_sections;
pub use isolation::unknown_session_count;
pub use isolation::unknown_session_records;
use isolation::worktree_root;
use isolation::write_report;
use pool::batch_uses_pool;
use pool::configured_pool_cap;
use pool::pool_concurrency;
use pool::resolve_max_queue;
use pool::run_child_sync;
use pool::run_pooled_batch;
use pool::spawn_batch_cancel_watchdog;
use pool::spawn_child_worker;
use pool::wait_child;
use runner::run_sub_agent_inner_scoped;
use runner::run_sub_agent_with_model;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod v312_p2c_tests;
