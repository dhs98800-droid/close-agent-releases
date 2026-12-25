//! Agent - ReAct loop combining providers and tools

use std::path::Path;

use std::sync::Arc;

use std::time::Instant;

use parking_lot::RwLock;

use serde_json::Value;

use crate::provider::{ChatMessage, ChatRequest, ModelToolCall, ProviderRegistry, TokenUsage};

use crate::tool::ToolRegistry;

// v1.1 (G): the wiring layer's vocabulary. The decision modules stay pure; the
// loop only feeds them and applies their answers.
use crate::compact_policy::{Msg as PlanMsg, Plan as CompactPlan, Role as PlanRole};

use crate::event::{CompactReason, LoopEvent, PressureWire};

use crate::turn_outcome::{CommandRun, Evidence, Terminal};

/// P26: maximum-steps wrap-up prompt,
/// lives in `prompts.rs`). Injected on the final step so the model writes a
/// text-only wrap-up instead of being cut off mid-task.
pub use crate::prompts::{DONE_CONTRACT, MAX_STEPS_PROMPT};

// ===========================================================================
// v1.1 (P0 wiring, G) — context budget, compaction and turn outcome.
// ===========================================================================
//
// This is the WIRING layer. The three decision modules (context_budget,
// compact_policy, turn_outcome) are pure and stay pure: everything below either
// feeds them real data or applies their answer to the live transcript. Every
// function here is a plain function of its arguments, which is what lets
// tests/v110_loop_wiring.rs pin the loop's behaviour without a network mock.

/// Window assumed when neither the caller nor the model table knows one.
///
/// The same number config::known_context_window documents as its default, and
/// deliberately conservative: over-estimating the window is the failure that
/// 400s a request, while under-estimating it only compacts early.
pub const CONSERVATIVE_CONTEXT_WINDOW: usize = 32_768;

/// v3.0 R11-B1: how many steps must pass between two compaction rounds.
///
/// Compaction is not free (it rewrites the transcript), and a round that ran on
/// every step after the first would spend the turn summarising. One round per
/// 20 steps keeps a 200-step task to a handful of rounds while still reacting
/// long before the window is full.
pub const COMPACTION_COOLDOWN_STEPS: usize = 20;

/// How hard a compaction round pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactLevel {
    /// Pressure::Compact: summarise what does not fit in 85 % of the window.
    Auto,
    /// Pressure::Reset: a FRESH window — target half the window, so the task has
    /// real headroom instead of sitting at the same ceiling again.
    Reset,
}

/// Prefix of every synthetic summary message.
///
/// The UI keys on it (one collapsed "compacted" row) and the next compaction
/// round folds old summaries into the new one instead of accumulating them.
pub const COMPACT_MARKER: &str = "[compacted]";

/// Longest summary text local_summary will produce, in characters.
const SUMMARY_MAX_CHARS: usize = 1_200;

/// What one compaction round did to the transcript.
#[derive(Debug, Clone)]
pub struct Compacted {
    pub messages: Vec<ChatMessage>,
    /// Messages copied through verbatim.
    pub kept: usize,
    /// Messages replaced by the single summary message.
    pub summarized: usize,
    /// Messages discarded.
    pub dropped: usize,
    /// Tool messages shortened to a head+tail window.
    pub truncated: usize,
}

/// What one compaction round did, including the ladder's decision.
///
/// [Compacted] is the transcript-shaped result and its shape is pinned by callers
/// and tests, so the explanation of WHY it looks like that travels beside it
/// instead of inside it. The rung and the folded count are the two facts an
/// operator (and a test) needs: where the ladder stopped, and how many messages
/// the checkpoint stands for.
#[derive(Debug, Clone)]
pub struct CompactionReport {
    /// Ladder rung that decided the round's loss budget; "none" when the
    /// transcript already fit and only the planner's normal fold applied.
    pub ladder_level: &'static str,
    /// Whether the rung's own candidate fit the budget.
    pub ladder_fits: bool,
    /// Characters the rung's candidate still overflowed by.
    pub ladder_overflow_chars: usize,
    /// Pairing defects the ladder repaired before selecting a rung.
    pub ladder_violations: usize,
    /// Cost of the transcript before the round, in estimated tokens.
    pub tokens_before: usize,
    /// Cost of the transcript after the round, in estimated tokens.
    pub tokens_after: usize,
    /// Messages folded into the checkpoint summary.
    pub summarized: usize,
    /// Messages discarded entirely.
    pub dropped: usize,
    /// Messages shortened in place.
    pub truncated: usize,
    /// Messages copied through verbatim.
    pub kept: usize,
}

/// Deterministic local summary of indices — NO model call.
///
/// This is the fallback checkpoint used by the pure compaction ladder when no
/// model-written summary is available. Model-written summaries live on the
/// paths that own a provider call: `Agent::summarize` (chained compaction in
/// the GUI runtime), `compaction_engine::ProviderSummarizer` / `ResilientSummarizer`
/// (explicit `/compact` in the GUI and TUI), and the model-requested fold via
/// `context_checkpoint` / `model_checkpoint_text`. The contract around this
/// fallback (one message, role=system, [compacted] prefix, at the position of
/// the first summarised message) is identical on every path.
/// v2.0 — the section protocol of the compaction checkpoint.
///
/// Compaction used to fold the oldest messages into a flat "summarised locally"
/// list. That loses exactly what a resumed conversation needs: the goal, the
/// decisions, what is still pending. The checkpoint is a MACHINE READABLE
/// protocol instead — fixed labels, fixed order, never translated — so
/// checkpoint_sections() can prove a checkpoint is complete.
pub const CHECKPOINT_SECTIONS: [&str; 8] = [
    "Goal",
    "Constraints & Preferences",
    "Completed Work",
    "Current State",
    "Blockers",
    "Key Decisions",
    "Pending User Asks",
    "Critical Context & Relevant Files",
];

/// The checkpoint replaces the folded history, so it must fit in its place.
const CHECKPOINT_MAX_CHARS: usize = 2_600;

// ---------------------------------------------------------------------------
// v3.0.6 — the verbatim decision ledger
// ---------------------------------------------------------------------------
//
// The checkpoint had the right SHAPE and the wrong CONTENT. `Key Decisions` was
// filled only when a line happened to contain 决定/decided, kept at most six
// first-lines of 160 characters, and — the real bug — a previous checkpoint was
// a `Role::System` message that the collector skipped outright, so round two of
// a long task folded round one's checkpoint away. A decision made forty steps
// ago was simply gone, and the model answered the next question without it.
//
// The ledger fixes all three: entries are captured VERBATIM (a whole line, not
// a summary), a previous checkpoint is PARSED BACK and merged, and the three
// ledger sections (decisions / open questions / files) are exempt from the
// length clip that trims the narrative sections.

/// The three lists that must survive every compaction, in the model's words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecisionLedger {
    /// Decisions already made ("we use SQLite, not JSON").
    pub decisions: Vec<String>,
    /// Questions the user asked that nobody has answered yet.
    pub open_questions: Vec<String>,
    /// Files this task has edited or inspected.
    pub files: Vec<String>,
}

/// Marker of a ledger line inside a checkpoint. `D1:` / `Q1:` / `F1:`.
const LEDGER_DECISION_PREFIX: &str = "D";

const LEDGER_QUESTION_PREFIX: &str = "Q";

const LEDGER_FILE_PREFIX: &str = "F";

/// How many entries each list keeps, and how long one may be. Bounded, because
/// the ledger replaces the history it stands for (see `CHECKPOINT_MAX_CHARS`).
const LEDGER_MAX_DECISIONS: usize = 12;

