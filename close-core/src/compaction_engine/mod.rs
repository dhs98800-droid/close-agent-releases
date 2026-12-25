//! Compaction engine: reference packages/compaction/compaction-basic +
//! compaction-image-offload + compaction-tool-result-pruner parity.
//!
//! One engine owns the durable compaction transaction:
//!
//! * compact_if_needed — automatic pressure or provider-confirmed
//!   context-overflow policy;
//! * compact_now — one explicit idle-session reduction below pressure, with
//!   ManualCompactionErrorCode failures;
//! * compact_region — one explicit inclusive positional range.
//!
//! Every run brackets its work with durable compaction/start and
//! compaction/end log events, which are also the session compaction lock: an
//! unmatched start blocks every entry point until a matching end or a newer
//! session end-seed proves it belongs to an earlier lifecycle. The lock covers
//! the WHOLE operation (summarize -> summary record -> replacement -> end), so
//! a crash mid-way leaves a detectable orphaned lock rather than a false claim.
//!
//! Deterministic tool-result pruning runs before range selection once pressure
//! qualifies and again on context overflow; it is model-free and emits an
//! adjacent shadow-price record per replacement. Image offload records durable
//! image/offload decisions selecting the oldest retained input occurrences so
//! a request can shrink without deleting the turns that carried them.

use std::collections::{HashMap, HashSet};

use std::fmt;

use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;

use serde_json::Value;

use crate::provider::{ChatMessage, Role, TokenUsage};

use crate::token_meter::{
    estimate_message, ImageOffloadTarget, ImageRequestPricing, MeterError, MeterEvent,
    MeteredSurfaceNode, ReplayTokenMeter, RequestEnvelope, SurfaceImage, TokenMeasurement,
    TokenSurfaceNode,
};

use crate::tool::ToolSpec;

// ===========================================================================
// Configuration
// ===========================================================================

pub const DEFAULT_THRESHOLD_RATIO: f64 = 0.8;

pub const DEFAULT_RETAIN_RATIO: f64 = 0.16;

pub const DEFAULT_HEADROOM_TOKENS: usize = 65_536;

pub const DEFAULT_COMPACTION_RETRIES: usize = 1;

pub const DEFAULT_MAX_OVERFLOW_RETRIES: usize = 1;

/// Configuration failures judged at load or at the first use of a settings snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactionConfigError {
    UnknownKey(String),
    InvalidValue { key: String, message: String },
    DuplicatePolicy { provider: String, model: String },
    TargetPressure { target_key: String, message: String },
}

/// Exactly one validated retention form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResolvedRetention {
    Ratio(f64),
    Tokens(usize),
}

/// Validated policy fields shared by defaults and exact-target overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPolicyFields {
    pub summarization_provider: String,
    pub summarization_model: String,
    pub max_tokens: usize,
    pub compaction_retries: usize,
    pub max_overflow_retries: usize,
}

/// Validated immutable config whose target-specific defaults remain unresolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCompactionConfig {
    pub threshold_ratio: f64,
    pub headroom_tokens: usize,
    pub retention: ResolvedRetention,
    pub fields: ResolvedPolicyFields,
    pub model_policies: Vec<ResolvedModelPolicy>,
    pub auto: bool,
}

/// One validated exact provider/model override.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModelPolicy {
    pub provider: String,
    pub model: String,
    pub threshold_ratio: Option<f64>,
    pub headroom_tokens: Option<usize>,
    pub retention: Option<ResolvedRetention>,
    pub summarization_provider: Option<String>,
    pub summarization_model: Option<String>,
    pub max_tokens: Option<usize>,
    pub compaction_retries: Option<usize>,
    pub max_overflow_retries: Option<usize>,
}

/// Fully merged policy for one routed conversation target, before capacity scaling.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTargetPolicy {
    pub target: RouteTarget,
    pub threshold_ratio: f64,
    pub headroom_tokens: usize,
    pub retention: ResolvedRetention,
    pub fields: ResolvedPolicyFields,
}

/// One routed model's concrete pressure and retention budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCompactSpec {
    pub target: RouteTarget,
    pub context_window: usize,
    pub threshold_ratio_bps: u32,
    pub threshold_tokens: usize,
    pub retain_tokens: usize,
    pub summarization_provider: String,
    pub summarization_model: String,
    pub max_tokens: usize,
    pub compaction_retries: usize,
    pub max_overflow_retries: usize,
}

/// Exact provider/model pair a policy applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteTarget {
    pub provider: String,
    pub model: String,
}

// ===========================================================================
// Errors and cancellation
// ===========================================================================

