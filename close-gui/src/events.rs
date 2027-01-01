//! AgentEvent protocol — JSON-serializable events broadcast to the Web GUI via SSE.
//!
//! Every event is a tagged enum so the frontend can switch on `event.type`
//! (snake_case). Sensitive data (API keys, authorization headers) MUST never be
//! placed into these events.

use serde::{Deserialize, Serialize};

/// The maximum length of a tool output that will be forwarded to clients.
pub const TOOL_OUTPUT_MAX_CHARS: usize = 2000;

/// File-change entry serialized into `ToolFileChanges` (P8 task 6).
#[derive(Clone, Debug, Serialize)]
pub struct FileChangeDto {
    pub path: String,
    pub kind: String, // "created" | "modified" | "deleted"
    /// Path of the backup copy (original content) used for diff preview (P9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    /// P13 task 6: byte size for the "N tok" read/write count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// v3.0.3 B-01: lines added/removed, measured from the journal backup and
    /// the file on disk. `None` = not measured; `diff_note` says why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<usize>,
    /// v3.0.3 B-01: true when the call CREATED the file ("new file").
    #[serde(default)]
    pub new_file: bool,
    /// v3.0.3 B-01: why the counts are absent, shown in the expanded pane.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff_note: String,
}

/// Truncate a tool output to `TOOL_OUTPUT_MAX_CHARS`, appending a marker when cut.
pub fn truncate_output(s: &str) -> String {
    // v3.0.6 (I-28): compare CHARACTERS, not bytes. The old check used len()
    // (bytes) and the slice used chars(), so Chinese output between 667 and 2000
    // characters passed the byte test, was cut to its full length — and still
    // got "[output truncated, original_length=700]" appended (700 < 2000, a
    // self-contradicting line shown to the user in the tool card).
    if s.chars().count() <= TOOL_OUTPUT_MAX_CHARS {
        return s.to_string();
    }
    let head: String = s.chars().take(TOOL_OUTPUT_MAX_CHARS).collect();
    format!(
        "{head}[output truncated, original_length={}]",
        s.chars().count()
    )
}

/// One image a tool wants the user to SEE (v1.0.80).
///
/// The renderer must never depend on parsing image bytes out of `output`:
/// `truncate_output` clips at 2000 chars, so a base64 payload lost its closing
/// marker and no image ever rendered. Tools now report the file path, the UI
/// loads it through `/api/asset`, and `caption`/`width` carry the layout hint.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ImageRef {
    /// Absolute path to the image on disk.
    pub path: String,
    /// Alt text / caption (may be empty).
    pub caption: String,
    /// Requested display width in CSS pixels, if the tool specified one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
}

