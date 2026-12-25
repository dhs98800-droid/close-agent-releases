//! The agent-loop turn/step state machine and its lifecycle extension points.
//!
//! Mirrors reference's turn flow (`docs/architecture.md` Turn flow,
//! `packages/core/agent-loop/src/agent.ts`):
//!
//! ```text
//! start_turn            -> PreStep       turn/start
//! begin_step            -> Request       step/start
//! begin_streaming       -> Streaming
//! begin_tool_batch      -> ToolBatch     (optional: step called tools)
//! end_tool_batch        -> Request       (next step may follow)
//! end_step              -> PreStep       step/end
//! enter_turn_stopping   -> TurnStopping  agent/turn-stopping (serial)
//! end_turn(reason)      -> Idle          turn/end
//! ```
//!
//! Every transition is validated (an illegal transition is an error, never a
//! silent state change) and appended to a [LoopLogSink] as durable facts.
//!
//! On top of the machine sits the lifecycle waterfall contract:
//!
//! * [LoopExtension::pre_step] — accept, rewrite, or reject the claimed input.
//! * [LoopExtension::request] — adjust request controls (never provider/model
//!   or reasoning effort, which are fixed at step preparation).
//! * [LoopExtension::request_error] — recover from a failed attempt, e.g. the
//!   retry policy returning [RequestErrorAction::Retry].
//! * [LoopExtension::turn_stopping] — serial hook with no `next`; it may inject
//!   more input (through the inbox) and keep the turn open.
//! * notification hooks: `turn_start`, `step_start`, `step_end`, `turn_end`.
//!
//! Waterfall listeners receive a `next` closure. Calling `next(input)`
//! delegates to the remaining listeners and finally the loop's fallback;
//! returning without calling `next` short-circuits the chain.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::loop_log::{CheckpointStore, LoopCheckpoint, LoopLogSink, LoopRecord};

/// Why a turn ended (mirrors reference `TurnEndReason`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnEndReason {
    /// The model finished with no further work owed.
    Completed,
    /// The output-token ceiling was reached (sticky across a turn).
    MaxTokens,
    /// `agent/pre-step` rejected input (or the first enter was rewritten empty).
    Blocked {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
    /// A failure ended the turn; `code` is the structured failure code.
    Error {
        code: String,
        message: String,
    },
    /// Cancellation ended the turn (user Stop, parent, disposed, hook).
    Aborted {
        reason: String,
    },
    /// An interrupted turn (process loss / resume repair).
    Interrupted,
}

impl TurnEndReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::MaxTokens => "max_tokens",
            Self::Blocked { .. } => "blocked",
            Self::Error { .. } => "error",
            Self::Aborted { .. } => "aborted",
            Self::Interrupted => "interrupted",
        }
    }
}

/// The loop phase. Distinct from the public `AgentPhase` (which also carries
/// higher-level convergence states); this one is the *turn flow* machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopPhase {
    Idle,
    PreStep,
    Request,
    Streaming,
    ToolBatch,
    TurnStopping,
}

impl LoopPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::PreStep => "pre_step",
            Self::Request => "request",
            Self::Streaming => "streaming",
            Self::ToolBatch => "tool_batch",
            Self::TurnStopping => "turn_stopping",
        }
    }
}

impl fmt::Display for LoopPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An illegal state-machine transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopTransitionError {
    pub from: LoopPhase,
    pub action: &'static str,
}

impl fmt::Display for LoopTransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "illegal loop transition: {} from phase {}",
            self.action, self.from
        )
    }
}

impl std::error::Error for LoopTransitionError {}

/// Durable turn/step state machine.
pub struct TurnMachine {
    session_id: String,
    turn: u64,
    step: u64,
    phase: LoopPhase,
    log: Arc<dyn LoopLogSink>,
    checkpoints: Arc<dyn CheckpointStore>,
    /// Whether the current step has opened a tool batch.
    step_had_tools: bool,
    /// v4.0.0 (P2-6): the inbox whose queues are persisted into every
    /// checkpoint and restored on resume.
    inbox: Option<Arc<crate::inbox::AgentInbox>>,
}