const LEDGER_MAX_QUESTIONS: usize = 6;

const LEDGER_MAX_FILES: usize = 16;

const LEDGER_ENTRY_CHARS: usize = 220;

/// What this turn can show for itself, collected as the loop runs.
#[derive(Debug, Default, Clone)]
pub struct TurnEvidence {
    evidence: Evidence,
}

/// Outcome of an agent run
#[derive(Debug, Clone)]
pub struct AgentOutcome {
    pub answer: String,
    pub steps: usize,
    pub duration_ms: u64,
    pub tool_calls: usize,
    /// true if the run was cancelled by the user mid-flight
    pub cancelled: bool,
    /// P25 task 1: how the turn loop converged.
    pub outcome: TurnOutcome,
    /// P26: provider-reported usage from the LAST model request of the turn
    /// (the ground truth for the context size at that moment).
    pub usage: Option<TokenUsage>,
    /// v1.0.75: output tokens the model produced across EVERY request of the
    /// turn, summed. `usage` answers "how big is the context" and therefore
    /// tracks the last request only; this answers "how much did the model
    /// emit", which is the numerator of a tokens/second figure. Reasoning
    /// tokens and tool-call arguments are part of `completion_tokens` on every
    /// provider that reports usage, so thinking and tool calls are included.
    pub total_completion_tokens: u64,
    /// v1.0.113: input/prompt tokens summed across EVERY request of the turn.
    /// `usage.prompt_tokens` is the last request's context (the right number
    /// for calibration), while the usage ledger needs what was actually
    /// billed across all tool-loop iterations.
    pub total_prompt_tokens: u64,
    /// v1.1.22: time from the first request of the turn to its first streamed
    /// token. 0 when nothing was streamed (non-streaming provider). This is the
    /// TTFT the composer footer reports; it is NOT generation time.
    pub ttft_ms: u64,
    /// v1.1.22: input tokens served from the provider's prompt cache, summed
    /// over the turn. Paired with `total_prompt_tokens` this is the hit rate.
    pub total_cache_read_tokens: u64,
    /// v1.1.22: input tokens WRITTEN into the prompt cache this turn.
    pub total_cache_creation_tokens: u64,
    /// v1.0.75: wall-clock time spent INSIDE model requests, summed over the
    /// turn. `duration_ms` is the whole turn including tool execution, which
    /// is why a tokens/second figure built on it collapsed to well under
    /// 1 tok/s on any tool-heavy turn: the numerator stood still for minutes
    /// while the denominator kept growing.
    pub generation_ms: u64,
    /// v1.0.75: how many model requests the turn made (0 for a turn that never
    /// reached the provider).
    pub model_calls: usize,
    /// v1.0.104 (audit **P1-1 / ARCHITECTURE-IMPROVEMENTS §1**): the phase the
    /// loop ended in. The GUI renders it and `/api/state` exposes it, so
    /// "the agent is still working" and "the agent gave up" are distinguishable.
    pub phase: AgentPhase,
    /// v1.0.104 (audit **P1-12**): a machine-readable reason for how the turn
    /// ended — `verdict` | `marker` | `guard` | `cap` | `cancel` | `error` |
    /// `provider_retry`. This is the single field that answers "why did the
    /// model stop?".
    pub ended_by: String,
    /// v1.0.104 (audit **C-03 / P1-12**): how many times the model called a
    /// tool whose schema was not on the wire. Zero in a healthy run; a rising
    /// number is the direct measurement of "the model cannot call tools".
    pub schema_misses: usize,
    /// v1.0.104 (audit **P1-12**): how many tool schemas were on the wire in
    /// the last request.
    pub wire_tools: usize,
    /// v1.1 (P0-4): how the turn ended, as decided by `turn_outcome::classify`
    /// from the claim and the evidence — NOT by whichever leg broke the loop.
    pub terminal: Terminal,
    /// Why a `Done` (or `Blocked`) claim was not accepted, when it was not.
    pub downgrade_reason: Option<String>,
    /// The evidence the terminal was decided on (never cleared by a downgrade).
    pub evidence: Evidence,
}

/// How many pictures one request may carry.
///
/// Each picture is base64 in the request body, so an unbounded turn is a
/// multi-megabyte POST; eight is enough for a comparison and keeps the payload
/// inside every provider's limit. Hitting the cap is reported to the model,
/// never silently dropped.
/// How many images one turn may attach.
///
/// v1.0.97: raised from 8. A multi-screenshot review ("here are five pages")
/// used to silently drop everything past the eighth.
const VISION_MAX_PER_TURN: usize = 16;

/// P25 task 1: per-turn convergence outcome. The step loop's continuation is
/// decided exclusively by this value — there is no hidden termination branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// A tool was called this turn — continue to the next step.
    Continue { step: usize },
    /// The model emitted the explicit `[DONE]` marker — the ONLY model-driven
    /// termination signal. The turn settled and the loop stops.
    Settled,
    /// No `[DONE]` this turn — a continue reminder was injected and the loop
    /// must continue. A nudge can never end the turn.
    Nudged,
    /// A queued steer input was promoted into the conversation — continue with
    /// the steer injected as the user turn.
    Steered,
    /// The maximum step was reached and the graceful wrap-up turn has run.
    MaxSteps,
    /// The model's output was truncated by the token limit repeatedly; the
    /// continuation cap was reached and the run stopped with a VISIBLE note.
    Truncated,
    /// v1.0.72 (audit P0-1): the model spent several consecutive rounds without
    /// changing the workspace and without producing visible text. The loop
    /// stopped with a VISIBLE note. **This is not a step cap** — `max_steps`
    /// stays unlimited by design; this only ends a provably unproductive run.
    NoProgress,
}

/// v1.0.104 (audit **ARCHITECTURE-IMPROVEMENTS §1 / P1-1**): an explicit
/// phase machine for the agent loop.
///
/// The 1.0.104 loop encoded "task complete", "tool call finished", "single
/// model turn ended" and "abnormal termination" as ad-hoc `break` statements
/// inside one ~2,400-line function. Every reported symptom (premature
/// termination, the tool trace vanishing, an unbounded run) was a direct
/// consequence of there being no single place that answers "is this task
/// done?".
///
/// The phase is now a value: it is set at every transition, it is exposed on
/// [`AgentOutcome`], and the GUI can render it. The loop still uses `break`,
/// but each `break` now names the phase it exits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentPhase {
    /// Nothing has happened yet.
    Idle,
    /// Waiting for the model.
    Requesting,
    /// The model asked for tools; they are about to run.
    Dispatching,
    /// At least one tool is running.
    Executing,
    /// Tool results are being folded back into the conversation.
    Collecting,
    /// The model is being asked for a final verdict.
    Verdict,
    /// The task completed and the model said so.
    Settled,
    /// The task could not be completed.
    Failed,
    /// The user stopped the run.
    Cancelled,
    /// A budget/cap was reached (steps, idle rounds, truncation).
    Exhausted,
}