/// Unified agent event streamed to the browser.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// v1.1.22: the advisor (second model) reviewed this turn. Mirrors
    /// close-core's LoopEvent; the bridge below is what makes the chip real.
    AdvisorConsulted {
        task_id: Option<String>,
        model: String,
        verdict: String,
        trigger: String,
        latency_ms: u64,
        calls: u64,
        failures: u64,
        advice: String,
    },
    /// v3.0.5 (B-16): the advisor did NOT take part in this turn, and this is
    /// why. The old code turned every reason into a silent None, so a turn
    /// that was supposed to be reviewed looked reviewed when it was not. The
    /// important case is "the advisor points at the worker's own model": the
    /// user is told "advisor = executor, skipped" instead of a fake self-review
    /// running behind their back.
    AdvisorSkipped {
        task_id: Option<String>,
        /// Stable code: same_as_worker | same_model_as_worker |
        /// profile_missing | provider_failed | not_configured.
        reason: String,
        /// The model the worker runs.
        worker_model: String,
        /// The model the advisor would have used.
        advisor_model: String,
    },
    StatusChanged {
        status: String,
        task_id: Option<String>,
    },
    /// P-fix: the SSE subscriber lagged and missed deltas. The frontend reloads
    /// persisted history to recover the dropped text instead of leaving holes.
    ResyncNeeded {
        task_id: Option<String>,
    },
    /// v4.0.2: a persisted history row was appended to ONE conversation from
    /// outside its own turn (the Close fold card a finished worker writes into
    /// its orchestrator's transcript). Scoped to that conversation so a client
    /// viewing any other chat never reloads (and never flashes) its transcript
    /// because some background worker finished.
    SessionResyncNeeded {
        session_id: String,
    },
    /// v4.0.2: the Close rail's read model changed without a conversation turn
    /// (a worker entered needs_you, a review started or finished, the brief
    /// grew). Tells only the owning Close conversation to re-read its item.
    CloseStateChanged {
        session_id: String,
    },
    AssistantDelta {
        task_id: String,
        text: String,
    },
    /// Chain-of-thought / reasoning delta (P10 task 7). The frontend renders it
    /// as an italic thinking line, collapsed once real content arrives.
    Reflection {
        task_id: String,
        text: String,
    },
    /// v5.0.0: model-authored narration — a `[SAY] <sentence>` control line
    /// the framework extracted from the answer. It is shown beside the chat
    /// (near the related tool card when `call_id` is set, otherwise on the
    /// current/last assistant bubble). Never a tool result.
    ///
    /// Wire shape is fixed: `{"type":"narration","task_id":<string|null>,
    /// "call_id":<string|null>,"text":"..."}` — field order `task_id`,
    /// `call_id`, `text`; both ids serialize as `null` when absent.
    Narration {
        task_id: Option<String>,
        call_id: Option<String>,
        text: String,
    },
    AssistantDone {
        task_id: String,
    },
    /// v1.0.73: provider-reported token accounting for the turn, emitted just
    /// before `AssistantDone`. The UI shows an estimated tokens/second while
    /// the model streams; this replaces the estimate with the real count.
    TurnStats {
        task_id: String,
        /// v1.0.75: cumulative output tokens of the whole turn — reasoning,
        /// visible text and tool-call arguments of every request, summed.
        /// It used to carry the LAST request's count only, so a turn that
        /// made five requests reported one fifth of what it produced.
        completion_tokens: u64,
        /// v1.0.75: cumulative time spent inside model requests. Tool
        /// execution is excluded, so tokens/second measures model output
        /// speed instead of being diluted by long-running tools.
        generation_ms: u64,
        /// v1.0.75: how many model requests the turn made.
        calls: u64,
        /// v1.1.22: the composer footer's other three numbers. `prompt_tokens`
        /// is the turn's total input; `cache_read_tokens` / `prompt_tokens` is
        /// the hit rate. `ttft_ms` is the FIRST request's first token, 0 when
        /// the provider never streamed.
        prompt_tokens: u64,
        ttft_ms: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
    },
    PlanGenerated {
        task_id: String,
        plan: serde_json::Value,
    },
    /// A plan step was reported done by the model (P8.5). The `[STEP_DONE:n]`
    /// marker is stripped from the visible text; this event drives the pinned
    /// progress card's status lights.
    PlanStepDone {
        task_id: String,
        step: u32,
    },
    ToolCallStarted {
        task_id: String,
        tool_call_id: String,
        name: String,
        args: serde_json::Value,
    },
    /// v1.0.132: the model has STARTED writing a tool call's arguments. A UI
    /// hint only — it is never persisted, and the authoritative card still
    /// comes from `ToolCallStarted`. `args_bytes` is the size of the raw JSON
    /// generated so far; the partial document is never exposed.
    ToolCallPreparing {
        task_id: String,
        index: usize,
        name: String,
        args_bytes: usize,
    },
    ToolCallProgress {
        task_id: String,
        tool_call_id: String,
        output_delta: String,
    },
    /// v1.0.126: a high-risk call is PARKED and a card is available. A HINT
    /// only: the card's data source is the persisted tool row (`awaiting_approval`
    /// + `approval`), so a dropped event cannot change the decision.
    ApprovalRequested {
        task_id: String,
        tool_call_id: String,
        approval_id: String,
        tool: String,
        args_summary: String,
        #[serde(default)]
        args_json: String,
        preview: serde_json::Value,
        risk_class: Option<String>,
        /// Unix seconds.
        expires_at: u64,
        expires_at_iso: String,
    },
    ToolCallFinished {
        task_id: String,
        tool_call_id: String,
        name: String,
        status: String, // "ok" | "error" | "cancelled"
        output: Option<String>,
        error: Option<String>,
        duration_ms: Option<u64>,
        /// Images produced by this call, for the chat card and the ops drawer.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
        /// v3.0.6 (I-54): the exit code the tool result reported, parsed from
        /// core's own "exit_code=N" line. The frontend already rendered
        /// `evt.exit_code` and this event never carried it, so the expanded
        /// panel's first line and the "✗ exit code N" failure row could never
        /// appear — a key that only existed on one side.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    /// File changes caused by a tool call (P8 task 6 — causality arrows).
    ToolFileChanges {
        task_id: String,
        tool_call_id: String,
        name: String,
        changes: Vec<FileChangeDto>,
    },
    /// v1.0.107: the model asked the embedded workspace to do something
    /// (`workspace_open` / `workspace_act` / `workspace_read`). The UI executes
    /// it and answers on `POST /api/workspace/result`; the tool blocks on that
    /// answer. `request` mirrors `close_core::workspace::WorkspaceCall`.
    WorkspaceRequest {
        task_id: Option<String>,
        request_id: String,
        request: serde_json::Value,
    },
    /// P16: the model asked the user a question (via ask_user). The UI shows an
    /// RLQ floating card; the answer is POSTed to /api/ask.
    AskRequested {
        task_id: String,
        ask_id: String,
        question: String,
        #[serde(default)]
        options: Vec<String>,
    },
    /// A sub-agent finished and wrote a full report file (P12 task 3). Rendered
    /// as an artifact card with an [open] drawer preview.
    SubAgentReport {
        task_id: String,
        report_path: String,
        title: String,
    },
    /// A process timed out and is now hanging (NOT killed) (P12 task 4).
    ProcessHanging {
        task_id: String,
        tool: String,
        call_id: String,
        elapsed_s: u64,
    },
    /// An escalation decision (extend/kill/pivot) was applied to hanging
    /// processes (P12 task 4).
    ProcessResolved {
        task_id: String,
        decision: String,
    },
    /// P14 task 4: model/tool silent >180s — task marked stuck (not killed).
    Stuck {
        task_id: String,
        message: String,
    },
    /// v1.0.123: a background job reached a terminal state. Carries METADATA
    /// only — never the job's output. The UI refreshes the jobs panel from it;
    /// the model reads the body with `bg_read`.
    BgJobFinished {
        job_id: String,
        session_id: String,
        kind: String,
        tool: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        elapsed_ms: u64,
        bytes_total: u64,
        summary: String,
    },
    /// P21 task 1: a Plan-mode design document was written (handoff to Do).
    PlanComplete {
        task_id: String,
        path: String,
    },
    Cancelled {
        task_id: String,
    },
    /// v5.3.1: a session's Cruise Mode flag changed (REST toggle, a stop
    /// gesture, or a guardrail switching it off). Every window syncs its
    /// Cruise control from this event.
    CruiseStateChanged {
        session_id: String,
        enabled: bool,
        /// v5.3.1: the phase after the change: "off" | "on" | "paused".
        /// ("cruising" travels on CruiseContinued.)
        #[serde(default)]
        phase: String,
        /// Why the chain paused or switched off (English ASCII sentence).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// v5.3.1: stable machine-readable code for the change. Core wire
        /// names: "completed", "awaiting_user", "blocked", "cancelled",
        /// "failed", "max_continuations", "no_progress", "token_budget",
        /// "time_limit", "interrupted". GUI environment codes:
        /// "worker_unavailable", "busy", "turned_off", "new_task".
        /// Lets the UI pick a localizable line instead of echoing prose.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason_code: Option<String>,
        /// v5.3.1: rounds of the chain when the change happened.
        #[serde(default)]
        round: u32,
        /// v5.3.1: guard usage carried by the event so a window that missed
        /// the REST read still shows progress.
        #[serde(default)]
        tokens_used: u64,
        #[serde(default)]
        elapsed_secs: u64,
    },
    /// v5.3.1: Cruise Mode started another automatic round for this session.
    CruiseContinued {
        session_id: String,
        task_id: String,
        round: u32,
        /// v5.3.1: current guardrail ceiling (0 = no fixed round limit).
        #[serde(default)]
        max_rounds: u32,
        /// v5.3.1: prompt + completion tokens used so far in this chain.
        #[serde(default)]
        tokens_used: u64,
        /// v5.3.1: wall-clock seconds spent in the chain so far.
        #[serde(default)]
        elapsed_secs: u64,
    },
    /// v5.3.1: the current Cruise chain ended because the model finished the
    /// task (no open work left). Cruise stays on as a session mode, but no
    /// round is running - the UI must not keep showing the chain as live.
    CruiseCompleted {
        session_id: String,
        round: u32,
        /// v5.3.1: one English sentence explaining the completion.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// v5.3.1: core wire stop reason ("completed").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
        /// v5.3.1: guard usage of the finished chain.
        #[serde(default)]
        tokens_used: u64,
        #[serde(default)]
        elapsed_secs: u64,
    },
    /// Post-task audit summary (task 6). Emitted when a task completes and the
    /// agent made file changes. In `full` autonomy mode this is the ONLY
    /// post-hoc report (no pre-execution prompts for non-blocked ops).
    AuditSummary {
        task_id: String,
        created: usize,
        modified: usize,
        trashed: usize,
        unprotected: Vec<String>,
        undo_available: bool,
    },
    /// A call was refused before running (close-data protection, doom loop).
    ///
    /// v1.0.125: the `blocked_id` / `rule_id` / `overridable` fields are gone
    /// together with `POST /api/override`. There is nothing left to override:
    /// the refusal is final, and the reason is already in the transcript as the
    /// tool result. `reason == "doom_loop"` is the one case the UI special-cases.
    Blocked {
        task_id: Option<String>,
        tool: String,
        args_summary: String,
        reason: String,
    },
    Error {
        task_id: Option<String>,
        message: String,
    },
    /// P25 task 4: a user message arrived while the agent was already running —
    /// it was queued and will be injected into the next turn as a steer. The
    /// frontend shows a "queued" chip on the user bubble.
    SteerQueued {
        task_id: String,
        text: String,
    },
    /// A safety allowlist entry was added (P8 task 2). Lets the Safety tab refresh.
    AllowlistChanged {
        rule: String,
    },
    /// P10 task 6: task-end reminder that the work looks reusable and the model
    /// could save it via self_evolve (fired at most once per task).
    SelfEvolveHint {
        task_id: String,
        hint: String,
    },
    /// v3.0 P2: the model opened a fresh context window. The UI switches to
    /// the new conversation, which starts with the handoff note.
    NewContextWindow {
        session_id: String,
        from_session: String,
        title: String,
    },
    /// v3.2: the present tool declared final deliverables for the user.
    DeliverablesPresented {
        session_id: String,
        turn: u64,
        call_id: String,
        files: Vec<close_core::deliverables::DeliverableFile>,
    },
    /// P11 task 3: a session's auto-generated title was set.
    SessionTitleChanged {
        session_id: String,
        title: String,
    },
    /// P35: a session's category was set (auto or manual).
    SessionCategoryChanged {
        session_id: String,
        category: String,
    },
    /// P11 task 7: a self_evolve attempt result (for the toolbox "evolution log").
    EvolveLog {
        status: String, // "ok" | "error"
        message: String,
    },
    /// P36: model turn retry attempt — sent on each retry so UI can show
    /// "retrying (X/Y)..." instead of stuck "hanging" state.
    ModelRetryAttempt {
        task_id: String,
        attempt: u32,
        max_attempts: u32,
    },
    /// P36: model turn retry succeeded after transient failures.
    ModelRetrySucceeded {
        task_id: String,
        attempt: u32,
    },
    /// v1.0.2: a model stream was interrupted and is about to restart/degrade.
    /// The UI must clear the current in-flight assistant bubble before more
    /// text arrives, so a degraded full reply does not duplicate partial tokens.
    StreamReset {
        task_id: String,
    },
    // ---- v1.1.0 (P0-3 / P0-4): loop-level events -------------------------
    // These three are produced by close-core's agent loop (see
    // `Agent::with_event_sink`) and their wire shape is a fixed contract with
    // the frontend, so they are mirrored field-for-field here. Do not rename
    // fields without updating close-gui/web/app.js and v110_outcome_ui.rs.
    /// Budget pressure for the running turn. `pressure` is
    /// `warn` | `compact` | `reset`.
    ContextPressure {
        /// v3.0.6 (I-11): the turn this pressure belongs to. The core event has
        /// no identity; the transport stamps the forwarding turn's id, so the
        /// browser's per-conversation filter can place the row.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        pressure: String,
        used: u64,
        window: u64,
    },
    /// A compaction actually happened (a summary replaced older turns).
    ///
    /// v3.0 R11-B3: a turn may compact more than once now, so the row has to
    /// say WHICH round it was and how much it reclaimed. The three numeric
    /// fields default to 0 for an older core, and a 0 step renders exactly like
    /// the old row - a new field must not change an old event.
    ContextCompacted {
        /// v3.0.6 (I-11): see `ContextPressure::task_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        #[serde(default)]
        step: u64,
        #[serde(default)]
        tokens_before: u64,
        #[serde(default)]
        tokens_after: u64,
        kept: u64,
        summarized: u64,
        dropped: u64,
        reason: String,
    },
    /// How the turn ended, with the evidence the harness actually observed.
    TurnOutcome {
        /// v3.0.6 (I-11): see `ContextPressure::task_id`. This is the one loop
        /// event that states how the turn ended; stamping another conversation's
        /// id on it put "this turn failed" in the wrong transcript.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        terminal: String,
        downgrade_reason: Option<String>,
        evidence: EvidenceDto,
        /// v3.0 R3-B: present only when terminal is failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
        /// v3.0.3 F3: the turn ceiling that was hit (seconds), on a timeout.
        /// The closing hint names it in minutes; it must reach the browser.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_secs: Option<u64>,
    },
    /// v3.0.3 F5.2: the turn is still alive (elapsed / steps / current tool).
    ///
    /// Forwarded, never rendered: its job is to make a long turn visible in the
    /// event stream, and in the log file, when there is no other signal.
    TurnHeartbeat {
        task_id: Option<String>,
        elapsed_secs: u64,
        steps: u64,
        tool: String,
    },
    /// v3.0.6: the approval judge missed its deadline and the deterministic
    /// table decided the call.
    ///
    /// A timeout used to be folded into a `high` verdict, so the user saw a card
    /// and could not tell a model judgement from a table decision. `decision`
    /// is "allow" | "high"; `category` names the table row ("dev_command",
    /// "read_only", "cheap_low", "unclassified").
    JudgeFallback {
        task_id: Option<String>,
        tool: String,
        decision: String,
        category: String,
        /// The deadline that was missed, in milliseconds.
        timeout_ms: u64,
    },
    /// v3.2 (agent loop parity): the turn/step state machine moved.
    LoopState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        turn: u64,
        step: u64,
        phase: String,
        queued_turn: usize,
        queued_step: usize,
    },
    /// v3.2: a model-request retry was scheduled before its backoff wait.
    RetryScheduled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        retry_id: String,
        turn: u64,
        step: u64,
        provider: String,
        mode: String,
        retry: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        delay_ms: u64,
        code: String,
        message: String,
    },
    /// v3.2: the retry wait finished and the next attempt is starting.
    RetryStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        retry_id: String,
        turn: u64,
        step: u64,
        retry: u32,
    },
    /// v3.0 R9-H3-2: the app did housekeeping and says what it did.
    ///
    /// Not a turn event: it has no task id, it belongs to the window, and it
    /// exists so a cleanup can never be silent. The message is the sentence
    /// the log also carries ("2.4 GB → 1.8 GB, deleted 37 items: …").
    Maintenance {
        /// What kind of housekeeping: "storage" today.
        kind: String,
        message: String,
    },
}