impl TurnMachine {
    /// Fresh machine at turn 0, step 0, Idle.
    pub fn new(
        session_id: impl Into<String>,
        log: Arc<dyn LoopLogSink>,
        checkpoints: Arc<dyn CheckpointStore>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            turn: 0,
            step: 0,
            phase: LoopPhase::Idle,
            log,
            checkpoints,
            step_had_tools: false,
            inbox: None,
        }
    }

    /// v4.0.0 (P2-6): attach the inbox so checkpoint()/persist() always carry
    /// the live queues (and resume restores them).
    pub fn with_inbox(mut self, inbox: Arc<crate::inbox::AgentInbox>) -> Self {
        self.inbox = Some(inbox);
        self
    }

    /// Resume from a stored checkpoint: turn/step counters are restored, the
    /// phase starts clean at Idle (a half-open step is never resumed as live).
    pub fn resume(
        session_id: impl Into<String>,
        log: Arc<dyn LoopLogSink>,
        checkpoints: Arc<dyn CheckpointStore>,
    ) -> Self {
        Self::resume_inner(session_id.into(), log, checkpoints, None)
    }

    /// v4.0.0 (P2-6): resume AND restore the durable inbox from the checkpoint.
    /// Queued followup/steer messages come back with their text; claims left
    /// pending by a crashed process become interrupted claims and are returned
    /// to the next-turn queue head via restore_interrupted().
    pub fn resume_with_inbox(
        session_id: impl Into<String>,
        log: Arc<dyn LoopLogSink>,
        checkpoints: Arc<dyn CheckpointStore>,
        inbox: Arc<crate::inbox::AgentInbox>,
    ) -> Self {
        Self::resume_inner(session_id.into(), log, checkpoints, Some(inbox))
    }

    fn resume_inner(
        session_id: String,
        log: Arc<dyn LoopLogSink>,
        checkpoints: Arc<dyn CheckpointStore>,
        inbox: Option<Arc<crate::inbox::AgentInbox>>,
    ) -> Self {
        let loaded = checkpoints
            .load()
            .filter(|cp| cp.session_id == session_id);
        let (turn, step) = loaded
            .as_ref()
            .map(|cp| (cp.turn, cp.step))
            .unwrap_or((0, 0));
        if let (Some(inbox), Some(cp)) = (&inbox, &loaded) {
            use crate::inbox::{InboxMessage, InboxSnapshot};
            let mut snap = cp.inbox_snapshot.clone();
            // Backward compatibility: older checkpoints carried ids only.
            let recover = |ids: &[String]| -> Vec<InboxMessage> {
                ids.iter()
                    .map(|id| InboxMessage::new("", "recovered").with_id(id.clone()))
                    .collect()
            };
            if snap.next_turn.is_empty() && !cp.next_turn.is_empty() {
                snap.next_turn = recover(&cp.next_turn);
            }
            if snap.next_step.is_empty() && !cp.next_step.is_empty() {
                snap.next_step = recover(&cp.next_step);
            }
            if snap.pending_claims.is_empty() && !cp.pending_claims.is_empty() {
                snap.pending_claims = recover(&cp.pending_claims);
            }
            if snap.interrupted_claims.is_empty() && !cp.interrupted_claims.is_empty() {
                snap.interrupted_claims = recover(&cp.interrupted_claims);
            }
            // A claim left pending by a crash never reached step/start: it is
            // an interrupted claim and must return to the queue head.
            if !snap.pending_claims.is_empty() {
                let pending = std::mem::take(&mut snap.pending_claims);
                snap.interrupted_claims.splice(0..0, pending);
            }
            let non_empty = snap != InboxSnapshot::default();
            if non_empty {
                inbox.restore_snapshot(snap);
                inbox.restore_interrupted();
                inbox.persist_current();
            }
        }
        Self {
            session_id,
            turn,
            step,
            phase: LoopPhase::Idle,
            log,
            checkpoints,
            step_had_tools: false,
            inbox,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn turn(&self) -> u64 {
        self.turn
    }
    pub fn step(&self) -> u64 {
        self.step
    }
    pub fn phase(&self) -> LoopPhase {
        self.phase
    }
    pub fn step_had_tools(&self) -> bool {
        self.step_had_tools
    }
    pub fn log(&self) -> &Arc<dyn LoopLogSink> {
        &self.log
    }
    pub fn checkpoints(&self) -> &Arc<dyn CheckpointStore> {
        &self.checkpoints
    }

    fn illegal(&self, action: &'static str) -> LoopTransitionError {
        LoopTransitionError {
            from: self.phase,
            action,
        }
    }

    /// Open a new turn: Idle -> PreStep. Appends `turn/start`.
    pub fn start_turn(&mut self) -> Result<u64, LoopTransitionError> {
        if self.phase != LoopPhase::Idle {
            return Err(self.illegal("start_turn"));
        }
        self.turn += 1;
        self.step = 0;
        self.phase = LoopPhase::PreStep;
        self.step_had_tools = false;
        self.log.append(LoopRecord::TurnStart { turn: self.turn });
        self.log_phase();
        self.persist();
        Ok(self.turn)
    }

    /// Open a step: PreStep -> Request. Appends `step/start`.
    pub fn begin_step(&mut self) -> Result<(u64, u64), LoopTransitionError> {
        if self.phase != LoopPhase::PreStep {
            return Err(self.illegal("begin_step"));
        }
        self.step += 1;
        self.phase = LoopPhase::Request;
        self.step_had_tools = false;
        self.log
            .append(LoopRecord::StepStart {
                turn: self.turn,
                step: self.step,
            });
        self.log_phase();
        self.persist();
        Ok((self.turn, self.step))
    }

    /// Request resolution finished and the model stream starts.
    pub fn begin_streaming(&mut self) -> Result<(), LoopTransitionError> {
        if self.phase != LoopPhase::Request {
            return Err(self.illegal("begin_streaming"));
        }
        self.phase = LoopPhase::Streaming;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// The model asked for tools: Streaming -> ToolBatch.
    pub fn begin_tool_batch(&mut self) -> Result<(), LoopTransitionError> {
        if self.phase != LoopPhase::Streaming {
            return Err(self.illegal("begin_tool_batch"));
        }
        self.phase = LoopPhase::ToolBatch;
        self.step_had_tools = true;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// The tool batch settled: ToolBatch -> Request (next attempt / no-op).
    pub fn end_tool_batch(&mut self) -> Result<(), LoopTransitionError> {
        if self.phase != LoopPhase::ToolBatch {
            return Err(self.illegal("end_tool_batch"));
        }
        self.phase = LoopPhase::Request;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// Close the step (from Request, Streaming or ToolBatch) -> PreStep.
    /// Appends `step/end` unconditionally (also on failure paths).
    pub fn end_step(&mut self, step_end: Option<&str>) -> Result<(), LoopTransitionError> {
        if !matches!(
            self.phase,
            LoopPhase::Request | LoopPhase::Streaming | LoopPhase::ToolBatch
        ) {
            return Err(self.illegal("end_step"));
        }
        self.log.append(LoopRecord::StepEnd {
            turn: self.turn,
            step: self.step,
            step_end: step_end.map(|s| s.to_string()),
        });
        self.phase = LoopPhase::PreStep;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// No further step is owed: PreStep -> TurnStopping (serial hook runs).
    pub fn enter_turn_stopping(&mut self) -> Result<(), LoopTransitionError> {
        if self.phase != LoopPhase::PreStep {
            return Err(self.illegal("enter_turn_stopping"));
        }
        self.phase = LoopPhase::TurnStopping;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// A `turn-stopping` listener injected next-step input: TurnStopping ->
    /// PreStep so the loop claims it and opens another step.
    pub fn reopen_after_stopping(&mut self) -> Result<(), LoopTransitionError> {
        if self.phase != LoopPhase::TurnStopping {
            return Err(self.illegal("reopen_after_stopping"));
        }
        self.phase = LoopPhase::PreStep;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// Close the turn from any non-idle phase. Appends `turn/end`.
    pub fn end_turn(&mut self, reason: TurnEndReason) -> Result<(), LoopTransitionError> {
        if self.phase == LoopPhase::Idle {
            return Err(self.illegal("end_turn"));
        }
        self.log.append(LoopRecord::TurnEnd {
            turn: self.turn,
            reason,
        });
        self.phase = LoopPhase::Idle;
        self.step_had_tools = false;
        self.log_phase();
        self.persist();
        Ok(())
    }

    /// True while a turn is open.
    pub fn is_active(&self) -> bool {
        self.phase != LoopPhase::Idle
    }

    fn log_phase(&self) {
        self.log.append(LoopRecord::TurnPhase {
            turn: self.turn,
            step: self.step,
            phase: self.phase.as_str().to_string(),
        });
    }

    /// Build the checkpoint for the current position (including the durable
    /// inbox queues when an inbox is attached).
    pub fn checkpoint(&self) -> LoopCheckpoint {
        let mut cp = LoopCheckpoint {
            session_id: self.session_id.clone(),
            turn: self.turn,
            step: self.step,
            phase: self.phase.as_str().to_string(),
            updated_at_ms: now_ms(),
            ..Default::default()
        };
        if let Some(inbox) = &self.inbox {
            inbox.fill_checkpoint(&mut cp);
        }
        cp
    }

    fn persist(&self) {
        self.checkpoints.save(&self.checkpoint());
    }
}

/// Current wall-clock milliseconds since the epoch (0 if the clock is before it).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ───────────────────────────── lifecycle extensions ─────────────────────────

/// Read-only turn context passed to notification hooks.
#[derive(Debug, Clone)]
pub struct TurnContext {
    pub turn: u64,
    pub session_id: String,
}

/// Read-only step context passed to notification hooks.
#[derive(Debug, Clone)]
pub struct StepContext {
    pub turn: u64,
    pub step: u64,
    pub session_id: String,
}

/// Input claimed for one step, proposed to `agent/pre-step`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreStepInput {
    pub turn: u64,
    pub step: u64,
    pub messages: Vec<String>,
}

/// What `agent/pre-step` decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreStepDecision {
    Enter {
        messages: Vec<String>,
        /// Start a fresh request series (e.g. surface replacement).
        starts_request_series: bool,
    },
    Reject {
        reason: String,
    },
}

impl PreStepDecision {
    pub fn enter(messages: Vec<String>) -> Self {
        Self::Enter {
            messages,
            starts_request_series: false,
        }
    }
    pub fn reject(reason: impl Into<String>) -> Self {
        Self::Reject {
            reason: reason.into(),
        }
    }
}

/// Request controls a step proposes to the provider. Provider, model and
/// reasoning effort are fixed by step preparation: `agent/request` may adjust
/// sampling controls but must not change those three fields.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestControls {
    pub provider: String,
    pub model: String,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
}

impl Default for RequestControls {
    fn default() -> Self {
        Self {
            provider: String::new(),
            model: String::new(),
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
        }
    }
}

/// A failed model request attempt, offered to `agent/request-error`.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestErrorInput {
    pub turn: u64,
    pub step: u64,
    pub provider: String,
    pub policy_key: String,
    pub policy: crate::llm_retry::RetryPolicy,
    pub failure: crate::llm_retry::LlmFailure,
    pub retry: u32,
    pub retry_id: String,
}

/// What `agent/request-error` decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestErrorAction {
    /// Terminal: let the failure close the turn.
    Terminal,
    /// Re-run this step inside the same open turn.
    Retry,
}

/// Input to the serial `agent/turn-stopping` hook. A listener that wants to
/// keep the turn open calls [TurnStoppingInput::inject] (the loop checks the
/// inbox after the hook and reopens when something was injected).
#[derive(Clone)]
pub struct TurnStoppingInput {
    pub turn: u64,
    pub session_id: String,
    injector: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

impl std::fmt::Debug for TurnStoppingInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnStoppingInput")
            .field("turn", &self.turn)
            .field("session_id", &self.session_id)
            .field("has_injector", &self.injector.is_some())
            .finish()
    }
}

impl TurnStoppingInput {
    pub fn new(turn: u64, session_id: impl Into<String>) -> Self {
        Self {
            turn,
            session_id: session_id.into(),
            injector: None,
        }
    }
    /// Attach the inbox-backed injector used by [Self::inject].
    pub fn with_injector(mut self, injector: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        self.injector = Some(injector);
        self
    }
    /// Inject text into the next-step queue. Returns true when an injector
    /// was attached (false in standalone tests without an inbox).
    pub fn inject(&self, text: impl Into<String>) -> bool {
        match &self.injector {
            Some(f) => {
                f(text.into());
                true
            }
            None => false,
        }
    }
}

/// Shorthand next-closure types for waterfall hooks.
pub type PreStepNext<'a> = &'a mut (dyn FnMut(PreStepInput) -> PreStepDecision + 'a);
pub type RequestNext<'a> = &'a mut (dyn FnMut(RequestControls) -> RequestControls + 'a);
pub type RequestErrorNext<'a> =
    &'a mut (dyn FnMut(&RequestErrorInput) -> RequestErrorAction + 'a);

/// One registered loop extension. Every method has a delegating default, so an
/// extension overrides only the lifecycle points it cares about.
pub trait LoopExtension: Send + Sync {
    /// Stable name for diagnostics.
    fn name(&self) -> &str {
        "extension"
    }
    /// Observe a turn opening.
    fn turn_start(&self, _ctx: &TurnContext) {}
    /// Observe a step opening.
    fn step_start(&self, _ctx: &StepContext) {}
    /// Observe a step closing (always fires, including failures).
    fn step_end(&self, _ctx: &StepContext, _reason: Option<&str>) {}
    /// Observe a turn closing.
    fn turn_end(&self, _ctx: &TurnContext, _reason: &TurnEndReason) {}
    /// Waterfall: accept / rewrite / reject the claimed step input.
    fn pre_step(&self, input: PreStepInput, next: PreStepNext<'_>) -> PreStepDecision {
        next(input)
    }
    /// Waterfall: adjust request controls.
    fn request(&self, input: RequestControls, next: RequestNext<'_>) -> RequestControls {
        next(input)
    }
    /// Waterfall: recover from a failed request attempt.
    fn request_error(
        &self,
        input: &RequestErrorInput,
        next: RequestErrorNext<'_>,
    ) -> RequestErrorAction {
        next(input)
    }
    /// Serial hook: no `next`; runs after the last step when nothing is owed.
    fn turn_stopping(&self, _input: &TurnStoppingInput) {}
}

/// Ordered registry of loop extensions.
#[derive(Default, Clone)]
pub struct LoopExtensions {
    list: Vec<Arc<dyn LoopExtension>>,
}

impl fmt::Debug for LoopExtensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopExtensions")
            .field("len", &self.list.len())
            .finish()
    }
}

