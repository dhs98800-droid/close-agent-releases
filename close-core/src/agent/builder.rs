use super::*;

impl Agent {
    pub fn new(
        providers: Arc<ProviderRegistry>,
        tools: Arc<RwLock<ToolRegistry>>,
        config: AgentConfig,
    ) -> Self {
        // Auto-upgrade the system prompt with autonomy level + system-dir
        // warnings when the caller didn't supply a custom prompt (task 7).
        // v1.0.117 (M4): the directory every child process is confined to.
        // Set here because `Agent::new` is the one place that sees the session
        // cwd; the tools read it through `sandbox::Policy::current()`.
        crate::sandbox::set_workspace(&config.cwd);
        // v5.2.0: prompt_mode decides the charter family. An Atelier role with
        // an untouched sentinel expands to Set B core + its own card, never
        // to Set A; a caller-supplied system_prompt is always respected.
        let system_prompt = if config.system_prompt == DEFAULT_SYSTEM_PROMPT {
            match config.prompt_mode {
                crate::atelier_prompts::PromptMode::Normal => {
                    build_system_prompt_for_wire(config.autonomy_level, &config.cwd, &config.wire_api)
                }
                crate::atelier_prompts::PromptMode::Atelier(role) => {
                    crate::atelier_prompts::build_atelier_system_prompt(role, &config.cwd)
                }
            }
        } else {
            config.system_prompt.clone()
        };
        // v3.0.6: the schema set may be SHARED with the session, so a tool whose
        // schema was discovered on an earlier turn is still on the wire for this
        // one. The GUI builds a fresh Agent per turn, so without this the manual's
        // "a looked-up schema stays loaded for the rest of the task" was only true
        // within a single turn.
        let loaded_tools = config
            .loaded_tools
            .clone()
            .unwrap_or_else(|| Arc::new(RwLock::new(std::collections::HashSet::new())));
        let config = AgentConfig {
            system_prompt,
            ..config
        };
        let cwd_for_hooks = config.cwd.clone();
        // v3.2 (agent loop parity): the durable log / checkpoint / inbox seam.
        // Production callers set session_id (GUI/CLI) and get a per-session
        // JSONL log + JSON checkpoint under the app data dir. Tests with no
        // session_id get a no-op log unless they inject a Memory sink.
        let session_key = if !config.session_id.is_empty() {
            config.session_id.clone()
        } else {
            String::new()
        };
        let durable = !session_key.is_empty() && config.journal_enabled;
        let loop_log: Arc<dyn crate::loop_log::LoopLogSink> = match &config.loop_log_sink {
            Some(s) => s.0.clone(),
            None if durable => Arc::new(crate::loop_log::JsonlLoopLog::for_session(&session_key)),
            None => Arc::new(crate::loop_log::NoopLoopLog),
        };
        let loop_checkpoints: Arc<dyn crate::loop_log::CheckpointStore> =
            match &config.loop_checkpoint_store {
                Some(s) => s.0.clone(),
                None if durable => Arc::new(crate::loop_log::FileCheckpointStore::for_session(
                    &session_key,
                )),
                None => Arc::new(crate::loop_log::NoopCheckpointStore),
            };
        let inbox: Arc<crate::inbox::AgentInbox> = match &config.inbox {
            Some(i) => i.0.clone(),
            None => Arc::new(crate::inbox::AgentInbox::new(loop_log.clone())),
        };
        // v4.0.0 (P2-6): every inbox mutation is projected into the loop
        // checkpoint so queued followup/steer input survives a crash.
        let inbox_session = if !config.session_id.is_empty() {
            config.session_id.clone()
        } else {
            config.task_id.clone()
        };
        if !inbox_session.is_empty() {
            inbox.attach_persistence(loop_checkpoints.clone(), inbox_session);
        }
        Self {
            providers,
            tools,
            config,
            last_turn_transcript: parking_lot::Mutex::new(None),
            on_tool_start: None,
            on_before_request: None,
            on_before_tool: None,
            on_tool: None,
            on_tool_progress: None,
            on_tool_file_changes: None,
            on_text_delta: None,
            on_reflection: None,
            on_tool_preparing: None,
            on_blocked: None,
            on_subagent_report: None,
            on_ask: None,
            on_steer_poll: None,
            on_model_retry: None,
            on_stream_reset: None,
            on_event: None,
            advisor: None,
            // build the engine BEFORE `config` moves into the struct
            hooks: Arc::new(crate::hooks::HookEngine::load(std::path::Path::new(
                &cwd_for_hooks,
            ))),
            hook_runtime: None,
            cancel_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            approval_router: None,
            loaded_tools,
            model_checkpoint: Arc::new(parking_lot::Mutex::new(None)),
            // v1.0.104 (audit C-04): a fresh identity namespace per agent
            // instance (one agent == one task).
            call_nonce: uuid::Uuid::new_v4().to_string()[..8].to_string(),
            window_state: parking_lot::RwLock::new(None),
            resolved_window: std::sync::atomic::AtomicUsize::new(0),
            on_new_window: None,
            call_seq: std::sync::atomic::AtomicU64::new(0),
            loop_extensions: None,
            loop_log,
            loop_checkpoints,
            inbox,
            compaction_engine: Arc::new(
                crate::compaction_engine::CompactionEngine::default_engine()
                    .with_tool_result_pruner(None),
            ),
        }
    }