/// Expected manual compaction failure classes (reference ManualCompactionErrorCode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManualCompactionErrorCode {
    Busy,
    Cancelled,
    Changed,
    Summary,
    Commit,
    Persistence,
}

/// Typed manual compaction failure carrying its closed error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualCompactionError {
    pub code: ManualCompactionErrorCode,
    pub message: String,
    pub cause: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    MissingSeq(u64),
    OrphanResult { seq: u64, call_id: String },
    DuplicateCall(String),
}

/// Everything the compaction engine can report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactionError {
    Config(CompactionConfigError),
    Manual(ManualCompactionError),
    SurfaceChanged(String),
    Summary(String),
    Commit(String),
    Persistence(String),
    ImageOffloadRequired { count: usize },
    Pairing(PairingError),
    InvalidRegion(String),
    NoSafeRange(String),
    StillAboveThreshold(String),
    Meter(MeterError),
    Cancelled,
    Busy(String),
    PruneConfig(String),
}

/// Cooperative cancellation token threaded through every engine entry point.
#[derive(Debug, Default)]
pub struct CancelToken {
    cancelled: AtomicBool,
}

// ===========================================================================
// Checkpoint framing and summarization
// ===========================================================================

/// Transaction identity carried by a replacement checkpoint message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionCheckpointSource {
    pub compaction_id: String,
    pub source_command_id: Option<String>,
}

pub const SUMMARY_OPEN_TAG: &str = "<compacted-summary>";

pub const SUMMARY_CLOSE_TAG: &str = "</compacted-summary>";

/// Framing that makes the replacement user message established context.
pub const CHECKPOINT_PREAMBLE: &str = "This is an automatically generated checkpoint condensing an earlier span of the conversation to free up context. Treat the captured context as established background and build on it without restating it. Continue the task directly from the messages that follow, without acknowledging this checkpoint.";

/// The summarization directive delivered as the FINAL user message (prefix
/// cache preserving, same wording as reference COMPACTION_INSTRUCTION).
pub const COMPACTION_INSTRUCTION: &str = "CONTEXT CHECKPOINT COMPACTION: create a handoff summary for the model that resumes this task.\n\nInclude current progress and key decisions, important context and constraints, what remains (next steps), and critical data or references. Be concise and structured.\n\n- Output only the checkpoint text; do not call tools.\n- If an earlier <compacted-summary> exists, keep facts still true and merge newer information.\n";

/// Replayed conversation surface the summarizer condenses.
#[derive(Debug, Clone)]
pub struct SummarizationInput {
    pub tools: Option<Vec<ToolSpec>>,
    pub messages: Vec<ChatMessage>,
}

/// Safe summary content plus the exact auxiliary call envelope recorded with it.
#[derive(Debug, Clone)]
pub struct SummaryResult {
    pub summary: String,
    pub provider: String,
    pub model: String,
    pub max_tokens: Option<usize>,
    pub usage: Option<TokenUsage>,
    pub raw_output: Option<String>,
    pub llm_stream_call: bool,
}

/// One-shot summarization backend (model-backed or deterministic).
pub trait Summarizer: Send + Sync {
    fn summarize(
        &self,
        input: &SummarizationInput,
        cancel: &CancelToken,
    ) -> Result<SummaryResult, CompactionError>;
}

/// Closure-backed summarizer adapter.
pub struct FnSummarizer<F>(pub F);

// ===========================================================================
// Session log and surface
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone)]
pub struct SurfaceNode {
    pub seq: u64,
    pub kind: NodeKind,
    pub message: ChatMessage,
    pub images: Vec<SurfaceImage>,
    pub checkpoint: Option<CompactionCheckpointSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionLifecycle {
    pub compaction_id: String,
    pub source_command_id: Option<String>,
    pub turn: Option<u32>,
}

/// One durable session event. Sequence numbers are dense log positions.
#[derive(Debug, Clone)]
pub enum SessionLogEvent {
    TurnStart {
        seq: u64,
        turn: u32,
    },
    TurnEnd {
        seq: u64,
        turn: u32,
    },
    SessionEndSeed {
        seq: u64,
    },
    Message {
        seq: u64,
        kind: NodeKind,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
        usage: Option<TokenUsage>,
        turn: Option<u32>,
        step: Option<u32>,
    },
    Replacement {
        seq: u64,
        kind: NodeKind,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
        start_seq: u64,
        end_seq: u64,
        cites: Vec<u64>,
        checkpoint: Option<CompactionCheckpointSource>,
    },
    RequestHeader {
        seq: u64,
        header: RequestEnvelope,
    },
    ImageOffload {
        seq: u64,
        targets: Vec<ImageOffloadTarget>,
    },
    CompactionStart {
        seq: u64,
        lifecycle: CompactionLifecycle,
    },
    CompactionSummary {
        seq: u64,
        lifecycle: CompactionLifecycle,
        summary: String,
        raw_output: Option<String>,
        llm_stream_call: bool,
        shadowed_range: (u64, u64),
        shadowed_seqs: Vec<u64>,
        shadowed_token_count: usize,
        provider: String,
        model: String,
        max_tokens: Option<usize>,
        usage: Option<TokenUsage>,
    },
    CompactionEnd {
        seq: u64,
        lifecycle: CompactionLifecycle,
        error: Option<String>,
    },
    CompactionPrune {
        seq: u64,
        shadowed_range: (u64, u64),
        shadowed_seqs: Vec<u64>,
        shadowed_token_count: usize,
    },
}

/// Independent inspection of open-turn, unmatched-compaction and latest end-seed state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EntryState {
    pub open_turn: Option<u32>,
    pub unmatched_compaction_start: Option<u64>,
    pub latest_end_seed_seq: Option<u64>,
}