impl LoopExtensions {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with(mut self, ext: Arc<dyn LoopExtension>) -> Self {
        self.list.push(ext);
        self
    }
    pub fn register(&mut self, ext: Arc<dyn LoopExtension>) {
        self.list.push(ext);
    }
    /// Insert an extension ahead of every registered listener. The loop uses
    /// this for its provider retry policy so `always` mode can delegate
    /// downstream first.
    pub fn prepend(&mut self, ext: Arc<dyn LoopExtension>) {
        self.list.insert(0, ext);
    }
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
    pub fn len(&self) -> usize {
        self.list.len()
    }
    pub fn names(&self) -> Vec<String> {
        self.list.iter().map(|e| e.name().to_string()).collect()
    }

    /// Waterfall for `agent/pre-step`.
    pub fn run_pre_step(
        &self,
        input: PreStepInput,
        fallback: &mut dyn FnMut(PreStepInput) -> PreStepDecision,
    ) -> PreStepDecision {
        self.pre_step_at(0, input, fallback)
    }

    fn pre_step_at(
        &self,
        index: usize,
        input: PreStepInput,
        fallback: &mut dyn FnMut(PreStepInput) -> PreStepDecision,
    ) -> PreStepDecision {
        match self.list.get(index) {
            None => fallback(input),
            Some(ext) => {
                let fb = &mut *fallback;
                let mut next = |next_input: PreStepInput| {
                    self.pre_step_at(index + 1, next_input, fb)
                };
                ext.pre_step(input, &mut next)
            }
        }
    }