/// Files the harness observed being written during a turn.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidenceFileDto {
    pub path: String,
    pub added: u32,
    pub removed: u32,
}

/// Commands the harness observed running during a turn.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidenceCommandDto {
    pub command: String,
    pub exit_code: i32,
    pub skipped: bool,
}

/// Evidence attached to a `TurnOutcome`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct EvidenceDto {
    pub files: Vec<EvidenceFileDto>,
    pub commands: Vec<EvidenceCommandDto>,
    pub notes: Vec<String>,
}

impl AgentEvent {
    /// Map one close-core loop event (raw JSON from `Agent::with_event_sink`)
    /// onto the SSE enum. Unknown types and malformed payloads return `None`:
    /// a new core event must never break an older GUI.
    pub fn from_core_loop_json(json: &str) -> Option<AgentEvent> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        match v.get("type")?.as_str()? {
            "context_pressure" => Some(AgentEvent::ContextPressure {
                // Filled in at the broadcast boundary by the turning thread
                // (v3.0.6, I-11): the core event has no transport identity.
                task_id: None,
                pressure: v.get("pressure")?.as_str()?.to_string(),
                used: v.get("used")?.as_u64()?,
                window: v.get("window")?.as_u64()?,
            }),
            "context_compacted" => Some(AgentEvent::ContextCompacted {
                task_id: None,
                // v3.0 R11-B3: tolerantly read - an event from a core that
                // predates these fields still renders, it just has no step.
                step: v.get("step").and_then(|x| x.as_u64()).unwrap_or(0),
                tokens_before: v.get("tokens_before").and_then(|x| x.as_u64()).unwrap_or(0),
                tokens_after: v.get("tokens_after").and_then(|x| x.as_u64()).unwrap_or(0),
                kept: v.get("kept")?.as_u64()?,
                summarized: v.get("summarized")?.as_u64()?,
                dropped: v.get("dropped")?.as_u64()?,
                reason: v.get("reason")?.as_str()?.to_string(),
            }),
            // v3.0.6: the judge timed out and the deterministic table decided.
            // `decision`/`category` are required: a line that cannot say WHICH
            // answer the table gave would be worse than no line.
            "judge_fallback" => Some(AgentEvent::JudgeFallback {
                task_id: None,
                tool: v.get("tool")?.as_str()?.to_string(),
                decision: v.get("decision")?.as_str()?.to_string(),
                category: v.get("category")?.as_str()?.to_string(),
                timeout_ms: v.get("timeout_ms").and_then(|x| x.as_u64()).unwrap_or(0),
            }),
            "advisor_consulted" => Some(AgentEvent::AdvisorConsulted {
                // Filled in by broadcast_loop_json from the live snapshot: the
                // core event deliberately carries no transport identity.
                task_id: None,
                model: v.get("model")?.as_str()?.to_string(),
                verdict: v.get("verdict")?.as_str()?.to_string(),
                trigger: v.get("trigger")?.as_str()?.to_string(),
                latency_ms: v.get("latency_ms")?.as_u64()?,
                calls: v.get("calls")?.as_u64()?,
                failures: v.get("failures")?.as_u64()?,
                advice: v.get("advice")?.as_str()?.to_string(),
            }),
            "turn_outcome" => {
                // v3.0.6 (I-29): the verdict is the payload; the evidence is a
                // detail. Requiring every evidence field meant that one missing
                // key (or `evidence: null`) dropped the WHOLE "how this turn
                // ended" record into a debug log line — the same tolerance the
                // neighbouring `context_compacted` already had, applied here.
                let evidence = match v.get("evidence") {
                    // Absent or null: the verdict is still the message.
                    None | Some(serde_json::Value::Null) => EvidenceDto::default(),
                    Some(serde_json::Value::Object(_)) => {
                        serde_json::from_value::<EvidenceDto>(v["evidence"].clone())
                            .unwrap_or_else(|e| {
                                tracing::warn!(error = %e, "turn_outcome: evidence block drifted; keeping the verdict");
                                EvidenceDto::default()
                            })
                    }
                    // A string/array where an object belongs is a broken payload,
                    // not a compatible one: refuse it like the other malformed
                    // events rather than inventing an empty evidence block.
                    Some(_) => return None,
                };
                Some(AgentEvent::TurnOutcome {
                    task_id: None,
                    terminal: v.get("terminal")?.as_str()?.to_string(),
                    downgrade_reason: v
                        .get("downgrade_reason")
                        .and_then(|x| x.as_str())
                        .map(str::to_string),
                    evidence,
                    stage: v.get("stage").and_then(|x| x.as_str()).map(str::to_string),
                    cause: v.get("cause").and_then(|x| x.as_str()).map(str::to_string),
                    limit_secs: v.get("limit_secs").and_then(|x| x.as_u64()),
                })
            }
            "loop_state" => Some(AgentEvent::LoopState {
                task_id: None,
                turn: v.get("turn")?.as_u64()?,
                step: v.get("step")?.as_u64()?,
                phase: v.get("phase")?.as_str()?.to_string(),
                queued_turn: v.get("queued_turn").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
                queued_step: v.get("queued_step").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
            }),
            "retry_scheduled" => Some(AgentEvent::RetryScheduled {
                task_id: None,
                retry_id: v.get("retry_id")?.as_str()?.to_string(),
                turn: v.get("turn")?.as_u64()?,
                step: v.get("step")?.as_u64()?,
                provider: v.get("provider")?.as_str()?.to_string(),
                mode: v.get("mode")?.as_str()?.to_string(),
                retry: v.get("retry")?.as_u64()? as u32,
                max_retries: v.get("max_retries").and_then(|x| x.as_u64()).map(|x| x as u32),
                delay_ms: v.get("delay_ms").and_then(|x| x.as_u64()).unwrap_or(0),
                code: v.get("code").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                message: v.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            }),
            "retry_started" => Some(AgentEvent::RetryStarted {
                task_id: None,
                retry_id: v.get("retry_id")?.as_str()?.to_string(),
                turn: v.get("turn")?.as_u64()?,
                step: v.get("step")?.as_u64()?,
                retry: v.get("retry")?.as_u64()? as u32,
            }),
            // v5.0.0: a narration note forwarded as a raw event-sink frame.
            "narration" => Some(AgentEvent::Narration {
                task_id: v.get("task_id").and_then(|x| x.as_str()).map(str::to_string),
                call_id: v.get("call_id").and_then(|x| x.as_str()).map(str::to_string),
                text: v.get("text")?.as_str()?.to_string(),
            }),
            "turn_heartbeat" => Some(AgentEvent::TurnHeartbeat {
                // Filled in from the live snapshot at the broadcast boundary,
                // like advisor_consulted: the core event has no transport id.
                task_id: None,
                elapsed_secs: v.get("elapsed_secs")?.as_u64()?,
                steps: v.get("steps")?.as_u64()?,
                tool: v
                    .get("tool")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            }),
            _ => None,
        }
    }
}