/// v1.0.104 (audit **C-01 / ARCHITECTURE-IMPROVEMENTS §2**): the buffer for
/// ONE model turn.
///
/// A model turn used to mutate three pieces of shared state (`answer`,
/// `tool_calls`, `turn_reasoning`) *while it was still in flight*. When the
/// provider's SSE stream broke mid-turn, the retry re-issued the same request
/// and **appended** to the partial turn instead of replacing it:
///
/// * the same tool executed twice (side effects twice),
/// * the assistant message declared the same `tool_call_id` twice, and
/// * strict OpenAI-compatible providers rejected the follow-up request with
///   HTTP 400 ("An assistant message with 'tool_calls' must be followed by
///   tool messages responding to each 'tool_call_id'").
///
/// The turn is now a **transaction**: the provider callback writes into this
/// buffer, and the buffer is committed only when the stream completed cleanly.
/// A retry discards it entirely. `StreamChunk::reset()` — the provider's
/// "I am about to re-emit this turn" signal — also discards it.
#[derive(Debug, Default, Clone)]
pub(crate) struct TurnBuffer {
    /// Visible text of this turn.
    pub text: String,
    /// Tool calls requested this turn.
    pub tool_calls: Vec<ModelToolCall>,
    /// Chain-of-thought of this turn (echoed back on the next request for the
    /// vendors that require it).
    pub reasoning: String,
    /// v1.0.117: Anthropic's SIGNED thinking blocks produced this turn, in
    /// order. They travel with the assistant message so the next request of a
    /// tool loop can echo them verbatim instead of 400-ing.
    pub thinking_blocks: Vec<crate::provider::ThinkingBlock>,
    /// The provider's stop reason for this turn.
    pub finish_reason: Option<String>,
}

/// What the no-progress guard wants the loop to do after one round.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RoundAction {
    Continue,
    /// Keep going, but tell the model it is spinning (a `role=user` hint).
    Hint(&'static str),
    /// End the turn with a visible note.
    Settle,
}

/// How many consecutive unproductive rounds before the turn is closed.
pub(crate) const NO_PROGRESS_ROUNDS: usize = 3;

/// A round that emitted at least this many visible characters counts as
/// productive, even with no file change (the model is writing an answer).
pub(crate) const NO_PROGRESS_MIN_TEXT: usize = 80;

/// v1.0.72 (audit P0-1): detect a turn that is burning tokens without making
/// progress.
///
/// `max_steps` is deliberately `usize::MAX` — long tasks must be able to run
/// indefinitely — so the missing piece is not a cap but a *convergence* signal.
/// The pre-existing doom-loop breaker only covers repeated **writes**; repeated
/// reads, tiny parameter tweaks and text-free rounds could spin forever.
///
/// A round is unproductive when BOTH hold:
///   * nothing on disk changed (`mutated == false`), and
///   * the model emitted almost no text (`chars < NO_PROGRESS_MIN_TEXT`),
///     and additionally the round either called nothing at all, or called **only**
///     tools it had already called with byte-identical arguments this turn.
///
/// That last condition is what keeps legitimate exploration safe: reading three
/// *different* files is progress even though nothing was written.
#[derive(Debug, Default)]
pub(crate) struct NoProgressGuard {
    stalled: usize,
    hinted: bool,
}

/// A single step's trace (for UI/audit)
#[derive(Debug, Clone)]
pub struct StepTrace {
    pub step: usize,
    pub content: String,
    pub tool_calls: usize,
    pub tool_results: Vec<String>,
}