    /// Waterfall for `agent/request`.
    pub fn run_request(
        &self,
        input: RequestControls,
        fallback: &mut dyn FnMut(RequestControls) -> RequestControls,
    ) -> RequestControls {
        self.request_at(0, input, fallback)
    }

    fn request_at(
        &self,
        index: usize,
        input: RequestControls,
        fallback: &mut dyn FnMut(RequestControls) -> RequestControls,
    ) -> RequestControls {
        match self.list.get(index) {
            None => fallback(input),
            Some(ext) => {
                let mut next = |next_input: RequestControls| {
                    self.request_at(index + 1, next_input, fallback)
                };
                ext.request(input, &mut next)
            }
        }
    }

    /// Waterfall for `agent/request-error`.
    pub fn run_request_error(
        &self,
        input: &RequestErrorInput,
        fallback: &mut dyn FnMut(&RequestErrorInput) -> RequestErrorAction,
    ) -> RequestErrorAction {
        self.request_error_at(0, input, fallback)
    }

    fn request_error_at(
        &self,
        index: usize,
        input: &RequestErrorInput,
        fallback: &mut dyn FnMut(&RequestErrorInput) -> RequestErrorAction,
    ) -> RequestErrorAction {
        match self.list.get(index) {
            None => fallback(input),
            Some(ext) => {
                let mut next =
                    |next_input: &RequestErrorInput| self.request_error_at(index + 1, next_input, fallback);
                ext.request_error(input, &mut next)
            }
        }
    }