/// Agent-owned durable session surface and compaction log.
#[derive(Debug, Clone, Default)]
pub struct CompactionSession {
    log: Vec<SessionLogEvent>,
    surface: Vec<SurfaceNode>,
    generation: u64,
}

#[derive(Debug, Clone)]
struct SurfaceSelection {
    start: u64,
    end: u64,
    start_idx: usize,
    end_idx: usize,
    shadowed_seqs: Vec<u64>,
}

// ===========================================================================
// Deterministic tool-result pruner
// ===========================================================================

/// Fixed marker substituted for every removed middle span.
pub const PRUNE_MARKER: &str = "\n\n[... tool result middle pruned ...]\n\n";

/// Character-budget policy for deterministic tool-result pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneConfig {
    pub threshold_chars: usize,
    pub head_chars: usize,
    pub tail_chars: usize,
}

/// One content chunk for block-preserving pruning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PruneBlock {
    Text(String),
    Rich(String),
}

/// Cited source event and size accounting for one landed surface replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedEntry {
    pub original_seq: u64,
    pub replacement_seq: u64,
    pub call_id: String,
    pub chars_before: usize,
    pub chars_after: usize,
}

/// Aggregate outcome of one stable-surface pruning pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneResult {
    pub pruned: Vec<PrunedEntry>,
    pub chars_removed: usize,
}

/// Maximum accumulated base64 image payload after Files API fallback (20 MiB).
pub const DEFAULT_MAX_INLINE_REQUEST_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// Maximum number of represented images per chat request.
pub const DEFAULT_MAX_IMAGES_PER_REQUEST: usize = 600;

/// Deterministic base64-byte removal step after inline fallback exceeds its bound.
pub const DEFAULT_INLINE_IMAGE_OFFLOAD_BYTE_QUANTUM: usize = 10 * 1024 * 1024;

/// Deterministic image-count removal step.
pub const DEFAULT_IMAGE_OFFLOAD_COUNT_QUANTUM: usize = 20;

// ===========================================================================
// Engine
// ===========================================================================

/// The model capability facts a routed policy needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModelInfo {
    pub context_window: Option<usize>,
    pub default_max_tokens: Option<usize>,
}

/// Per-call context supplied to engine entry points.
pub struct CompactionCall<'a> {
    /// Effective request envelope (overrides the latest logged header).
    pub header: Option<&'a RequestEnvelope>,
    /// Conversation fallback route when no summarized route is configured.
    pub conversation_route: Option<&'a RouteTarget>,
    /// Routed model capacity facts.
    pub model_info: ModelInfo,
    /// Tools on the wire (also supplied to summarization input when the header
    /// carries none).
    pub tools: &'a [ToolSpec],
    /// One-shot summarizer.
    pub summarizer: &'a dyn Summarizer,
    /// Cancellation forwarded to summarization.
    pub cancel: &'a CancelToken,
    /// Optional route image pricing for measurement.
    pub pricing: Option<&'a dyn ImageRequestPricing>,
    /// Optional durability checkpoint after a successfully closed bracket.
    pub flush: Option<&'a (dyn Fn() -> Result<(), String> + Send + Sync)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionTrigger {
    Pressure,
    ContextOverflow,
}

/// Region transaction ownership: automatic events live inside an open turn;
/// manual idle compaction writes a standalone turn: null bracket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionOwner {
    CurrentTurn,
    Standalone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StabilityMode {
    WholeSurface,
    SelectedSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Summary,
    Commit,
}