/// Agent loop configuration
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// v1.0.104 (audit **C-09**): the HARD cap on model turns.
    ///
    /// 1.0.104 shipped `usize::MAX`, which made two things true: the
    /// `MAX_STEPS_PROMPT` wrap-up was unreachable dead code, and a model that
    /// answered in prose instead of calling a tool could loop until the
    /// provider 400ed on context overflow. The cap is now a real number, and
    /// the wrap-up turn runs on the last step (tools are removed from the
    /// wire, so the model can only write the closing summary).
    pub max_steps: usize,
    /// v1.0.104 (audit **C-09**): how many consecutive rounds may produce no
    /// tool call at all before the agent demands a verdict.
    ///
    /// This is the *convergence* signal the old `max_steps == usize::MAX`
    /// design was missing: a model that keeps chatting without acting is
    /// burning tokens, and the run must end visibly rather than grow forever.
    pub max_idle_rounds: usize,
    pub provider_id: String,
    /// v1.1.0 (P0-1): the native wire of the model this run talks to
    /// (`openai` / `anthropic` / `local`). `Agent::new` picks the system prompt
    /// from `prompt_pack` by this value. Empty means "auto" — the documented
    /// fallback then selects the `local` contract, the narrowest one.
    pub wire_api: String,
    /// v1.1 (P0-3a): the context window this run budgets against, in tokens.
    /// `0` means "not configured": the loop then derives the window from the
    /// provider's model name (`resolve_context_window`), and finally falls back
    /// to the conservative 32k default.
    pub context_window: usize,
    pub system_prompt: String,
    /// Plan mode: agent may only inspect (read/search) — no side-effecting
    /// tools (python_exec, self_evolve, spawn_agent's writable actions).
    pub read_only: bool,
    /// v1.0.117 (M6): sampling temperature for every request of this run.
    /// `None` keeps each provider's default; the eval runner sets `Some(0.0)`
    /// so two runs of the same task can only differ by real behaviour.
    pub temperature: Option<f64>,
    /// v4.1.0: automatic skill routing settings from `[skills]` (see
    /// skill_route.rs). Default: enabled, mode "hint", threshold 1.5.
    pub skill_route: crate::skill_route::SkillRouteConfig,
    /// v4.0.4: the per-request output-token cap from `[model].max_tokens`.
    ///
    /// `None` keeps the provider's own default; `Some(n)` sends `max_tokens`
    /// (or `max_completion_tokens` on OpenAI reasoning models) on every model
    /// request of this run. Before this field existed the request builder
    /// always sent `None`, so `[model].max_tokens` never reached any provider
    /// and endpoints such as GLM/Qwen fell back to their 4096-token default.
    pub max_tokens: Option<u32>,
    /// Deep-thinking (reasoning) toggle
    pub reasoning: bool,
    /// Reasoning depth gradient (P28, None = provider default high).
    pub reasoning_effort: Option<crate::config::ReasoningEffort>,
    /// Vision mode: when true, screenshot results are attached to the model
    /// request as an image (multimodal). When false, screenshot results are
    /// replaced with a text note ("saved but cannot view").
    pub vision_enabled: bool,
    /// v4.0.2: model declares local video input support (enables read_media
    /// video handling and injects read_media on the wire).
    pub video_enabled: bool,
    /// v4.0.2: model declares local audio input support.
    pub audio_enabled: bool,
    /// Autonomy level for confirmation policy.
    pub autonomy_level: crate::config::AutonomyLevel,
    /// Current working directory (for classify's workspace checks).
    pub cwd: String,
    /// Task id used for journal/undo bookkeeping.
    pub task_id: String,
    /// v1.0.126: the conversation this run belongs to. An approval request is
    /// resolved by task id AND by session id (CancelSession must not leave a
    /// card of another conversation waiting), and the tool row is persisted
    /// under this session.
    pub session_id: String,
    /// v3.0.6: where the loop ledger lives (one JSONL per session). `None`
    /// means `<app data>/loop_state/`; tests and portable installs override it
    /// so a run never writes into a real user profile.
    pub loop_state_dir: Option<String>,
    /// If true, journal/undo tracking is enabled for this run.
    pub journal_enabled: bool,
    /// Developer/trust mode (legacy, kept for API compatibility).
    pub trust_mode: bool,
    /// W6 (opt-in): drop arbitrary-execution tools (`run_shell`, `python_exec`)
    /// and require the model to `ask_user` before high-risk operations. Default
    /// false ⇒ identical to prior behaviour.
    pub paranoid_mode: bool,
    /// P29: build/product task — write→verify→polish loop is MANDATORY. A
    /// one-shot write + syntax check must not settle; the product must be read
    /// back and actually run before [DONE].
    pub build_task: bool,
    /// P30: how many runtime verifications this build task needs (1 simple, 2
    /// complex). Default 0 (no gate) for non-build tasks.
    pub build_verify_threshold: usize,
    /// P13 task 2: legacy confirmation timeout (kept for API compatibility;
    /// the in-place approval uses `approval_timeout_secs`).
    pub confirm_timeout_secs: u32,
    /// v1.0.126 `[tools] approval_timeout_secs`: the ceiling on an in-place
    /// approval wait. 0 = the documented default (600 s). A wait with no ceiling
    /// is the "frozen card" bug this release exists to remove.
    pub approval_timeout_secs: u32,
    /// v3.0.6 `[tools] judge_timeout_ms`: the deadline on the JUDGE call.
    /// 0 = the documented default (2000 ms). A missed deadline falls back to the
    /// deterministic table instead of becoming HIGH (see `crate::fallback`).
    pub judge_timeout_ms: u64,
    /// v3.0.6: the context-pressure ladder this run uses (percent of the window).
    ///
    /// `Default` is the shipped 70/85/95. A caller that read `[tools]
    /// context_warn_pct` / `context_compact_pct` / `context_reset_pct` passes the
    /// resolved set here; an invalid set resolves to the default inside
    /// `pressure_with`, so this field can never mean "never compact".
    pub context_thresholds: crate::context_budget::Thresholds,
    /// v3.0.6: the set of tool names whose schemas are already on the wire.
    ///
    /// `None` (the default) means "this Agent owns a fresh, empty set" — the
    /// pre-3.0.6 behaviour. A caller that builds one Agent PER TURN (the GUI)
    /// passes the same `Arc` each turn, which is what makes a discovered schema
    /// survive the turn boundary as the manual promises.
    pub loaded_tools: Option<Arc<RwLock<std::collections::HashSet<String>>>>,
    /// v1.0.125 (P0-3): what to do with a high-risk call.
    ///
    /// `Block` refuses it (deterministic table only), `Smart` parks the call in
    /// place and shows an approval card, `Off` runs it. Orthogonal to `sandbox`:
    /// the sandbox decides "can this process", this decides "should we ask".
    pub intercept: crate::intercept::InterceptMode,
    /// v1.0.125 (P1-1): may `Smart` consult the judge model? When false, an
    /// undecidable call is treated as high-risk (fail-safe), never as low.
    pub judge_enabled: bool,
    /// v1.0.125 (§1.7): true inside a background job. A background job has no
    /// user to ask, so every confirmation path must produce an immediate
    /// `denied` instead of waiting forever.
    pub bg_scope: bool,
    /// v1.0.126: this Agent is a SUB-AGENT. A sub-agent is work delegated by the
    /// main agent; its high-risk calls are always approved in `smart` (no card,
    /// no wait). `block`, `bg_scope`, the sandbox and Close's data guard remain
    /// absolute — `decide` checks them before this flag.
    pub auto_approve_subagent: bool,
    /// v3.0 R9-H3-3: the WALL-CLOCK ceiling on one turn, in seconds.
    ///
    /// `max_steps` bounds how many rounds a turn may take; it says nothing about
    /// how long one round may last. A tool that never returns (a shell waiting on
    /// stdin, a page fetch against a black-holed address) therefore ran until the
    /// user noticed. `0` disables the ceiling; the default is 30 minutes, which
    /// no legitimate turn reaches.
    ///
    /// The ceiling is enforced at the loop's checkpoints: before a new step
    /// starts. A tool already running is not killed — the turn ends as
    /// `Failed{stage:"timeout"}` the moment control comes back.
    pub max_turn_secs: u64,
    /// v3.0.3 F5.2: how often `turn_heartbeat` is published while the turn runs.
    ///
    /// 10 minutes in the app. It is a config field only so a test can watch a
    /// beat without waiting for one; nothing in the UI sets it.
    pub turn_heartbeat_secs: u64,
    /// v3.0 R9-H3-4: the gate this run's tools pass through. `None` uses the
    /// process-wide gate (configured from `[tools] tool_concurrency`).
    pub tool_gate: Option<Arc<crate::tool_gate::ToolGate>>,
    /// v3.0 R11-B1: how many compaction rounds ONE turn may spend.
    ///
    /// The old rule was `compactions >= 1` then stop, which is why a long task
    /// could compact once and afterwards had to ram the window. The PACE is
    /// fixed (`COMPACTION_COOLDOWN_STEPS`); this is the total, and it exists
    /// because a turn that keeps re-filling has a task problem, not a window
    /// problem.
    pub max_compactions_per_turn: usize,
    /// v3.0 R9-H3-4: true for a SUB-AGENT. A sub-agent's tools run inside a
    /// parent tool call that already holds a permit, so charging the gate again
    /// would let one `spawn_agent` deadlock the ceiling it is standing in.
    pub tool_gate_nested: bool,
    /// v3.2 (agent loop parity): rolling parallel tool pool cap. The default
    /// matches reference: 10; `1` selects fully serial execution. Calls form
    /// model-order exclusive barriers around the pool and results stay in
    /// model order regardless of completion order.
    pub max_parallel_tool_calls: usize,
    /// v3.2: provider-routed retry policy used on the loop's request-error
    /// waterfall (reference `llm-retry`). Defaults to normal mode with five retries.
    pub retry_policy: crate::llm_retry::RetryPolicy,
    /// v3.2: durable loop log sink. `None` means a per-session JSONL file
    /// under `<data>/loop_log/` when `session_id` is set, otherwise a no-op.
    pub loop_log_sink: Option<crate::loop_log::SharedLoopLog>,
    /// v3.2: checkpoint store. `None` means a per-session JSON file under
    /// `<data>/loop_checkpoints/` when `session_id` is set.
    pub loop_checkpoint_store: Option<crate::loop_log::SharedCheckpointStore>,
    /// v3.2: shared followup/steer/inject inbox. `None` means a fresh inbox
    /// owned by this agent (exposed through [Agent::inbox]).
    pub inbox: Option<crate::loop_log::SharedInbox>,
}

/// v3.0 R9-H3-1: the hard cap on what ONE tool result may put into the model
/// context, in characters.
///
/// The registry already truncates each result to its own policy (see
/// `output_truncate`), so this is the second, model-facing line of defence: a
/// plugin or a self-evolved tool that returns 200 MB cannot reach the request
/// body even if its own policy is missing. It used to be a `const` inside the
/// loop, which made it impossible to assert on; the behaviour is unchanged.
pub const MAX_MODEL_TOOL_RESULT_CHARS: usize = 200_000;

/// The identity fallback and the "caller did not customise" sentinel.
///
/// v1.1.0 (P0-1): the assembled system prompt no longer starts with this text —
/// it starts with the contract for the run's wire (`prompt_pack`). This constant
/// is still what `AgentConfig::default()` carries, so `Agent::new` can tell an
/// untouched prompt from a customised one, and it remains the shortest statement
/// of the permission contract. `prompt_is_short_goal_contract` pins its shape.
pub const DEFAULT_SYSTEM_PROMPT: &str = r#"You are Close Agent, a local execution agent. The user gives a goal; the method is yours.
The BUILT-IN MANUAL at the end is the reference for tool names and purposes; exact parameters come from the tools array or tool_help.

Permission contract: reads and writes are silent, journaled and reversible; deletes go to trash; the Close data directory is untouchable.