    /// Serial notification: turn opened.
    pub fn notify_turn_start(&self, ctx: &TurnContext) {
        for ext in &self.list {
            ext.turn_start(ctx);
        }
    }
    pub fn notify_step_start(&self, ctx: &StepContext) {
        for ext in &self.list {
            ext.step_start(ctx);
        }
    }
    pub fn notify_step_end(&self, ctx: &StepContext, reason: Option<&str>) {
        for ext in &self.list {
            ext.step_end(ctx, reason);
        }
    }
    pub fn notify_turn_end(&self, ctx: &TurnContext, reason: &TurnEndReason) {
        for ext in &self.list {
            ext.turn_end(ctx, reason);
        }
    }
    /// Serial hook `agent/turn-stopping`.
    pub fn run_turn_stopping(&self, input: &TurnStoppingInput) {
        for ext in &self.list {
            ext.turn_stopping(input);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_log::{MemoryCheckpointStore, MemoryLoopLog};

    fn machine() -> (TurnMachine, MemoryLoopLog, MemoryCheckpointStore) {
        let log = MemoryLoopLog::new();
        let cps = MemoryCheckpointStore::new();
        let m = TurnMachine::new(
            "s1",
            Arc::new(log.clone()),
            Arc::new(cps.clone()),
        );
        (m, log, cps)
    }

    #[test]
    fn turn_step_lifecycle_emits_the_expected_durable_sequence() {
        let (mut m, log, cps) = machine();
        assert_eq!(m.start_turn().unwrap(), 1);
        assert_eq!(m.phase(), LoopPhase::PreStep);
        assert_eq!(m.begin_step().unwrap(), (1, 1));
        m.begin_streaming().unwrap();
        m.begin_tool_batch().unwrap();
        m.end_tool_batch().unwrap();
        m.begin_streaming().unwrap(); // another attempt after the batch
        m.end_step(Some("completed")).unwrap();
        m.enter_turn_stopping().unwrap();
        m.end_turn(TurnEndReason::Completed).unwrap();
        assert_eq!(m.phase(), LoopPhase::Idle);
        let kinds: Vec<&str> = log
            .snapshot()
            .iter()
            .filter(|r| !matches!(r, LoopRecord::TurnPhase { .. }))
            .map(|r| r.kind())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "turn/start",
                "step/start",
                "step/end",
                "turn/end"
            ]
        );
        let cp = cps.load().unwrap();
        assert_eq!((cp.turn, cp.step, cp.phase.as_str()), (1, 1, "idle"));
    }