    /// Attach a configured compaction engine (per-model policy, pruner, lock
    /// events and overflow retry ceiling).
    pub fn with_compaction_engine(
        mut self,
        engine: Arc<crate::compaction_engine::CompactionEngine>,
    ) -> Self {
        self.compaction_engine = engine;
        self
    }

    /// v1.0.104 (audit **C-04**): mint the identity of ONE tool call.
    ///
    /// 1.0.104 derived the id from `hash(name + args)`. That function is a
    /// pure function of its inputs, so two IDENTICAL calls in the same turn
    /// produced the SAME id — the frontend's
    /// `querySelector('.tool-card[data-call="…"]')` returned the FIRST match,
    /// the second card never received its update and stayed in the ⏳ running
    /// state forever. The id is now derived from a per-run nonce and a
    /// monotonic counter: **never** from the arguments.
    ///
    /// The provider's own `tool_call_id` is kept as the tail of the identity
    /// (sanitised) so a transcript can still be matched back to the wire.
    pub(super) fn mint_call_id(&self, provider_call_id: &str) -> String {
        let seq = self
            .call_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pid: String = provider_call_id
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(32)
            .collect();
        if pid.is_empty() {
            format!("{}-{}", self.call_nonce, seq)
        } else {
            format!("{}-{}-{}", self.call_nonce, seq, pid)
        }
    }

    /// Attach a callback invoked before each tool executes (start event).
    ///
    /// v1.0.104: the callback receives the tool call's identity first.
    pub fn with_tool_start(
        mut self,
        cb: impl Fn(&str, &str, &str) + Send + Sync + 'static,
    ) -> Self {
        self.on_tool_start = Some(Arc::new(cb));
        self
    }

    /// v3.2: attach the fail-closed checkpoint that runs before each model
    /// request. The callback receives the 1-based step number.
    pub fn with_before_request(
        mut self,
        cb: impl Fn(u32) -> anyhow::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.on_before_request = Some(Box::new(cb));
        self
    }

    /// v3.2: attach the fail-closed checkpoint that runs before a top-level
    /// tool body executes. Returning Err prevents the tool from running.
    pub fn with_before_tool(
        mut self,
        cb: impl Fn(&str, &str, &str) -> anyhow::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.on_before_tool = Some(Arc::new(cb));
        self
    }

    /// Attach a shared cancel flag so an external caller can stop the loop
    pub fn with_cancel(mut self, flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancel_flag = flag;
        self
    }

    /// v1.0.126: attach the approval-card router. The GUI installs one per task;
    /// a sub-agent receives the same one through `ParentContext`, so a card
    /// raised one level down still lands in the conversation the user is in.
    pub fn with_approval_router(mut self, router: crate::approval::ApprovalRouter) -> Self {
        self.approval_router = Some(router);
        self
    }