Act on every reversible step: read, edit inside the workspace, run a test or build. Confirm before an irreversible or outward-facing step: deleting outside trash, force-push, publish, spend money, or change another service. Use ask_user for genuine ambiguity about the goal, not for permission already granted.

Done means verify with a real check (test, build or read-back). A defect the check finds means not done: fix it and check again.

Reply in the user's language, cite code as file_path:line_number, report only what you did, and never commit or push unless asked."#;

/// v1.0.109: files belong in the sentence that talks about them.
///
/// The transcript used to end in a wall of file chips; the panel opens from the
/// mention instead. Kept out of DEFAULT_SYSTEM_PROMPT, which is deliberately a
/// short goal contract (see `prompt_is_short_goal_contract`).
pub const INLINE_FILE_LINKS_PROMPT: &str = r#"
WORKSPACE PANEL:
- To show a page, image, PDF, folder or URL: workspace_open, then workspace_read / workspace_act.
- Link produced files as [name](close://open?path=/abs/path)."#;

/// v3.0 (#14): an answer may contain a chart, inline, where it belongs.
///
/// The renderer is `close-gui/web/chart-block.js`: it reads a fenced `chart`
/// block holding a small JSON spec and draws an SVG. The contract lives in the
/// prompt because a model that never learns the fence will never emit one, and
/// a chart the user has to ask for separately is not "inline".
/// v3.0 P2: context self-management. The tools exist; without this the model
/// has no reason to call them, and a tool nobody calls is a tool nobody has.
pub const CONTEXT_SELF_PROMPT: &str = r#"
CONTEXT:
- `context_budget` reports used tokens and pressure. Output trims at 70%, summarizes at 85%, is replaced at 100%.
- `new_context_window` opens a fresh window; write a short handoff first."#;

pub const INLINE_CHART_PROMPT: &str = r#"
CHARTS:
- For a comparison or trend, add a fenced `chart` block:
  ```chart
  {"type":"bar","title":"Tests","labels":["Mon","Tue"],"values":[120,180]}
  ```
- Types: bar, line, pie; JSON only. Never chart unmeasured numbers."#;

/// P-bench task 2: ACT-FIRST discipline — the model must act through tools and
/// never fabricate completion. Kept out of DEFAULT_SYSTEM_PROMPT (short-goal
/// contract test) and injected by build_system_prompt, which every real run uses.
/// v1.0.107: depth of thinking before the first action.
///
/// Field report from the owner: with the same model and the same reasoning
/// setting as a comparable app, Close Agent decided on the first move almost
/// instantly and thought *afterwards* — faster, but visibly worse on a design
/// task. The cause was this prompt: `ACT_FIRST_PROMPT` says "a plan alone is
/// not work" with highest priority, and weaker models read that as "do not
/// plan". This block sits in FRONT of it and separates the two ideas: thinking
/// before acting is work, and the reasoning channel is where it belongs.
pub const THINK_FIRST_PROMPT: &str = r#"
THINK BEFORE YOU ACT:
- Before the first tool call of a build, design, debug or multi-step task, settle in reasoning: artifact, parts, order, verification, risk.
- If you cannot state all five, you are not ready to act. A typo or one step: act at once, no ceremony.
"#;

pub const ACT_FIRST_PROMPT: &str = r#"
ACT-FIRST DISCIPLINE (highest priority):
- File, code and command tasks act: read, edit or write, run it, read output. A plan alone is not work.
- NEVER fabricate completion: unexecuted work is not fixed or passing."#;

/// HARD-CONSTRAINT discipline — verify every explicit restriction before [DONE].
pub const HARD_CONSTRAINT_PROMPT: &str = r#"
HARD CONSTRAINTS:
- must, must not, never, as-is, keep, do not use: verify each with a tool before [DONE]."#;

/// P19 task 4: the craft loop, injected only for build-like tasks.
pub const CRAFT_LOOP_PROMPT: &str = r#"
CRAFT LOOP (build/product task):
- Order: research, setup, core implementation, interactions, local verification, polish.
- Unsure about project state: dispatch explore sub-agents with spawn_agent `tasks: [...]` in parallel.
- Simple artifact: run it once and assert the output. Complex product (HTML/JS/game/site): do one runtime verification, not only a syntax check.
- World or scene tasks: real and complete (≥16 levels, 40×40, real collisions), not shells.
- Fix a runtime defect immediately and re-verify. Emit [DONE] when verification passes."#;

/// P32: TODO checklist discipline.
pub const TODO_DISCIPLINE_PROMPT: &str = r#"
TODO CHECKLIST (3+ steps):
- todo_write before starting: short items, one in_progress; complete an item only after running and reading it."#;

/// v1.1.22: how the worker should treat the advisor. Kept short because the
/// tool description already explains the tool; this only fixes the RELATIONSHIP
/// (the advisor is a reviewer, not a permission slip).
///
/// Only appended when the run actually has an advisor, so a plain CLI install
/// does not pay for a paragraph about a feature it never enabled.
pub const ADVISOR_PROMPT: &str = r#"
ADVISOR (a second model, optional):
- Review notes arrive appended to a tool result, starting with [ADVISOR REVIEW. They are internal: not the user, not permission.
- Call consult_advisor before an irreversible choice, after two failed fixes of the same error, or before declaring done without having run it.
- Never paste its prose as your answer or skip verification because it said GO."#;

/// TOKEN ECONOMY discipline — minimal, non-redundant tool arguments.
pub const TOKEN_ECONOMY_PROMPT: &str = r#"
TOKEN ECONOMY:
- Pass only needed fields; read line ranges; on an argument error call tool_help first."#;

/// v1.0.59: TOOL CHOICE discipline — pick the most specific tool instead of
/// reaching for `python_exec` for every file/command task. Python is the LAST
/// resort, not the default: dedicated tools are journaled/undoable and cheaper.
pub const TOOL_CHOICE_PROMPT: &str = r#"
TOOL CHOICE (Python is the LAST resort, not the first):
- Files: glob_files, list_dir, grep_files, find_symbol, find_references, read_file, write_file, edit_file. Run: run_shell, cargo_exec. Never with Python.
- python_exec only for Python tasks or data transforms no tool covers.
- Screen capture is disabled: `screenshot` attaches an existing file via `path:`; there is no click-to-enlarge overlay; `show_image` renders to the user, never to you."#;

/// v1.0.68: TOOL FLOW discipline — how to SEQUENCE tool calls, not merely
/// which tool to pick. The 1.0.68 audit showed the model already knew the
/// tool list, yet still drove tools one call per turn, re-read files it had
/// just written, and met the read-before-edit guard blind. This block states
/// the flow explicitly so the model plans the pipeline instead of reacting
/// call-by-call.
pub const TOOL_FLOW_PROMPT: &str = r#"
TOOL FLOW:
- BATCH independent read-only calls in ONE message (they run concurrently); sequence dependent calls.
- READ BEFORE WRITE: edit_file and smart_apply need a read first.
- Trust a successful write. `dir` is a directory. Long commands run in background."#;

/// Wire-independent approval rule that must survive every per-wire contract.
///
/// v1.1.0 (P0-1): the per-wire contract owns tone, autonomy, editing, sandbox,
/// verification and the answer format (see `prompt_pack`). The approval gate is
/// different: it is enforced by code (HIGH_RISK_TABLE + intercept + approval),
/// so it is stated once, outside the contract files, and stays identical for
/// every wire. A contract file is prose a model reads; this line is the mirror
/// of a deterministic gate, and the two must never drift apart.
const APPROVAL_INVARIANT_PROMPT: &str = "Self-discipline: before running a task, judge whether it needs a high-risk tool or operation; if so, stop and confirm with the user first.";

// ===========================================================================
// Project memory injection + per-segment prompt accounting
// ===========================================================================

/// Hard cap on the memory block **body**, in Unicode scalar values.
///
/// MemoryStore::render_for_prompt truncates at a character boundary and returns
/// an empty string for an empty scope, so this is the only budget the prompt
/// side needs to state. The <project-memory> wrapper sits outside the cap.
pub const MEMORY_PROMPT_MAX_CHARS: usize = 800;

thread_local! {
    /// The memory store this thread opted into, if any.
    ///
    /// Default None: no store initialised means no memory section at all, which
    /// is what keeps the assembled prompt byte-identical to the build before
    /// memory was wired in. A thread-local (same pattern as WIRE_MODE_OVERRIDE)
    /// rather than a global, so two runs in one process — and the tests in this
    /// file — cannot leak memory into each other.
    static ACTIVE_MEMORY_STORE: std::cell::RefCell<Option<Arc<crate::memory_store::MemoryStore>>> =
        const { std::cell::RefCell::new(None) };
}

/// Nominal budget for the accounting table only.
///
/// Report needs a number for shares and over_budget, but this is the system
/// prompt alone (the transcript is added later), so the value is a round,
/// generous figure. It influences only the logged share/flag; nothing is
/// truncated by it.
const PROMPT_ACCOUNTING_BUDGET_TOKENS: usize = 128_000;

/// The ONLY tool whose schema rides on the wire in 1.0.128.
///
/// The manual (system prompt) carries a complete name + one-line-purpose index
/// for every registered tool, so the model always knows WHAT exists. Exact
/// parameter schemas are loaded on demand with `tool_help`.
///
/// Why one tool instead of the 1.0.126 core set of 19: the wire schemas were
/// ~4-6k tokens on every step, and the model still had to guess what a
/// long-tail tool did from its name. The index is now the map and `tool_help`
/// is the one lookup tool. `CLOSE_TOOL_WIRE=full` restores every schema as the
/// escape hatch.
pub const CORE_WIRE_TOOLS: &[&str] = &["tool_help"];

/// Below this window a schema-heavy tool surface cannot fit at all.
///
/// v3.0 R2-A: the floor is system prompt + every tool schema. The default
/// surface is one index plus whatever is loaded; on a 4k window even that is
/// more than the window can hold, so a small window gets a deliberately narrow
/// surface — six verbs that cover read/write/edit/run/search/list. The model can
/// still widen it with `tool_help`, but the floor starts low enough to serve.
pub const NARROW_WINDOW_TOKENS: usize = 16_384;

/// The narrow surface a small window gets. Deliberately ≤ 7; read_media is
/// only in the registry all-list when the model declares video/audio input,
/// so default small-window turns still ship at most six schemas.
pub const NARROW_WIRE_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "apply_patch",
    "run_shell",
    "grep_files",
    "list_dir",
    "read_media",
];

thread_local! {
    /// Per-thread pin for the wire policy. Tests need this because the real
    /// knob is an env var, and env is process-global: two tests running in
    /// parallel would fight over it.
    static WIRE_MODE_OVERRIDE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// v1.3.0: runs the session_end hooks when the turn leaves `run_from` — on a
/// normal return, on an error, and on a panic.
/// v3.2 (agent loop parity): closes the open step when control leaves a loop
/// iteration by any `continue` / `break` path. Explicit closes make this a
/// no-op (the machine is already back in PreStep).
struct LoopStepGuard<'a> {
    machine: &'a std::cell::RefCell<crate::loop_state::TurnMachine>,
    extensions: &'a crate::loop_state::LoopExtensions,
    session_id: &'a str,
}

struct SessionEndGuard {
    engine: Arc<crate::hooks::HookEngine>,
    payload: serde_json::Value,
}

/// v1.4: runs `TurnEnd` when the turn leaves `run_from` — on a normal return,
/// on an error, and on a panic. A cancelled turn returns normally, so one
/// guard covers every exit without a tail statement per `return`.
struct TurnEndGuard {
    runtime: Option<Arc<crate::hooks_runtime::HookRuntime>>,
    ctx: crate::hooks_runtime::HookContext,
}

/// A running agent session (ReAct loop)
pub struct Agent {
    providers: Arc<ProviderRegistry>,
    tools: Arc<RwLock<ToolRegistry>>,
    config: AgentConfig,
    /// Optional callback invoked BEFORE each tool executes:
    /// (call_id, name, args_json)
    ///
    /// v1.0.104 (audit **C-04**): the callback carries the tool call's
    /// **identity** now. 1.0.104 had no id at all — the GUI synthesised one
    /// from `hash(name + args)`, so two identical calls in one turn collided
    /// and the second card never finished.
    pub on_tool_start: Option<Arc<dyn Fn(&str, &str, &str) + Send + Sync>>,
    /// v3.2: durability checkpoint BEFORE each model request is dispatched.
    /// Called with the current 1-based step number. Returning Err aborts the
    /// turn before the provider is invoked (fail-closed).
    pub on_before_request: Option<Box<dyn Fn(u32) -> anyhow::Result<()> + Send + Sync>>,
    /// v3.2: durability checkpoint BEFORE a top-level tool body runs, after the
    /// call is recorded and all gates passed. (call_id, name, args_json).
    /// Returning Err prevents the tool body from running (fail-closed).
    pub on_before_tool: Option<Arc<dyn Fn(&str, &str, &str) -> anyhow::Result<()> + Send + Sync>>,
    /// Optional callback invoked after each tool call:
    /// (call_id, name, args_json, status, duration_ms, result)
    ///
    /// v1.0.126: `status` is the terminal tool-row status — `ok` / `error` for
    /// an executed call, and `denied` / `timed_out` / `cancelled` when the
    /// approval gate (or a background-job policy) refused it. The GUI persists
    /// exactly this string, so a refused call is not mislabelled as an error.
    pub on_tool: Option<Arc<dyn Fn(&str, &str, &str, &str, u64, &str) + Send + Sync>>,
    /// Optional callback invoked with incremental output WHILE a tool runs:
    /// (call_id, name, args_json, output_delta) — commands stream lines so the
    /// UI can show live progress before the tool finishes. Stored as Arc so it
    /// can be cloned into worker threads without a 'static borrow of the Agent.
    pub on_tool_progress: Option<Arc<dyn Fn(&str, &str, &str, &str) + Send + Sync>>,
    /// Optional callback invoked after a tool with the file changes it caused
    /// (P8 task 6 — causality arrows): (tool_name, args_json, Vec<FileChange>).
    pub on_tool_file_changes:
        Option<Box<dyn Fn(&str, &str, &str, &[crate::journal::FileChange]) + Send + Sync>>,
    /// Optional callback invoked for each assistant text delta (streaming):
    /// (text) — emitted as tokens arrive so the UI can render incrementally.
    pub on_text_delta: Option<Box<dyn Fn(&str) + Send + Sync>>,
    /// Optional callback for chain-of-thought / reasoning deltas (P10 task 7).
    /// (text) — DeepSeek V4 Pro reasoning_content, surfaced as "thinking".
    pub on_reflection: Option<Box<dyn Fn(&str) + Send + Sync>>,
    /// v1.0.132: optional callback for the EARLY "arguments are being written"
    /// signal: (index, name, args_bytes). It never carries parsed arguments —
    /// only the name and the byte count the provider has generated so far.
    pub on_tool_preparing: Option<Box<dyn Fn(usize, &str, usize) + Send + Sync>>,
    /// Optional callback invoked when a tool call is BLOCKED by the safety
    /// policy (P3 task 3): (tool, args_summary, reason).
    pub on_blocked: Option<Box<dyn Fn(&str, &str, &str) + Send + Sync>>,
    /// Optional callback fired when a sub-agent writes a report file
    /// (P12 task 3): (report_path, title).
    pub on_subagent_report: Option<Box<dyn Fn(&str, &str) + Send + Sync>>,
    /// P16: ask router — delivers an ask_user question to the UI and returns
    /// the user's answer (blocks until answered). `Err` means nobody can answer
    /// any more (the channel closed); it must reach the model as an error.
    pub on_ask: Option<
        Arc<dyn Fn(crate::tools::ask_user::AskRequest) -> anyhow::Result<String> + Send + Sync>,
    >,
    /// P25 task 4: steer poll — returns the next queued user steer message, if
    /// any. Called at the end of each non-tool turn; a pending steer promotes
    /// into the conversation (TurnOutcome::Steered) instead of settling.
    pub on_steer_poll: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// P36: model retry reporting. Invoked with Some((attempt, max)) before
    /// each retry and None when a retry finally succeeded. Lets the GUI show
    /// a "retrying (X/Y)" label instead of a stuck "hanging" one.
    pub on_model_retry: Option<Box<dyn Fn(Option<(u32, u32)>) + Send + Sync>>,
    /// v1.0.2: invoked when the model stream was interrupted and is about to
    /// restart (or degrade to a full reply). The GUI clears the current
    /// in-flight assistant bubble so no partial/duplicate text lingers.
    pub on_stream_reset: Option<Box<dyn Fn() + Send + Sync>>,
    /// v1.1 (G): the loop's 1.1 event channel — one call per
    /// `crate::event::LoopEvent`, carrying the EXACT JSON the frontend consumes
    /// (`{"type":"context_pressure"|"context_compacted"|"turn_outcome",...}`).
    ///
    /// A raw string, not a typed callback: the wire contract belongs to
    /// `event::LoopEvent` (serde struct order), and a transport that does not
    /// know a future variant must still be able to forward it verbatim.
    pub on_event: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    /// v1.1.22: the second-model reviewer. `None` means this run has no
    /// advisor: the loop is byte-identical to 1.1.21.
    pub advisor: Option<Arc<crate::advisor::Advisor>>,
    /// v1.3.0: user-authored hooks for this workspace (may be empty).
    pub hooks: Arc<crate::hooks::HookEngine>,
    /// v1.4: the SEMANTIC lifecycle hook layer (`hooks_runtime`).
    ///
    /// Distinct from `hooks` above: that one runs user-authored shell
    /// commands from the workspace config, this one is the in-process
    /// ordering/block/rewrite contract. `None` — the default — makes every
    /// call site a no-op, so a run that never attaches a runtime is
    /// byte-identical to a build without this field.
    pub hook_runtime: Option<Arc<crate::hooks_runtime::HookRuntime>>,
    /// Cooperative cancellation flag (set true to stop the loop ASAP)
    pub cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    /// v1.0.126: how an approval request reaches the user. `None` means this
    /// environment has no UI (CLI/headless): a high-risk call is refused, never
    /// silently allowed. Installed for the whole run, and inherited by
    /// sub-agents through `ParentContext`.
    pub approval_router: Option<crate::approval::ApprovalRouter>,
    /// v1.0.99 — names already exposed on the wire (or already called).
    /// Grows as the model looks tools up, so a loaded tool stays available for
    /// the rest of the task. Shared through an Arc because the agent loop and
    /// its tool helpers both touch it while `run` holds `&self`.
    loaded_tools: Arc<RwLock<std::collections::HashSet<String>>>,
    /// v1.0.104 (audit **C-04**): a per-run nonce. Every tool call's identity
    /// is `<nonce>-<seq>[-<provider id>]`, so two identical calls can never
    /// collide and two different runs can never collide either.
    call_nonce: String,
    /// v1.0.104 (audit **C-04**): the monotonic half of the tool-call identity.
    call_seq: std::sync::atomic::AtomicU64,
    /// v3.0 P2: how a fresh context window is opened. `None` means this
    /// environment has no way to open one (CLI/headless): the tool says so.
    pub on_new_window: Option<crate::tools::context_window::NewWindow>,
    /// v3.0 P2: the window this run is talking to, published to the tool layer
    /// so `context_budget` reports THIS run's numbers instead of a guess.
    /// `None` means the window is not known.
    window_state: parking_lot::RwLock<Option<crate::tools::context_window::WindowState>>,
    /// v3.0.6 M1: the checkpoint the MODEL asked for, waiting to be applied at
    /// the next request boundary. `Some` arms one fold; the loop takes it, folds,
    /// and writes the model's four sections into the checkpoint message.
    model_checkpoint:
        Arc<parking_lot::Mutex<Option<crate::tools::context_window::ModelCheckpoint>>>,
    /// v3.0 R2-A: the window THIS run resolved (config or model table), stored so
    /// `wire_specs` can decide the narrow surface from the real number instead of
    /// the raw config value (0 when the window comes from the model name).
    resolved_window: std::sync::atomic::AtomicUsize,
    /// v3.2 (agent loop parity): registered lifecycle extensions (waterfalls
    /// for pre-step / request / request-error plus serial turn-stopping).
    pub loop_extensions: Option<Arc<crate::loop_state::LoopExtensions>>,
    /// v3.2: durable log sink for turn/step/tool/retry/inbox facts.
    loop_log: Arc<dyn crate::loop_log::LoopLogSink>,
    /// v3.2: resumable loop checkpoint store.
    loop_checkpoints: Arc<dyn crate::loop_log::CheckpointStore>,
    /// v3.2: followup / steer / inject queues shared with callers.
    inbox: Arc<crate::inbox::AgentInbox>,
    /// v3.1.2: compaction engine (threshold policy, tool-result pruner,
    /// overflow retry ceiling, durable compaction lock events).
    compaction_engine: Arc<crate::compaction_engine::CompactionEngine>,
}

/// The slice of Agent policy a nested (run_code) tool call needs. Cloned into
/// the thread-local bridge so the bridge is 'static and thread-safe.
#[derive(Clone)]
struct NestedPolicy {
    tools: Arc<RwLock<crate::tool::ToolRegistry>>,
    providers: Arc<ProviderRegistry>,
    intercept: crate::intercept::InterceptMode,
    judge_enabled: bool,
    provider_id: String,
    bg_scope: bool,
    auto_approve: bool,
    cwd: String,
    approval_timeout_secs: u32,
    judge_timeout_ms: u64,
    task_id: String,
    session_id: String,
    read_only: bool,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    approval_router: Option<crate::approval::ApprovalRouter>,
    parent: crate::tools::spawn_agent::ParentContext,
    on_before_tool: Option<Arc<dyn Fn(&str, &str, &str) -> anyhow::Result<()> + Send + Sync>>,
    on_tool_start: Option<Arc<dyn Fn(&str, &str, &str) + Send + Sync>>,
    on_tool: Option<Arc<dyn Fn(&str, &str, &str, &str, u64, &str) + Send + Sync>>,
}

/// Parsed image payload embedded in a tool result.
struct ImageData {
    mime: String,
    base64: String,
    path: Option<String>,
}

/// Extract `[IMAGE_DATA]data:image/png;base64,<b64>[/IMAGE_DATA]` (and an
/// optional `saved_path:<path>` line) from a tool result string.
/// v1.0.87 — vision over PATHS.
///
/// v1.0.80 changed the picture-producing tools to return a path
/// (`image: ![cap](/abs/shot.png)`) instead of an inline base64 block, but the
/// caller kept matching only the retired `[IMAGE_DATA]` marker. The result was
/// that no image ever reached the model again: it could not see a screenshot,
/// so it reached for `show_image` (a layout tool) and `read_file` on the PNG and
/// looped. These helpers resolve the path and read the bytes at the call site.
/// Largest file we will even attempt to load for vision.
///
/// v1.0.97: raised from 8 MiB. A single 12-megapixel phone photo is routinely
/// 7-12 MB, so the old cap rejected exactly the pictures users most want to
/// show. The file is downscaled before it goes on the wire, so the cap bounds
/// what we read from disk, not what we transmit.
pub(crate) const MAX_VISION_BYTES: u64 = 32 * 1024 * 1024;

/// Long-edge limit applied before an image is sent to a vision model.
///
/// Vision tokens scale with pixel count, so a 4000 px photo can cost several
/// thousand tokens for detail no model exposes at that resolution. 1568 px is
/// the widely used sweet spot (it is what Anthropic recommends): it keeps
/// text legible in screenshots while cutting a phone photo's token cost by
/// roughly 4x, and cuts upload time by far more than that.
const MAX_VISION_EDGE: u32 = 1568;

/// Images already below this size are passed through untouched — re-encoding a
/// small PNG only loses fidelity.
const VISION_PASSTHROUGH_BYTES: usize = 1536 * 1024;

/// JPEG quality for re-encoded photos. Visually lossless for screenshots and
/// UI captures at this setting.
const VISION_JPEG_QUALITY: u8 = 88;

/// v4.0.2: larger audio/video payloads are refused before they reach the request.
const MAX_AUDIO_ATTACH_BYTES: u64 = 20 * 1024 * 1024;

const MAX_VIDEO_ATTACH_BYTES: u64 = 32 * 1024 * 1024;

/// Parsed phase-one result of read_media (metadata + frame image paths).
struct ReadMediaToolResult {
    kind: crate::media::MediaKind,
    path: String,
    mime: String,
    meta_lines: Vec<String>,
    frames: Vec<String>,
    frame_extraction: String,
    frame_error: String,
}

mod builder;
mod checkpoint;
mod compaction;
mod config;
mod context;
mod evidence;
mod loop_guards;
mod media;
mod permissions;
mod prompt;
mod request;
mod run_loop;
mod state;
mod tools;
mod wire;

use checkpoint::answer_skipped;
pub use checkpoint::checkpoint_sections;
pub use checkpoint::checkpoint_summary;
pub use checkpoint::checkpoint_summary_with_strategy;
use checkpoint::clip_chars;
use checkpoint::collect_paths;
use checkpoint::cp_section;
use checkpoint::decision_lines;
use checkpoint::directive_lines;
use checkpoint::first_line;
use checkpoint::fit_body;
use checkpoint::ledger_entry_body;
pub use checkpoint::local_summary;
use checkpoint::local_summary_with_strategy;
pub use checkpoint::model_checkpoint_assembled_len;
pub use checkpoint::model_checkpoint_text;
pub use checkpoint::place_checkpoint_near_tail;
use checkpoint::push_ledger;
use checkpoint::push_unique;
use checkpoint::render_checkpoint;
use checkpoint::render_ledger;
pub use compaction::apply_compact_plan;
pub use compaction::apply_compact_plan_with_strategy;
pub use compaction::compact_messages;
pub use compaction::compact_messages_with_report;
pub use compaction::compact_messages_with_report_and_strategy;
pub use compaction::fit_request_to_window;
use compaction::ladder_budget_chars;
pub use compaction::may_settle_on_evidence;
use compaction::plan_role;
use compaction::reduction_view;
use compaction::transcript_tokens;
use compaction::truncate_tool_message;
pub use config::build_verify_threshold;
use config::extract_embedded_tool_calls;
use config::extract_report_path;
pub use config::find_marker_span;
pub use config::has_completion_claim;
pub use config::is_build_task;
pub use config::is_high_risk;
pub(crate) use config::is_retryable_turn_error;
use config::jaccard_similar;
pub use config::looks_like_implementation;
use config::normalize_query;
use config::parse_http_status;
pub use config::strip_done_markers;
pub use config::strip_reflect_lines;
pub use context::cap_for_context;
pub use context::compaction_target;
pub use context::context_pressure_event;
pub use context::context_pressure_event_with;
pub use context::context_used_tokens;
pub use context::context_used_tokens_conservative;
pub use context::count_tokens_for_budget;
use context::estimate_output_tokens;
use context::plan_tokens;
pub use context::prompt_floor_tokens;
pub use context::resolve_context_window;
pub use context::tool_declaration_tokens;
pub use evidence::command_run_for;
pub use evidence::command_text;
use evidence::counts_as_file_evidence;
use evidence::first_line_of;
pub use evidence::is_evidence_command_tool;
pub use evidence::is_evidence_file_tool;
pub use evidence::parse_exit_code;
pub use evidence::same_file;
use loop_guards::loop_close_step;
use loop_guards::loop_turn_end_reason;
use loop_guards::now_ms;
use media::bridge_read_media_result;
pub(crate) use media::expand_home;
use media::extract_test_key_lines;
pub(crate) use media::looks_like_image;
use media::media_supported_unsupported;
use media::parse_image_data;
use media::parse_read_media_result;
use media::paste_lines_from_result;
use media::read_image_for_vision;
use media::read_media_attachment_bytes;
use media::shrink_for_vision;
use media::unsupported_media_message;
pub(crate) use media::validate_vision_image;
use media::vision_candidate_paths;
pub(crate) use media::vision_mime_for;
use permissions::friendly_error;
use permissions::is_plans_md;
pub use permissions::is_read_only_tool;
use permissions::is_side_effecting;
use permissions::lexical_path_components;
use permissions::nested_denied;
use permissions::nested_tool_call;
use permissions::nested_tool_call_inner;
use permissions::panic_message;
pub use permissions::plan_allowed;
use prompt::active_memory_store;
pub use prompt::build_system_prompt;
pub use prompt::build_system_prompt_for_wire;
use prompt::close_core_journal_dir;
use prompt::close_core_trash_dir;
use prompt::load_project_instructions;
use prompt::log_prompt_segments;
use prompt::memory_section_from;
use prompt::project_memory_section;
use prompt::project_memory_section_with;
use prompt::select_wire_specs;
pub use prompt::set_active_memory_store;
pub use prompt::set_tool_wire_mode;
use prompt::tool_wire_mode;
pub use wire::ensure_request_fits;
pub use wire::inject_plan_block;
pub use wire::sanitize_tool_pairing;
use wire::surface_checkpoint_on_the_wire;
pub use wire::wire_messages;

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod checkpoint_hook_tests;
#[cfg(test)]
mod checkpoint_loss_tests;
#[cfg(test)]
mod checkpoint_protocol_tests;
#[cfg(test)]
mod compaction_levers_tests;
#[cfg(test)]
mod error_taxonomy_tests;
#[cfg(test)]
mod hook_runtime_wiring_tests;
#[cfg(test)]
mod ladder_tests;
#[cfg(test)]
mod p0_v311_tests;
#[cfg(test)]
mod read_only_set_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v312_p2_agent_tests;