    #[test]
    fn illegal_transitions_are_rejected_without_changing_state() {
        let (mut m, log, _) = machine();
        assert!(m.begin_step().is_err());
        assert!(m.end_turn(TurnEndReason::Completed).is_err());
        m.start_turn().unwrap();
        assert_eq!(m.phase(), LoopPhase::PreStep);
        assert!(m.start_turn().is_err());
        assert!(m.begin_streaming().is_err());
        assert!(m.end_step(None).is_err());
        // The state stayed at PreStep; a valid next transition works.
        assert_eq!(m.begin_step().unwrap(), (1, 1));
        assert!(m.begin_step().is_err());
        assert!(m.start_turn().is_err());
        assert!(m.enter_turn_stopping().is_err(), "stopping is only reachable from PreStep");
        // A rejected pre-step still closes the durable turn without a step.
        m.end_turn(TurnEndReason::Blocked {
            reason: "hook veto".into(),
        })
        .unwrap();
        assert!(log
            .snapshot()
            .iter()
            .any(|r| matches!(r, LoopRecord::TurnEnd { reason: TurnEndReason::Blocked { .. }, .. })));
    }

    #[test]
    fn resume_restores_turn_and_step_counters_and_starts_idle() {
        let (mut m, log, cps) = machine();
        m.start_turn().unwrap();
        m.begin_step().unwrap();
        let store = Arc::new(cps.clone());
        let resumed = TurnMachine::resume("s1", Arc::new(log.clone()), store);
        assert_eq!(resumed.turn(), 1);
        assert_eq!(resumed.step(), 1);
        assert_eq!(resumed.phase(), LoopPhase::Idle);
    }