    /// P36: attach a callback for model retry reporting. Called with
    /// Some((attempt, max)) before each retry, None when a retry succeeded.
    pub fn with_model_retry(
        mut self,
        cb: impl Fn(Option<(u32, u32)>) + Send + Sync + 'static,
    ) -> Self {
        self.on_model_retry = Some(Box::new(cb));
        self
    }

    /// v1.0.2: attach a callback invoked when a model stream is about to be
    /// restarted/reset (interrupted stream). The GUI clears the current bubble.
    pub fn with_stream_reset(mut self, cb: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_stream_reset = Some(Box::new(cb));
        self
    }

    /// v1.1 (G): attach the 1.1 event sink — the JSON of every
    /// `crate::event::LoopEvent` the loop publishes, verbatim.
    pub fn with_event_sink(mut self, cb: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_event = Some(Arc::new(cb));
        self
    }

    /// v3.2 (agent loop parity): attach lifecycle extensions (the
    /// `agent/pre-step`, `agent/request`, `agent/request-error` waterfalls
    /// plus the serial `agent/turn-stopping` hook and notification hooks).
    pub fn with_loop_extensions(
        mut self,
        extensions: Arc<crate::loop_state::LoopExtensions>,
    ) -> Self {
        self.loop_extensions = Some(extensions);
        self
    }

    /// v3.2: attach a shared followup/steer/inject inbox. Without this the
    /// agent owns a fresh inbox accessible through [Agent::inbox].
    pub fn with_inbox(mut self, inbox: Arc<crate::inbox::AgentInbox>) -> Self {
        self.inbox = inbox;
        self
    }

    /// v3.2: the inbox shared with this agent (followup / steer / inject).
    pub fn inbox(&self) -> Arc<crate::inbox::AgentInbox> {
        self.inbox.clone()
    }

    /// v3.2: queue a followup prompt for the next turn and wake the driver.
    pub fn followup(&self, text: impl Into<String>) -> crate::inbox::InboxMessage {
        self.inbox.followup(text)
    }

    /// v3.2: steer the running turn at its next step boundary.
    pub fn steer(&self, text: impl Into<String>) -> crate::inbox::InboxMessage {
        self.inbox.steer(text)
    }

    /// v3.2: inject context for the next step without waking the driver.
    pub fn inject(&self, text: impl Into<String>) -> crate::inbox::InboxMessage {
        self.inbox.inject(text)
    }