impl AgentEvent {
    /// Serialize this event to the SSE `data:` line (single-line JSON).
    pub fn to_sse_data(&self) -> String {
        self.to_sse_data_with_session(|_| None)
    }

    /// Add the authoritative task-owner session at the transport boundary.
    /// Event variants keep their original wire shape; clients that understand
    /// `session_id` can reject cross-session events without guessing.
    pub fn to_sse_data_with_session<F>(&self, lookup: F) -> String
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut value = serde_json::to_value(self).unwrap_or_else(|_| {
            serde_json::json!({"type":"error","task_id":null,"message":"event serialization failed"})
        });
        if let Some(object) = value.as_object_mut() {
            let has_session = object
                .get("session_id")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty());
            if !has_session {
                if let Some(task_id) = object
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    if let Some(session_id) = lookup(task_id) {
                        object.insert(
                            "session_id".to_string(),
                            serde_json::Value::String(session_id),
                        );
                    }
                }
            }
        }
        serde_json::to_string(&value).unwrap_or_else(|_| {
            r#"{"type":"error","task_id":null,"message":"event serialization failed"}"#.to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// I-28: the marker must follow the CHARACTER count, not the byte count.
    ///
    /// The old code compared `s.len()` (bytes) but cut with `chars()`, so Chinese
    /// output between 667 and 2000 characters passed the byte test, was not cut
    /// at all — and still got "[output truncated, original_length=700]" appended
    /// (700 < 2000: a self-contradicting line the user sees in the tool card).
    #[test]
    fn cjk_output_inside_the_limit_is_not_labelled_truncated() {
        let cjk = "\u{4e2d}".repeat(TOOL_OUTPUT_MAX_CHARS - 333); // 1667 chars, 5001 bytes
        let out = truncate_output(&cjk);
        assert_eq!(out, cjk, "a CJK string under the LIMIT must come back whole");
        assert!(!out.contains("truncated"), "and must not be labelled truncated: {}", &out[out.len() - 60..]);

        // Over the limit in CHARACTERS: cut, and the reported length is characters.
        let big = "\u{4e2d}".repeat(TOOL_OUTPUT_MAX_CHARS + 500);
        let cut = truncate_output(&big);
        assert!(cut.contains(&format!("original_length={}", TOOL_OUTPUT_MAX_CHARS + 500)));
        assert_eq!(cut.chars().filter(|c| *c == '\u{4e2d}').count(), TOOL_OUTPUT_MAX_CHARS);
    }

    #[test]
    fn event_serializes_to_tagged_json() {
        let evt = AgentEvent::ToolCallStarted {
            task_id: "t1".into(),
            tool_call_id: "c1".into(),
            name: "python_exec".into(),
            args: serde_json::json!({"code": "print(1)"}),
        };
        let json = serde_json::to_value(&evt).unwrap();
        assert_eq!(json["type"], "tool_call_started");
        assert_eq!(json["name"], "python_exec");
        assert_eq!(json["task_id"], "t1");
    }

    #[test]
    fn sse_transport_adds_the_authoritative_session_without_changing_variants() {
        let evt = AgentEvent::ToolCallStarted {
            task_id: "task-A".into(),
            tool_call_id: "call-1".into(),
            name: "read_file".into(),
            args: serde_json::json!({}),
        };
        let raw = evt
            .to_sse_data_with_session(|task| (task == "task-A").then(|| "session-A".to_string()));
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["session_id"], "session-A");
        assert_eq!(json["task_id"], "task-A");
        let unknown = evt.to_sse_data_with_session(|_| None);
        let json: serde_json::Value = serde_json::from_str(&unknown).unwrap();
        assert!(json.get("session_id").is_none());
    }

    #[test]
    fn all_variants_serialize() {
        let events = vec![
            AgentEvent::StatusChanged {
                status: "running".into(),
                task_id: Some("t".into()),
            },
            AgentEvent::AssistantDelta {
                task_id: "t".into(),
                text: "hi".into(),
            },
            AgentEvent::Reflection {
                task_id: "t".into(),
                text: "thinking".into(),
            },
            AgentEvent::AssistantDone {
                task_id: "t".into(),
            },
            AgentEvent::TurnStats {
                task_id: "t".into(),
                completion_tokens: 128,
                generation_ms: 1500,
                calls: 2,
                prompt_tokens: 9_000,
                ttft_ms: 900,
                cache_read_tokens: 8_820,
                cache_creation_tokens: 0,
            },
            AgentEvent::PlanGenerated {
                task_id: "t".into(),
                plan: serde_json::json!({}),
            },
            AgentEvent::PlanStepDone {
                task_id: "t".into(),
                step: 2,
            },
            AgentEvent::ToolCallStarted {
                task_id: "t".into(),
                tool_call_id: "c".into(),
                name: "n".into(),
                args: serde_json::json!({}),
            },
            AgentEvent::ToolCallProgress {
                task_id: "t".into(),
                tool_call_id: "c".into(),
                output_delta: "x".into(),
            },
            AgentEvent::ToolCallFinished {
                task_id: "t".into(),
                tool_call_id: "c".into(),
                name: "n".into(),
                status: "ok".into(),
                output: Some("out".into()),
                error: None,
                duration_ms: Some(12),
                images: vec![],
                exit_code: Some(0),
            },
            AgentEvent::ToolFileChanges {
                task_id: "t".into(),
                tool_call_id: "c".into(),
                name: "write_file".into(),
                changes: vec![FileChangeDto {
                    path: "C:/a.txt".into(),
                    kind: "created".into(),
                    backup_path: None,
                    added: Some(3),
                    removed: Some(0),
                    new_file: true,
                    diff_note: String::new(),
                    size: Some(10),
                }],
            },
            AgentEvent::SubAgentReport {
                task_id: "t".into(),
                report_path: "C:/reports/x.md".into(),
                title: "sub-agent report".into(),
            },
            AgentEvent::ProcessHanging {
                task_id: "t".into(),
                tool: "python_exec".into(),
                call_id: "c".into(),
                elapsed_s: 120,
            },
            AgentEvent::ProcessResolved {
                task_id: "t".into(),
                decision: "kill".into(),
            },
            AgentEvent::Stuck {
                task_id: "t".into(),
                message: "stuck".into(),
            },
            AgentEvent::PlanComplete {
                task_id: "t".into(),
                path: "plans/x.md".into(),
            },
            AgentEvent::Cancelled {
                task_id: "t".into(),
            },
            AgentEvent::AuditSummary {
                task_id: "t".into(),
                created: 1,
                modified: 0,
                trashed: 0,
                unprotected: vec![],
                undo_available: true,
            },
            // v1.0.125: a Blocked event can no longer offer an override, because
            // the override channel does not exist. The serializer must therefore
            // emit none of the old fields.
            AgentEvent::Blocked {
                task_id: Some("t".into()),
                tool: "python_exec".into(),
                args_summary: "open C:\\Windows".into(),
                reason: "close-data protection".into(),
            },
            AgentEvent::Error {
                task_id: Some("t".into()),
                message: "boom".into(),
            },
            AgentEvent::SteerQueued {
                task_id: "t".into(),
                text: "continue".into(),
            },
            AgentEvent::AllowlistChanged {
                rule: "exfiltration".into(),
            },
            AgentEvent::SelfEvolveHint {
                task_id: "t".into(),
                hint: "reusable".into(),
            },
            AgentEvent::SessionTitleChanged {
                session_id: "s".into(),
                title: "title".into(),
            },
            AgentEvent::NewContextWindow {
                session_id: "s2".into(),
                from_session: "s1".into(),
                title: "fresh".into(),
            },
        ];
        for evt in &events {
            let json = serde_json::to_value(evt).unwrap();
            assert!(json.get("type").is_some(), "missing type tag for {evt:?}");
            assert!(
                !evt.to_sse_data().contains('\n'),
                "SSE data must be single-line"
            );
        }
    }

    #[test]
    fn blocked_event_no_longer_offers_an_override() {
        // v1.0.125: the override channel is deleted, so the wire must not carry
        // any field the UI could turn into [Allow once]/[Always allow] buttons.
        let json = serde_json::to_value(AgentEvent::Blocked {
            task_id: Some("t".into()),
            tool: "delete_file".into(),
            args_summary: "{}".into(),
            reason: "close-data protection".into(),
        })
        .unwrap();
        for dead in ["blocked_id", "rule_id", "overridable"] {
            assert!(
                json.get(dead).is_none(),
                "the deleted override channel must not resurface on the wire ({dead})"
            );
        }
    }

    #[test]
    fn turn_stats_wire_shape_matches_the_ui() {
        // v1.0.75: the browser reads these three names literally. Renaming one
        // on the Rust side silently stops the figure from settling, and the old
        // `duration_ms` must NOT come back — it was whole-turn wall clock,
        // which is NOT the tokens/second denominator.
        let evt = AgentEvent::TurnStats {
            task_id: "t".into(),
            completion_tokens: 4_200,
            generation_ms: 30_000,
            calls: 5,
            prompt_tokens: 10_000,
            ttft_ms: 900,
            cache_read_tokens: 9_800,
            cache_creation_tokens: 0,
        };
        let json = serde_json::to_value(&evt).unwrap();
        assert_eq!(json["completion_tokens"], 4_200);
        assert_eq!(json["generation_ms"], 30_000);
        assert_eq!(json["calls"], 5);
        assert_eq!(json["prompt_tokens"], 10_000);
        assert_eq!(json["ttft_ms"], 900);
        assert_eq!(json["cache_read_tokens"], 9_800);
        assert!(json.get("duration_ms").is_none(), "duration_ms is gone");
        // 4200 tokens over 30s must read as 140 tok/s in the UI.
        let rate = json["completion_tokens"].as_u64().unwrap() as f64
            / (json["generation_ms"].as_u64().unwrap() as f64 / 1000.0);
        assert!((rate - 140.0).abs() < 0.01, "rate = {rate}");
    }

    #[test]
    fn truncate_output_short_is_unchanged() {
        assert_eq!(truncate_output("short"), "short");
    }

    #[test]
    fn truncate_output_long_appends_marker() {
        let long = "x".repeat(5000);
        let out = truncate_output(&long);
        assert!(out.contains("[output truncated, original_length=5000]"));
        assert!(out.len() < 5000);
    }
}

#[cfg(test)]
mod v122_bridge_tests {
    use super::*;

    /// The advisor chip was dead in the first review round: the core event
    /// existed but this bridge had no arm for it. Pin the mapping.
    #[test]
    fn advisor_loop_event_maps_to_the_sse_variant() {
        let json = "{\"type\":\"advisor_consulted\",\"model\":\"m\",\"verdict\":\"caution\",\"trigger\":\"plan_check\",\"latency_ms\":12,\"calls\":1,\"failures\":0,\"advice\":\"hi\"}";
        match AgentEvent::from_core_loop_json(json) {
            Some(AgentEvent::AdvisorConsulted { model, verdict, advice, task_id, .. }) => {
                assert_eq!(model, "m");
                assert_eq!(verdict, "caution");
                assert_eq!(advice, "hi");
                assert!(task_id.is_none(), "the bridge fills the task id from the snapshot");
            }
            other => panic!("wrong mapping: {other:?}"),
        }
    }
}