    struct Recorder(Arc<std::sync::Mutex<Vec<String>>>);
    impl LoopExtension for Recorder {
        fn name(&self) -> &str {
            "recorder"
        }
        fn turn_start(&self, ctx: &TurnContext) {
            self.0.lock().unwrap().push(format!("turn_start:{}", ctx.turn));
        }
        fn step_start(&self, ctx: &StepContext) {
            self.0.lock().unwrap().push(format!("step_start:{}.{}", ctx.turn, ctx.step));
        }
        fn pre_step(&self, mut input: PreStepInput, next: PreStepNext<'_>) -> PreStepDecision {
            self.0.lock().unwrap().push("pre_step".into());
            input.messages.push("rewritten".into());
            next(input)
        }
        fn request(&self, mut input: RequestControls, next: RequestNext<'_>) -> RequestControls {
            self.0.lock().unwrap().push("request".into());
            input.temperature = Some(0.25);
            next(input)
        }
        fn turn_stopping(&self, input: &TurnStoppingInput) {
            self.0
                .lock()
                .unwrap()
                .push(format!("turn_stopping:{}", input.turn));
            input.inject("late context");
        }
        fn request_error(
            &self,
            _input: &RequestErrorInput,
            _next: RequestErrorNext<'_>,
        ) -> RequestErrorAction {
            self.0.lock().unwrap().push("short_circuit".into());
            RequestErrorAction::Retry
        }
    }