    /// v3.2: cancel the run. Unless `keep_inbox` is set, pending queued input
    /// is cleared first (next-step before next-turn) and the wake latch drops.
    pub fn cancel(&self, keep_inbox: bool) {
        if !keep_inbox {
            self.inbox.clear();
        }
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// v3.2: the durable loop log attached to this agent (read-back in tests).
    pub fn loop_log(&self) -> Arc<dyn crate::loop_log::LoopLogSink> {
        self.loop_log.clone()
    }

    /// v3.2: the checkpoint store attached to this agent.
    pub fn loop_checkpoints(&self) -> Arc<dyn crate::loop_log::CheckpointStore> {
        self.loop_checkpoints.clone()
    }

    /// v1.4: attach the semantic hook runtime.
    ///
    /// Registration is a startup action on the runtime itself (`&mut self`
    /// there, shared as an `Arc` here), so this is the one place the loop
    /// learns that hooks exist. `None` stays the default: a run with no
    /// runtime makes no hook call at all.
    pub fn set_hooks(&mut self, runtime: Arc<crate::hooks_runtime::HookRuntime>) {
        self.hook_runtime = Some(runtime);
    }

    /// Publish one 1.1 event. A run with no sink (CLI, tests, headless) simply
    /// drops it — the event is observability, never control flow.
    pub(super) fn emit(&self, event: &LoopEvent) {
        if let Some(cb) = &self.on_event {
            cb(&event.to_json());
        } else {
            tracing::debug!(kind = event.kind(), "loop event (no sink attached)");
        }
    }

    /// v3.2: publish the loop state machine's current position (phase + inbox
    /// queue depths) as a `loop_state` loop event.
    pub(super) fn emit_loop_state(
        &self,
        machine: &std::cell::RefCell<crate::loop_state::TurnMachine>,
    ) {
        let (turn, step, phase) = {
            let m = machine.borrow();
            (m.turn(), m.step(), m.phase().as_str().to_string())
        };
        self.emit(&LoopEvent::LoopState {
            turn,
            step,
            phase,
            queued_turn: self.inbox.next_turn().len(),
            queued_step: self.inbox.next_step().len(),
        });
    }

    /// P25 task 4: attach a steer poll. Called between turns; a returned message
    /// is injected as the next user turn (TurnOutcome::Steered).
    /// v1.1.22: attach an advisor when one exists; a no-op otherwise. Keeps the
    /// GUI/CLI call sites free of an if-let around a builder chain.
    pub fn with_advisor_opt(mut self, advisor: Option<Arc<crate::advisor::Advisor>>) -> Self {
        if let Some(a) = advisor {
            self = self.with_advisor(a);
        }
        self
    }

    /// v1.1.22: attach the advisor (second model). The advisor's own budget and
    /// trigger mode live in its AdvisorConfig; the loop keeps the counters.
    pub fn with_advisor(mut self, advisor: Arc<crate::advisor::Advisor>) -> Self {
        // v5.2.0: advisor semantics live in consult_advisor's tool contract,
        // not in a system-prompt paragraph.
        self.advisor = Some(advisor);
        self
    }

    pub fn with_steer_poll(
        mut self,
        cb: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.on_steer_poll = Some(Arc::new(cb));
        self
    }

    pub(super) fn poll_steer(&self) -> Option<String> {
        self.on_steer_poll.as_ref().and_then(|cb| cb())
    }

    /// Set deep-thinking (reasoning) toggle on the fly
    pub fn set_reasoning(&mut self, on: bool) {
        self.config.reasoning = on;
    }

    /// Set the reasoning DEPTH on the fly (low/medium/high/max).
    ///
    /// Separate from `set_reasoning` because they answer different questions:
    /// that one says whether to think at all, this one says how hard. A client
    /// that only had the toggle could turn thinking on and still be stuck at
    /// whatever depth the config was written with.
    pub fn set_reasoning_effort(&mut self, effort: crate::config::ReasoningEffort) {
        self.config.reasoning_effort = Some(effort);
    }

    /// Attach a tool-call trace callback (for TUI tool-log pane)
    pub fn with_tool_trace(
        mut self,
        cb: impl Fn(&str, &str, &str, &str, u64, &str) + Send + Sync + 'static,
    ) -> Self {
        self.on_tool = Some(Arc::new(cb));
        self
    }

    /// Attach a tool progress callback: (call_id, name, args_json, output_delta)
    /// fired incrementally while a tool runs so the UI can stream live output.
    pub fn with_tool_progress(
        mut self,
        cb: impl Fn(&str, &str, &str, &str) + Send + Sync + 'static,
    ) -> Self {
        self.on_tool_progress = Some(Arc::new(cb));
        self
    }

    /// Attach a callback fired after a tool call with the file changes it caused
    /// (P8 task 6 — causality arrows).
    pub fn with_tool_file_changes(
        mut self,
        cb: impl Fn(&str, &str, &str, &[crate::journal::FileChange]) + Send + Sync + 'static,
    ) -> Self {
        self.on_tool_file_changes = Some(Box::new(cb));
        self
    }

    /// Attach a callback fired when a sub-agent writes a report (P12 task 3).
    pub fn with_subagent_report(mut self, cb: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        self.on_subagent_report = Some(Box::new(cb));
        self
    }

    /// v3.0 P2: attach the "open a fresh context window" action.
    ///
    /// The callback receives the handoff note the model wrote and returns the
    /// text the model will read back. `None` (no callback) means the tool tells
    /// the model honestly that this build cannot open a window from inside a
    /// turn — never a silent no-op.
    pub fn with_new_window(
        mut self,
        cb: impl Fn(String) -> anyhow::Result<String> + Send + Sync + 'static,
    ) -> Self {
        self.on_new_window = Some(Arc::new(cb));
        self
    }

    /// P16: attach the ask router (delivers ask_user questions to the UI).
    pub fn with_ask(
        mut self,
        cb: impl Fn(crate::tools::ask_user::AskRequest) -> anyhow::Result<String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.on_ask = Some(Arc::new(cb));
        self
    }

    /// Attach a callback invoked for each assistant text delta (streaming).
    pub fn with_text_delta(mut self, cb: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_text_delta = Some(Box::new(cb));
        self
    }

    /// Attach a callback for chain-of-thought / reasoning deltas (P10 task 7).
    pub fn with_reflection(mut self, cb: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_reflection = Some(Box::new(cb));
        self
    }

    /// Attach a callback for the EARLY tool-call signal (v1.0.132): the model
    /// has started generating a call's arguments. Carries (index, name, bytes).
    pub fn with_tool_preparing(
        mut self,
        cb: impl Fn(usize, &str, usize) + Send + Sync + 'static,
    ) -> Self {
        self.on_tool_preparing = Some(Box::new(cb));
        self
    }

    /// Attach a callback invoked when a tool call is blocked by the safety policy.
    pub fn with_blocked(mut self, cb: impl Fn(&str, &str, &str) + Send + Sync + 'static) -> Self {
        self.on_blocked = Some(Box::new(cb));
        self
    }

    /// The system prompt used for this agent
    pub fn system_prompt(&self) -> &str {
        &self.config.system_prompt
    }

    /// Set read-only (Plan) mode on the fly
    /// Journal key for the turn about to run.
    ///
    /// The journal only opens when this is non-empty (`agent.rs:3599`,
    /// `:4081`), and the manifest it writes is what `close changes` / `close
    /// undo` read. The app mints a fresh one per turn (`server.rs:2904`); a
    /// caller that leaves it empty gets a turn nothing can undo.
    pub fn set_task_id(&mut self, id: String) {
        self.config.task_id = id;
    }

    /// v5.3.1: set the conversation id the turn belongs to. The session's
    /// worktree pointer is keyed by this id, so a front end that moves the
    /// session into a worktree must keep the agent's identity in step.
    pub fn set_session_id(&mut self, id: String) {
        self.config.session_id = id;
    }

    pub fn set_read_only(&mut self, ro: bool) {
        self.config.read_only = ro;
    }

    /// Set the active provider id on the fly
    pub fn set_provider(&mut self, id: String) {
        self.config.provider_id = id;
    }

    /// v5.2.1: a live provider switch also switches the context window. The
    /// agent is built once per session, so without this every model chosen
    /// after the first kept the first model's window.
    pub fn set_context_window(&mut self, window: usize) {
        self.config.context_window = window;
    }

    /// v5.2.1: the pressure ladder follows the window of the model now active.
    pub fn set_context_thresholds(&mut self, thresholds: crate::context_budget::Thresholds) {
        self.config.context_thresholds = thresholds;
    }

    /// Run the ReAct loop on a user task (synchronous; uses blocking HTTP).
    /// Starts a fresh conversation with the system prompt.
    pub fn run(&self, task: &str) -> anyhow::Result<AgentOutcome> {
        let messages = vec![
            ChatMessage::system(&self.config.system_prompt),
            ChatMessage::user(task),
        ];
        self.run_from(messages, None)
    }

    /// Continue a conversation with context.
    /// `history` holds prior user/assistant messages (no system prompt inside);
    /// the new task is appended and run.
    pub fn run_continued(
        &self,
        mut history: Vec<ChatMessage>,
        task: &str,
    ) -> anyhow::Result<AgentOutcome> {
        history.push(ChatMessage::user(task));
        self.run_from(history, None)
    }

    /// Transcript of the most recent `run_from` attempt, including turns
    /// that failed with `Err`. Front ends keep it as the session history so
    /// "continue" after a network error still sees the prior work.
    pub fn last_turn_transcript(&self) -> Option<Vec<ChatMessage>> {
        self.last_turn_transcript.lock().clone()
    }

    /// Forget the remembered transcript.
    ///
    /// v5.3.1: a front end that starts ANOTHER conversation must not be able
    /// to restore the previous one's transcript: the failed turn of the new
    /// conversation would then inherit the old conversation's messages.
    pub fn clear_last_turn_transcript(&self) {
        *self.last_turn_transcript.lock() = None;
    }
}