/// The compaction engine and its policy.
pub struct CompactionEngine {
    config: ResolvedCompactionConfig,
    prune_config: Option<PruneConfig>,
    overflow_retries: Mutex<HashMap<String, usize>>,
    /// True when a caller supplied an explicit policy (config section or
    /// builder); the agent loop only overrides its legacy thresholds then.
    policy_configured: bool,
}

/// Outcome of the human-facing /compact command over the engine seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactCommandOutcome {
    pub ok: bool,
    pub text: String,
    pub error_code: Option<ManualCompactionErrorCode>,
    pub source_event_seq: Option<u64>,
    pub result: Option<CompactionResult>,
}

/// What the caller should do after handling a provider request error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowAction {
    Retry,
    Next,
}

/// Classified provider request failure for overflow / image recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestFailure {
    ContextOverflow,
    ImageOffloadRequired { count: usize },
    Other,
}

struct PreparedCompaction {
    selection: SurfaceSelection,
    measurement: TokenMeasurement,
    selected_nodes: Vec<TokenSurfaceNode>,
    shadowed_token_count: usize,
    shadowed_route_token_count: usize,
    input: SummarizationInput,
}

struct PendingResult {
    summary_seq: u64,
    #[allow(dead_code)]
    replacement_seq: u64,
    summary: String,
    shadowed_range: (u64, u64),
    shadowed_seqs: Vec<u64>,
    shadowed_token_count: usize,
}

/// Result of a successful compaction operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionResult {
    pub compaction_id: String,
    pub source_command_id: Option<String>,
    pub start_seq: u64,
    pub summary_seq: u64,
    pub end_seq: u64,
    pub summary: String,
    pub shadowed_range: (u64, u64),
    pub shadowed_seqs: Vec<u64>,
    pub shadowed_token_count: usize,
}

struct RegionOptions<'a> {
    owner: RegionOwner,
    stability: StabilityMode,
    source_command_id: Option<String>,
    flush: Option<&'a (dyn Fn() -> Result<(), String> + Send + Sync)>,
}

// ===========================================================================
// Deterministic local summarizer (no model available / tests)
// ===========================================================================

/// A compact deterministic summarizer used when no model call is available.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeterministicSummarizer;

/// One-shot summarizer backed by a real model provider. Mirrors reference
/// compaction-basic summarizeWithLlm: the replayed conversation goes through
/// the same summary prompt as Agent::summarize and one tool-free request.
pub struct ProviderSummarizer {
    providers: std::sync::Arc<crate::provider::ProviderRegistry>,
    provider_id: String,
}

/// Records which summarizer actually produced the checkpoint so /compact can
/// say honestly whether a model or the deterministic fallback ran.
#[derive(Default)]
pub struct SummaryModeState {
    used_model: AtomicBool,
    fallback_reason: Mutex<Option<String>>,
}

/// Model-first summarizer that degrades to DeterministicSummarizer and records
/// why. Cancellation is never swallowed.
pub struct ResilientSummarizer<'a> {
    primary: Option<&'a dyn Summarizer>,
    initial_reason: Option<String>,
    state: &'a SummaryModeState,
    fallback: DeterministicSummarizer,
}

mod config;
mod engine;
mod errors;
mod prune;
mod session;

pub use config::default_resolved_config;
pub use config::parse_compaction_config_json;
use config::policy_config_keys;
use config::policy_keys;
use config::ratio;
pub use config::reserved_completion_tokens;
pub use config::resolve_compact_spec;
pub use config::resolve_prune_config;
pub use config::resolve_prune_config_json;
pub use config::resolve_target_policy;
use config::string_field;
use config::unsigned;
use engine::build_summarization_input;
pub use engine::classify_request_failure;
pub use engine::execute_compact_command;
pub use engine::render_summarization_conversation;
pub use prune::base64_decoded_len;
pub use prune::code_point_length;
pub use prune::image_offload_required_count;
pub use prune::measure_prune_blocks;
pub use prune::offload_message_images;
pub use prune::offload_oldest_images;
pub use prune::prune_blocks;
pub use prune::prune_text;
pub use session::compact_checkpoint_source;
pub use session::extract_checkpoint_summary;
pub use session::frame_summary;
pub use session::is_compact_checkpoint_text;
pub use session::message_eq;
use session::prefix_balanced;
pub use session::select_compactable_range;
pub use session::tool_pairing_balanced_after;
pub use session::tool_pairing_balanced_before;
use session::validate_surface_region;

#[cfg(test)]
mod tests;