    struct Veto;
    impl LoopExtension for Veto {
        fn name(&self) -> &str {
            "veto"
        }
        fn pre_step(&self, _input: PreStepInput, _next: PreStepNext<'_>) -> PreStepDecision {
            PreStepDecision::reject("blocked by policy")
        }
    }

    #[test]
    fn waterfall_runs_in_order_and_can_rewrite_or_short_circuit() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let exts = LoopExtensions::new().with(Arc::new(Recorder(seen.clone())));
        let decision = exts.run_pre_step(
            PreStepInput {
                turn: 1,
                step: 1,
                messages: vec!["user".into()],
            },
            &mut |input| PreStepDecision::enter(input.messages),
        );
        match decision {
            PreStepDecision::Enter { messages, .. } => {
                assert_eq!(messages, vec!["user".to_string(), "rewritten".to_string()]);
            }
            other => panic!("unexpected decision: {other:?}"),
        }
        let controls = exts.run_request(
            RequestControls {
                provider: "p".into(),
                model: "m".into(),
                ..Default::default()
            },
            &mut |c| c,
        );
        assert_eq!(controls.temperature, Some(0.25));

        // A veto short-circuits the chain: Recorder.pre_step is never called.
        let seen2 = Arc::new(std::sync::Mutex::new(Vec::new()));
        let vetoed = LoopExtensions::new()
            .with(Arc::new(Veto))
            .with(Arc::new(Recorder(seen2.clone())));
        let d = vetoed.run_pre_step(
            PreStepInput {
                turn: 1,
                step: 1,
                messages: vec!["user".into()],
            },
            &mut |i| PreStepDecision::enter(i.messages),
        );
        assert_eq!(d, PreStepDecision::reject("blocked by policy"));
        assert!(!seen2.lock().unwrap().contains(&"pre_step".to_string()));

        // request-error waterfall: a listener returning without next wins.
        let err = RequestErrorInput {
            turn: 1,
            step: 1,
            provider: "p".into(),
            policy_key: "k".into(),
            policy: crate::llm_retry::RetryPolicy::default(),
            failure: crate::llm_retry::LlmFailure::from_message("HTTP 429 rate limit"),
            retry: 1,
            retry_id: "rid".into(),
        };
        let action = exts.run_request_error(&err, &mut |_| RequestErrorAction::Terminal);
        assert_eq!(action, RequestErrorAction::Retry);
        assert_eq!(seen.lock().unwrap().last().unwrap(), "short_circuit");

        // turn-stopping is serial and can inject into the next-step queue.
        let injected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = injected.clone();
        let input = TurnStoppingInput::new(1, "s1").with_injector(Arc::new(move |t| {
            sink.lock().unwrap().push(t);
        }));
        exts.run_turn_stopping(&input);
        assert_eq!(injected.lock().unwrap().as_slice(), &["late context".to_string()]);
    }

    #[test]
    fn notification_hooks_fire_in_registration_order() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let exts = LoopExtensions::new().with(Arc::new(Recorder(seen.clone())));
        exts.notify_turn_start(&TurnContext {
            turn: 1,
            session_id: "s".into(),
        });
        exts.notify_step_start(&StepContext {
            turn: 1,
            step: 1,
            session_id: "s".into(),
        });
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["turn_start:1".to_string(), "step_start:1.1".to_string()]
        );
    }
}
