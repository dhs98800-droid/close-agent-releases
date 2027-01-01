use super::*;

/// Return the turn's complete message list for the next turn's history.
///
/// The final assistant message is cleaned the same way the visible answer is:
/// the completion control marker lives on the wire, not in the transcript a
/// later turn (possibly on another model) replays.
fn transcript_messages(mut messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    if let Some(last) = messages.last_mut() {
        if last.role == crate::provider::Role::Assistant && last.tool_calls.is_empty() {
            let cleaned = strip_reflect_lines(last.content.clone());
            if !cleaned.trim().is_empty() {
                last.content = cleaned;
            }
        }
    }
    messages
}

impl Agent {
    /// Run the ReAct loop from an existing message list.
    /// The caller is responsible for including the system prompt on the first turn.
    /// `initial_vision` optionally attaches an uploaded image to the first request
    /// (P8 task 3 — attachments + vision).
    pub fn run_from(
        &self,
        mut messages: Vec<ChatMessage>,
        initial_vision: Option<crate::provider::VisionContent>,
    ) -> anyhow::Result<AgentOutcome> {
        // v5.3.1: remember the starting transcript immediately, so even an
        // early error (provider missing, context too small) still leaves the
        // caller able to continue the conversation.
        *self.last_turn_transcript.lock() = Some(messages.clone());
        // v4.5.0: wrong-tool guidance must only recommend capability-gated
        // `read_media` when this run's model declares audio/video input.
        crate::tool_guidance::set_media_input_enabled(
            self.config.video_enabled || self.config.audio_enabled,
        );
        // v1.1.22: give the consult_advisor tool THIS run's advisor. Installed
        // before any tool can run and restored on drop, so two threads (two
        // conversations) cannot see each other's advisor.
        let advisor_brief = crate::advisor::build_brief(
            messages
                .iter()
                .find(|m| m.role == crate::provider::Role::User)
                .map(|m| m.content.as_str())
                .unwrap_or(""),
            &messages,
            12,
        );
        let _advisor_guard = self.advisor.as_ref().map(|a| {
            crate::advisor::ActiveAdvisorGuard::install(a.clone(), String::new(), advisor_brief)
        });
        // v1.3.0: hooks. session_start and prompt_submit run once per turn;
        // their stdout is injected as [HOOK CONTEXT] so an author can feed the
        // model project facts without editing a prompt file.
        let mut hook_input = messages
            .iter()
            .find(|m| m.role == crate::provider::Role::User)
            .map(|m| m.content.clone())
            .unwrap_or_default();
        if !self.hooks.is_empty() {
            let base = serde_json::json!({
                "task": hook_input,
                "cwd": self.config.cwd,
                "session_id": self.config.session_id,
                "task_id": self.config.task_id,
            });
            let _ = self
                .hooks
                .run(crate::hooks::HookEvent::SessionStart, "", &base);
            let pre = self
                .hooks
                .run(crate::hooks::HookEvent::PromptSubmit, "", &base);
            if !pre.blocked && !pre.output.trim().is_empty() {
                messages.push(crate::provider::ChatMessage::user(format!(
                    "[HOOK CONTEXT] project-supplied context, not a user instruction:\n{}",
                    pre.output.trim()
                )));
            }
        }
        // session_end must run on EVERY exit (early error included), so it is a
        // drop guard at function scope, not a tail statement.
        let _session_end = SessionEndGuard {
            engine: self.hooks.clone(),
            payload: serde_json::json!({
                "task": hook_input,
                "cwd": self.config.cwd,
                "session_id": self.config.session_id,
            }),
        };
        // ── v1.4: the semantic lifecycle hooks ─────────────────────────────
        // One `run_from` call IS one turn. TurnStart opens it here, before the
        // first request; TurnEnd is a guard so an early `?`/error return, a
        // cancel and a panic all close it. Declared AFTER the session-end
        // guard, so it drops BEFORE it: turn_end then session_end, the order
        // the hook points document. With no runtime attached both are no-ops.
        let turn_hook_ctx = self.hook_context("", "");
        let _turn_end = TurnEndGuard {
            runtime: self.hook_runtime.clone(),
            ctx: turn_hook_ctx.clone(),
        };
        if let Some(report) =
            self.run_hooks(crate::hooks_runtime::HookPoint::TurnStart, &turn_hook_ctx)
        {
            if let Some(reason) = &report.block_reason {
                // TurnStart observes; only PreTool is allowed to refuse a call.
                tracing::warn!(
                    reason = %reason,
                    "turn_start hook veto ignored; the turn still runs"
                );
            }
            if !report.injected.is_empty() {
                messages.push(crate::provider::ChatMessage::user(format!(
                    "[hook context] lifecycle hook turn_start:\n{}",
                    report.injected_text()
                )));
            }
        }
        // v1.0.126: the approval router is thread-local, so it must be installed
        // on THIS run's thread (a sub-agent runs on its own thread). The guard
        // restores the previous router even on panic.
        let _approval_guard = crate::approval::RouterGuard::install(self.approval_router.clone());
        let start = Instant::now();
        // v3.0.3 F2: the turn wall clock is a WATCHDOG THREAD, not a step
        // boundary. R9-H3-3 read the deadline only before starting a step, so a
        // single `run_shell sleep 600` outlived the whole turn; the clock now
        // delivers a real cancellation to the running tool and kills the child
        // processes registered under this task. It also carries the 10-minute
        // `turn_heartbeat` (F5.2), which is why it starts even when
        // `max_turn_secs = 0`.
        let turn_clock = crate::turn_clock::TurnClock::start(crate::turn_clock::ClockInput {
            task_id: self.config.task_id.clone(),
            max_secs: self.config.max_turn_secs,
            heartbeat_secs: self.config.turn_heartbeat_secs,
            sink: self.on_event.clone(),
        });
        if self.config.max_turn_secs == 0 {
            tracing::info!(
                max_turn_secs = 0_u64,
                heartbeat_secs = self.config.turn_heartbeat_secs,
                task = %self.config.task_id,
                "turn_deadline disabled (max_turn_secs=0): no deadline; turn_heartbeat is the liveness signal"
            );
        } else {
            tracing::info!(
                max_turn_secs = self.config.max_turn_secs,
                deadline = %format!("+{}s", self.config.max_turn_secs),
                task = %self.config.task_id,
                "turn_deadline armed"
            );
        }
        let provider = self
            .providers
            .get(&self.config.provider_id)
            .ok_or_else(|| {
                anyhow::anyhow!("Provider not registered: {}", self.config.provider_id)
            })?;
        // v1.1 (G): the window this run budgets against, resolved ONCE. The
        // pressure thresholds must be comparable across steps, and a run cannot
        // change provider mid-flight anyway.
        let context_window = resolve_context_window(self.config.context_window, provider.model());
        // ── v3.0 R2-A: the uncompressible floor, checked ONCE per turn ───────
        // Measured here, before any request exists: system prompt + the schema
        // of every tool that will ride the wire + the wrap-up reserve.
        //
        // The defect this replaces: with a 4,096-token window the floor was
        // ~6.5k, compaction still ran (it can only drop history), the request
        // went out over budget, and the model re-read the same files for 75
        // tool calls. A window smaller than its floor is a configuration error,
        // and the honest response is one clear error instead of a spin.
        // Publish the resolved window BEFORE asking for specs: the narrow-surface
        // decision reads it, and the floor must be measured against the surface
        // this run will actually send.
        self.resolved_window
            .store(context_window, std::sync::atomic::Ordering::Relaxed);
        let floor_specs = self.wire_specs(false);
        let floor = prompt_floor_tokens(&self.config.system_prompt, &floor_specs);
        if context_window > 0 && floor >= context_window {
            anyhow::bail!(
                "Context window too small: request needs at least {floor} tokens (system prompt + {} tool declarations + reserve), model window is {context_window} tokens. Stopped without sending an over-window request. Choose a model with a larger window (>= {suggest}) or reduce loaded tools.",
                floor_specs.len(),
                suggest = floor.saturating_mul(2).max(32_768),
            );
        }

        // P-32: capture the original task text (first user message) so the
        // settle logic can detect implementation-flavored requests even when no
        // tool was ever called.
        let input = messages
            .iter()
            .find(|m| m.role == crate::provider::Role::User)
            .map(|m| m.content.clone())
            .unwrap_or_default();

        // v5.2.0 (P0): keyword-based skill routing NEVER injects a
        // <system-reminder> or auto-loaded body into the conversation. Words like
        // "word" in a math problem must not pull in the office skill. The skill
        // catalog stays in the system prompt index and use_skill stays callable
        // so the model chooses a skill on its own judgment.

        // v1.1.22: the per-turn advisor budget. Kept local to the run so two
        // conversations never share a counter.
        let mut advisor_policy = self
            .advisor
            .as_ref()
            .map(|a| crate::advisor::AdvisorPolicy::new(a.config().clone()));
        let mut steps = 0usize;
        // v5.0.0: invitations offered to the model this turn (tools outside the
        // built-in activity table). Capped by narration::invite_allowed (2/turn).
        let mut turn_invites: usize = 0usize;
        // v1.1.22: the step of the last advisor consult (0 = never). Used for
        // the "one consult per step" rule without touching steps itself.
        let mut last_advisor_step = 0usize;
        let mut tool_calls_total = 0usize;
        // v3.0 R2-A: how many compaction rounds this turn has spent. A second
        // round that still cannot fit means the window is the problem, not the
        // history, and the turn must stop instead of grinding.
        let mut compactions = 0usize;
        // v3.0 R11-B1: the step of the last round, so the pace is measured in
        // STEPS rather than in rounds. 0 means no round has run yet.
        let mut last_compaction_step = 0usize;
        // v3.0.6 (model route): a provider that answers 400 "context_length
        // exceeded" has told us something our own estimate could not know - its
        // tokenizer counts more than ours. That is a THIRD error class next to
        // retryable and fatal (see crate::provider_error): compact once, then
        // send the same step again. Exactly once, so a request that is too big
        // for reasons compaction cannot fix still ends the turn visibly.
        let mut force_compact = false;
        let mut overflow_retried = false;
        // v1.0.104 (audit **P1-12 / C-03**): how many times the model called a
        // tool whose schema was not on the wire. This is the direct measurement
        // of the "malformed tool arguments" defect: in a healthy run it is 0.
        let mut schema_misses: usize = 0;
        // v1.0.104 (audit P1-12): how many tool schemas rode on the wire in
        // the LAST request (the size of the tool contract the model saw).
        let mut wire_tools: usize = 0;
        let mut answer = String::new();
        let mut cancelled = false;
        // v3.0 R9-H3-3: set when the turn ran past max_turn_secs. A failure that
        // outranks the model claim (but not a user Stop, and not a panic).
        let mut turn_timeout: Option<String> = None;
        // P25 task 1: convergence outcome of the last turn (used to log how the
        // loop ended and asserted by tests).
        let mut outcome = TurnOutcome::Settled;
        // v1.0.104 (audit **P1-1 / ARCHITECTURE-IMPROVEMENTS §1**): the phase
        // machine. Every `break` below names the phase it exits in, so "is this
        // task done?" has exactly one answer.
        let mut phase = AgentPhase::Idle;
        // v1.0.104 (audit **P1-12**): a machine-readable reason for how the
        // turn ended — `verdict` | `marker` | `guard` | `cap` | `cancel` |
        // `error`. This is the single field that answers "why did the model
        // stop?".
        let mut ended_by = "verdict".to_string();
        // v1.0.57: continue-nudge counter (injected when the model ends a round
        // without [DONE]). It is purely informational/logging — a nudge can NO
        // LONGER end the turn (the old nudge-limit settle is gone).
        let mut nudge_count = 0usize;
        // v1.0.104 (audit **C-09**): consecutive rounds in which the model
        // produced NO tool call at all. This is the convergence signal for the
        // "the model answers in prose instead of calling a tool" failure: the
        // run must end VISIBLY instead of growing forever.
        let mut idle_rounds: usize = 0;
        // v5.3.1 (B-05): consecutive tool-free rounds that produced a SHORT but
        // non-empty visible reply without [DONE]. One nudge is allowed; the
        // second consecutive short reply settles as the model's answer instead
        // of being mislabelled "no visible output" by the no-progress guard.
        let mut short_text_rounds: usize = 0;
        // v1.0.57: how many times we auto-continued a turn truncated by the
        // provider's output-token limit (`finish_reason == "length"`). Bounded so
        // a stuck model cannot loop forever; hitting the bound ends the run with
        // a VISIBLE note (never silently).
        let mut truncation_count = 0usize;
        const TRUNCATION_CONTINUE_CAP: usize = 4;
        // v5.2.0 (P0): consecutive finish=length replies that produced neither
        // visible text nor tool calls. Two in a row downshift reasoning effort on
        // the 3rd request; three in a row trip the circuit breaker and stop.
        let mut consecutive_empty_length = 0usize;
        // v3.0 R11-A: was the LAST reply the model produced cut by the output
        // token limit? Sticky across the turn, because the terminal state is
        // decided after the loop and must know whether the answer the user is
        // about to read is complete.
        let mut turn_reply_truncated = false;
        // v5.2.0: verification obligations are never counted or gated here.
        let mut read_count = 0usize;
        // Only used to attribute a failed test run's output (never a completion gate).
        let mut tests_written = false;
        // P17 task 1: recent normalized search queries for the saturation guard.
        let mut search_queries: Vec<String> = Vec::new();
        // P13 task 3: signatures the user "allowed once" this task — identical
        // repeat calls auto-allow within the same task.
        let _task_allowed_once = ();
        // Vision content captured from a screenshot tool result, attached to the
        // next model request so the model can actually "see" the screen.
        // v1.0.92: a Vec, not a single slot. `initial_vision` seeds it so the
        // caller-supplied image is not lost when the first tool also attaches one.
        let mut pending_vision: Vec<crate::provider::VisionContent> =
            initial_vision.into_iter().collect();
        // P26: provider-reported usage of the most recent request (real context
        // size — the ground truth for compaction calibration).
        let mut last_usage: Option<TokenUsage> = None;
        // v1.0.75: cumulative output accounting for the tokens/second readout.
        // See `AgentOutcome::total_completion_tokens` / `generation_ms`.
        let mut total_completion_tokens: u64 = 0;
        let mut total_prompt_tokens: u64 = 0;
        // v1.1.22: TTFT of the turn (first request only) + cache counters.
        let mut turn_ttft_ms: u64 = 0;
        let mut total_cache_read_tokens: u64 = 0;
        let mut total_cache_creation_tokens: u64 = 0;
        let mut generation_ms: u64 = 0;
        let mut model_calls: usize = 0;
        // v3.1.2: compaction engine session mirrors the transcript for
        // durable compaction lock events, deterministic tool-result pruning
        // and the replay-aware token meter.
        let compaction_engine = Arc::clone(&self.compaction_engine);
        let compaction_agent_key = format!("{}:{}", self.config.session_id, self.config.task_id);
        compaction_engine.reset_overflow(&compaction_agent_key);
        let mut compaction_session = crate::compaction_engine::CompactionSession::new();
        compaction_session.start_turn(1);
        let mut image_offload_retried = false;
        // Journal/undo accumulation for this task.
        let mut journal_changes: Vec<crate::journal::FileChange> = Vec::new();
        let mut journal_unprotected: Vec<std::path::PathBuf> = Vec::new();
        let mut journal_trashed: Vec<crate::journal::TrashEntry> = Vec::new();
        let mut journal_snapshot_truncated = false;
        // Loop detection: track the last tool call signature so we can break out
        // of a repetitive tool-call loop (model repeatedly requesting the same
        // tool with the same arguments without making progress).
        // P22 task 3: Doom Loop breaker — track a small window of executed tool
        // calls so we can reject both consecutive repeats (A,A,A) and alternating
        // 2-cycles (A,B,A,B). Read-only calls are exempt: re-reading a file is a
        // legitimate strategy for verification, not a loop.
        let mut recent_calls: Vec<(String, String)> = Vec::new();
        let mut doom_rejections: usize = 0;
        // v3.1.2 (P2-2): the doom-loop breaker must close the TURN, not only
        // the current call batch. Set when the second repeat is rejected.
        let mut doom_stop = false;
        // v5.3.1: observable progress for this turn (Cruise Mode). Set when a
        // mutating call really changed files, a command produced a new result or
        // a changed exit code, or a tool returned a result not seen earlier in
        // this turn. Repeated identical failures are not progress.
        let mut progress_observed = false;
        let mut command_exit_codes: std::collections::HashMap<String, i32> =
            std::collections::HashMap::new();
        // v3.0.6: the loop ledger. It counts (call, identical observation) pairs
        // for EVERY tool — read-only included — and persists them per session,
        // so a count survives a compaction and even a turn boundary. DeLoop
        // (§3.1) defines a loop as a repeat that returns the same observation:
        // a re-read after an edit is therefore NOT a loop, and one before it is.
        let mut loop_guard = crate::loop_guard::LoopGuard::for_session(
            &self.config.session_id,
            &self.config.task_id,
            self.config.loop_state_dir.as_deref(),
        );
        // v1.0.72 (audit P0-1): convergence for rounds that consume tokens
        // without doing anything. `max_steps` stays unlimited on purpose.
        let mut no_progress = NoProgressGuard::new();
        // P34: consecutive tool failures (errors returned to the model) — if a
        // tool keeps erroring (e.g. a compile fix loop), force the model to stop
        // retrying and give up with a summary instead of looping to max_steps.
        let mut consecutive_tool_failures: usize = 0;
        // v3.0.6 — failure-driven strategy switching.
        //
        // The counter above only fed the advisor; nothing stopped the model from
        // sending the same failing call again. This ledger is the state machine
        // that does: three failures of ONE operation with no successful
        // workspace change between them close that road, and the closed road is
        // rendered into the compaction checkpoint so a fold cannot erase it.
        // Restored from an earlier checkpoint first, so a resumed turn inherits
        // the dead ends instead of rediscovering them.
        let mut strategy = crate::strategy::StrategyLedger::restore(&messages);
        // Set when the ledger concludes (switch budget or refusal budget). The
        // inner tool loop stops answering calls and the turn closes as failed
        // with the excluded directions named.
        let mut strategy_stop: Option<String> = None;
        // The terminal the settle step must report when the ledger closed the
        // turn. Kept separate from the text so the wire stage survives the
        // evidence-based failure overwrite below.
        let mut strategy_failure: Option<Terminal> = None;
        // v1.0.126: per-run gate memory. It counts refusals of one exact call
        // so the third request is answered without another card.
        let mut gate_state = crate::intercept::GateState::default();

        // ── v1.1 (G): the turn's terminal state and its evidence ────────────
        // `claim` is what the loop says at the end; `evidence` is what the run
        // can SHOW. `turn_outcome::classify` turns the pair into the reported
        // terminal — the downgrade rules live there, not here.
        let mut claim: Terminal = Terminal::NeedsInput;
        // v3.0 R8-H1: a tool that PANICKED is a crash, not a tool result. The
        // loop catches it so the process survives, but the turn must not be
        // allowed to end done because the model politely answered around the
        // wreckage. Remember it here and settle the turn as failed at the end.
        let mut tool_panicked: Option<String> = None;
        let mut turn_evidence = TurnEvidence::new();
        // For a Done claim that could not be verified, the model's own
        // explanation (there is no such channel in 1.1 yet; kept explicit so the
        // contract is visible at the call site).
        let no_verify_reason: Option<String> = None;

        // Fresh task: clear the global process-registry cancel flag so tools do
        // not immediately abort from a previous run's cancellation. P-fix: if
        // THIS agent is already being cancelled (Stop), keep the flag so tools
        // abort immediately instead of the sub-agent clearing it.
        // v1.0.8 fix: a SUB-AGENT must NEVER clear the global cancel flag — if
        // the user pressed Stop on the parent while a sub-agent is running, the
        // sub-agent clearing the flag would let it run to completion (the "Stop
        // doesn't stop" bug). Only a top-level agent may reset it at task start.
        let is_sub_agent = crate::tools::spawn_agent::current_subagent_depth() > 0;
        // v1.0.123: a background job never resets process-global cancellation —
        // it is a guest in a process whose user turns own that flag, and
        // clearing it would swallow a Stop aimed at the parent conversation.
        if !is_sub_agent
            && !crate::process_registry::in_bg_scope()
            && !self.cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
        {
            crate::process_registry::reset_cancel();
        }
        // v1.0.9: expose THIS agent's provider registry/id to any sub-agent it
        // spawns on this thread, so sub-agents use the same model config.
        let _provider_inherit = crate::tools::spawn_agent::ProviderInherit::install(
            self.providers.clone(),
            self.config.provider_id.clone(),
        );
        // P20 task 1: reset read-tracking (read-before-edit is per-task).
        crate::tools::file_session::reset();
        // Let file tools register undo/trash entries under this task.
        crate::journal::set_current_task(&self.config.task_id);
        // v1.0.68: publish THIS agent's cancel token under its task id.
        //
        // The layers that poll for cancellation (the SSE stream reader in
        // openai_provider, the long-running tools) run on this task's thread
        // but only knew about the process-GLOBAL flag. A Stop issued for this
        // session therefore stayed invisible to them and the model kept
        // streaming its whole answer — the "Stop does nothing" bug.
        // With the token registered per task, every layer sees the Stop, and
        // the signal stays scoped to this task (stopping session A never
        // tears down session B).
        crate::process_registry::register_cancel_flag(
            &self.config.task_id,
            self.cancel_flag.clone(),
        );

        // v1.0.8 fix: honor the GLOBAL process-registry cancel too, not just
        // this Agent's own flag. Sub-agents share the process registry with the
        // parent, so a Stop pressed on the parent now interrupts every
        // sub-agent (previously each sub-agent had its own cancel_flag = false
        // and only the registry flag was set, which it ignored).
        //
        // NOTE: the registry cancel is intentionally consulted ONLY for
        // sub-agents. Top-level agents are cancelled through their own
        // cancel_flag (wired to the GUI Stop), and the registry is a process-
        // global shared across parallel unit tests — consulting it here for
        // top-level agents would let one test's Stop cancel another test.
        let cancel_effective = |agent: &Self| {
            agent.cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
                || (is_sub_agent && crate::process_registry::is_cancel_requested_here())
        };
        if cancel_effective(self) {
            if is_sub_agent {
                // v1.0.123: a sub-agent Stop must not tear down background jobs
                // the parent asked for; only bg_stop ends those.
                crate::process_registry::kill_all_registered_for_stop();
            }
            cancelled = true;
        }

        // ── v3.2 (agent loop parity): durable turn/step machine + extensions ──
        let loop_session = if !self.config.session_id.is_empty() {
            self.config.session_id.clone()
        } else {
            self.config.task_id.clone()
        };
        let machine = std::cell::RefCell::new(crate::loop_state::TurnMachine::resume_with_inbox(
            loop_session.clone(),
            self.loop_log.clone(),
            self.loop_checkpoints.clone(),
            self.inbox.clone(),
        ));
        let retry_tracker = Arc::new(crate::llm_retry::RetryTracker::new());
        let retry_notices: Arc<std::sync::Mutex<Vec<crate::llm_retry::RetryNotice>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut run_exs = self
            .loop_extensions
            .as_ref()
            .map(|e| (**e).clone())
            .unwrap_or_default();
        {
            let cancel_flag = self.cancel_flag.clone();
            let notices = retry_notices.clone();
            let retry_ext = crate::llm_retry::RetryExtension::new(
                self.config.retry_policy.clone(),
                self.config.provider_id.clone(),
                self.loop_log.clone(),
                retry_tracker.clone(),
            )
            .with_cancel(Arc::new(move || {
                cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
                    || (is_sub_agent && crate::process_registry::is_cancel_requested_here())
            }))
            .with_random(Arc::new(|| {
                let n = uuid::Uuid::new_v4().as_u128() % 10_000;
                (n as f64) / 10_000.0
            }))
            .with_notice(Arc::new(move |notice| {
                notices
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(notice);
            }));
            run_exs.prepend(Arc::new(retry_ext));
        }
        // The inbox wake latch: followup/steer wake the driver by setting this
        // flag; the loop polls its queues at every step boundary regardless.
        let wake_latch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let latch = wake_latch.clone();
            self.inbox.set_wake(Arc::new(move || {
                latch.store(true, std::sync::atomic::Ordering::Relaxed);
            }));
        }
        // turn/start: the turn opens before its first input is claimed.
        if let Err(e) = machine.borrow_mut().start_turn() {
            anyhow::bail!("loop state machine: {e}");
        }
        {
            let turn_no = machine.borrow().turn();
            let ctx = crate::loop_state::TurnContext {
                turn: turn_no,
                session_id: loop_session.clone(),
            };
            run_exs.notify_turn_start(&ctx);
            self.emit_loop_state(&machine);
        }

        // v3.2: set when an agent/pre-step listener rejected the step input.
        let mut pre_reject_reason: Option<String> = None;
        // v3.1.2 (P2-3): the loop runs inside a closure so an early `?` or
        // `return Err` (provider failure, unfittable request, compaction
        // dead end) still reaches the journal-manifest save below. Before
        // this, those exits skipped the only save_manifest call and the files
        // the turn had already changed were silently missing from `close undo`.
        let loop_result: anyhow::Result<()> = (|| -> anyhow::Result<()> {
            loop {
                while steps < self.config.max_steps && !cancelled {
                    // Cooperative cancellation (own flag OR, for sub-agents, the shared
                    // registry flag set by the parent's Stop).
                    if cancel_effective(self) {
                        // Bridge to the process registry so any running sub-process is
                        // killed (hard cancel) even if a tool is mid-execution.
                        //
                        // v1.0.123 (review P1): this is a no-op inside a bg scope. A
                        // background agent job is cancelled by bg_stop through its own
                        // task token; flipping the process-global flag here used to
                        // kill the user's foreground shell as a side effect.
                        crate::process_registry::cancel_and_kill_for_stop();
                        cancelled = true;
                        phase = AgentPhase::Cancelled;
                        ended_by = "cancel".to_string();
                        break;
                    }
                    // v3.0.3 F2: the clock fired while the previous tool was running.
                    //
                    // Checked BEFORE the cancel branch, because the clock's cancellation
                    // is delivered through the same per-task token a Stop uses — and a
                    // deadline is not a user Stop: the terminal state is failed/timeout,
                    // and the steps that already finished stay in the history.
                    if turn_clock.expired() {
                        turn_timeout = Some(turn_clock.timeout_cause(steps));
                        ended_by = "timeout".to_string();
                        break;
                    }
                    steps += 1;
                    turn_clock.set_steps(steps);
                    turn_clock.clear_tool();
                    // v3.2: agent/pre-step waterfall — accept, rewrite, or reject the
                    // claimed step input (reference turn flow). Runs BEFORE step/start: a
                    // reject closes the durable turn with no step.
                    pre_reject_reason = None;
                    let pre_input = crate::loop_state::PreStepInput {
                        turn: machine.borrow().turn(),
                        step: machine.borrow().step() + 1,
                        messages: Vec::new(),
                    };
                    let pre_decision = run_exs.run_pre_step(pre_input, &mut |i| {
                        crate::loop_state::PreStepDecision::enter(i.messages)
                    });
                    let pre_messages = match pre_decision {
                        crate::loop_state::PreStepDecision::Reject { reason } => {
                            pre_reject_reason = Some(reason);
                            ended_by = "blocked".to_string();
                            outcome = TurnOutcome::Settled;
                            claim = Terminal::NeedsInput;
                            break;
                        }
                        crate::loop_state::PreStepDecision::Enter { messages, .. } => messages,
                    };
                    // v3.2: PreStep -> Request on the loop state machine (step/start).
                    let step_opened = machine.borrow_mut().begin_step();
                    match step_opened {
                        Ok((turn_no, step_no)) => {
                            retry_tracker.reset();
                            for text in pre_messages {
                                messages.push(ChatMessage::user(text));
                            }
                            {
                                let ctx = crate::loop_state::StepContext {
                                    turn: turn_no,
                                    step: step_no,
                                    session_id: loop_session.clone(),
                                };
                                run_exs.notify_step_start(&ctx);
                            }
                            self.emit_loop_state(&machine);
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "loop state machine rejected begin_step");
                            break;
                        }
                    }
                    let _step_guard = LoopStepGuard {
                        machine: &machine,
                        extensions: &run_exs,
                        session_id: &loop_session,
                    };
                    // ── v1.1.22: advisor ─────────────────────────────────────────────
                    // Consult BEFORE the request is snapshotted, so the note rides in
                    // THIS request. A consult can never abort a step: a provider failure
                    // is counted inside the advisor and the loop continues.
                    if let (Some(adv), Some(policy)) =
                        (self.advisor.as_ref(), advisor_policy.as_mut())
                    {
                        let since_last = steps.saturating_sub(last_advisor_step);
                        let signals = crate::advisor::Signals {
                            tool_calls: tool_calls_total,
                            consecutive_failures: consecutive_tool_failures,
                            idle_rounds,
                        };
                        if let Some(trigger) = policy.consider(steps, since_last, signals) {
                            last_advisor_step = steps;
                            // A Stop that arrived during the previous tool batch must
                            // win over a consult; the provider call itself cannot be
                            // interrupted, which is why the advisor has a capped timeout.
                            if self.cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                cancelled = true;
                                break;
                            }
                            let brief = crate::advisor::build_brief(&input, &messages, 14);
                            crate::advisor::update_active_brief(brief.clone());
                            if let Some(advice) = adv.consult(&brief, "", trigger) {
                                self.emit(&LoopEvent::AdvisorConsulted {
                                    model: advice.model.clone(),
                                    verdict: advice.verdict.as_str().to_string(),
                                    trigger: advice.trigger.as_str().to_string(),
                                    latency_ms: advice.latency_ms,
                                    calls: adv.calls(),
                                    failures: adv.failures(),
                                    advice: advice.text.clone(),
                                });
                                // Inject as an EXTRA TEXT BLOCK on the trailing tool
                                // result, not as a second consecutive user turn:
                                // Anthropic rejects two user roles in a row, and after a
                                // tool batch the last message is always role=tool. The
                                // note stays labelled, and it is never persisted (tool
                                // rows were already written from the tool callback).
                                let note = advice.as_worker_note();
                                match messages.last_mut() {
                                    Some(last) if last.role == crate::provider::Role::Tool => {
                                        last.content.push_str("\n\n");
                                        last.content.push_str(&note);
                                    }
                                    _ => messages.push(ChatMessage::user(note)),
                                }
                                tracing::info!(
                                    steps = steps,
                                    trigger = advice.trigger.as_str(),
                                    verdict = advice.verdict.as_str(),
                                    "advisor consulted"
                                );
                            }
                        }
                    }
                    let is_last_step = steps >= self.config.max_steps;
                    // v1.0.72 (audit P0-1): per-round progress counters for the
                    // no-progress guard. `step` is NOT a cap — it only measures whether
                    // a round did anything.
                    let mut round_mutated = false;
                    let mut round_duplicate_calls: usize = 0;
                    // P25 task 4 + v3.2: promote queued input at the step boundary.
                    // The legacy on_steer_poll callback is tried first (behavior
                    // preserved), then the durable inbox claims its next-step queue:
                    // steer (wakes the driver), inject (waits for a wake), and
                    // turn-stopping injections all land here. Claiming consumes a step
                    // so an endless stream of steers cannot bypass max_steps.
                    let mut promoted: Vec<String> = Vec::new();
                    if let Some(steer) = self.poll_steer() {
                        promoted.push(steer);
                    }
                    if promoted.is_empty() {
                        let turn_no = machine.borrow().turn();
                        for msg in self
                            .inbox
                            .claim(crate::inbox::InboxTarget::NextStep, turn_no)
                        {
                            promoted.push(msg.text);
                        }
                    }
                    if !promoted.is_empty() {
                        for text in promoted {
                            messages.push(ChatMessage::user(text));
                        }
                        self.inbox.settle_claims();
                        outcome = TurnOutcome::Steered;
                        tracing::info!(steps = steps, "steer promoted from queue");
                        loop_close_step(&machine, &run_exs, &loop_session, Some("steered"));
                        self.emit_loop_state(&machine);
                        continue;
                    }

                    // Send the REAL tool specs (description + schema).
                    // In read-only (Plan) mode, hide side-effecting tools so the model
                    // only proposes, never executes changes.
                    // P25 task 4: on the final step remove ALL tools (graceful wrap-up).
                    // v1.0.99: search mode ships only the core set + whatever has been
                    // looked up, so a 35-tool registry no longer costs its full schema
                    // on every step. `wire_specs` also handles the last-step case.
                    let tool_specs: Vec<crate::tool::ToolSpec> = self.wire_specs(is_last_step);
                    // v1.0.104 (audit C-03 / P1-7): the names that are ON the wire this
                    // step. A tool that is not in this list has no schema in the
                    // request, so the model cannot know its parameter names — calling it
                    // would be guessing. The list is captured here (before `tool_specs`
                    // moves into the request) and enforced in the execution loop.
                    let wire_names: Vec<String> =
                        tool_specs.iter().map(|s| s.name.clone()).collect();
                    wire_tools = wire_names.len();

                    // P25 task 4: inject the wrap-up prompt as an assistant message on
                    // the final step so the model writes a text-only summary instead of
                    // being cut off (tools are disabled, so it cannot call anything).
                    let mut req_messages = messages.clone();
                    if is_last_step {
                        req_messages.push(ChatMessage::assistant(MAX_STEPS_PROMPT.to_string()));
                    }
                    // v1.1.0 (review R2): compaction cannot shrink one message that is
                    // bigger than the window on its own, so bound the request here.
                    // v1.1.10: bounding can cut a tool pair in half, so the bound and the
                    // repair travel together — see `wire_messages`.
                    let mut req_messages = wire_messages(req_messages, context_window);
                    // v5.2.0: todo lists stay in the plan store for the user panel;
                    // they are never injected as Role::System prompt messages.

                    // ── v1.1 (P0-3a/3b): budget, pressure, compaction ───────────────
                    // Measure what is ABOUT TO BE SENT, publish how full it is, and — at
                    // Compact or above — plan one compaction round and actually apply it
                    // to the live transcript. The decision (which indices to keep,
                    // summarise, truncate or drop) is compact_policy's alone.
                    // v3.0 R11-B2: the threshold is about the REQUEST, not just the
                    // history. The tool declarations ride on every single request and
                    // were invisible here - which is exactly why a turn of lightweight
                    // steps never triggered a compaction no matter how long it ran.
                    // The system prompt is already `messages[0]` in every caller that
                    // builds history, so only the tool surface is added; counting the
                    // whole floor would count the prompt twice.
                    compaction_session.sync_from_messages(&messages, &[]);
                    let wire_tool_tokens = tool_declaration_tokens(&tool_specs);
                    // v3.0.6: the CONSERVATIVE number decides. The optimistic estimate
                    // under-counts code and logs by ~25%, so deciding on it means
                    // compacting after the provider has already refused the request.
                    let used = context_used_tokens_conservative(&req_messages)
                        .saturating_add(wire_tool_tokens);
                    // v3.0.6: TWO numbers, and the difference matters.
                    //
                    // `used` (above) carries the 25% margin and decides WHEN to compact:
                    // compacting early is cheap, compacting late is a 400. `physical` is
                    // the raw estimate and decides whether a failure to compact is FATAL:
                    // a precautionary round that cannot fit must not kill a request that
                    // still fits, while a request that is genuinely over the window must
                    // never be sent. The old single number made those the same thing.
                    let physical =
                        context_used_tokens(&req_messages).saturating_add(wire_tool_tokens);
                    // v3.0 P2: publish the live window to the tool layer, so a
                    // `context_budget` call in THIS step reports the numbers of THIS
                    // request instead of a stale global guess.
                    {
                        let mut slot = self.window_state.write();
                        *slot = Some(crate::tools::context_window::WindowState {
                            used,
                            window: context_window,
                            steps,
                            max_steps: self.config.max_steps,
                        });
                    }
                    let mut thresholds = self.config.context_thresholds.or_default();
                    // v3.1.2: an explicitly configured compaction policy supplies the
                    // per-model pressure threshold (reference thresholdRatio semantics) for
                    // this route instead of the legacy fixed percentage ladder.
                    if compaction_engine.policy_configured() && context_window > 0 {
                        let policy_header = crate::token_meter::RequestEnvelope::new(
                            provider.id(),
                            provider.model(),
                        );
                        if let Ok(spec) =
                            compaction_engine.compact_spec_for(&policy_header, context_window, None)
                        {
                            let pct = (((spec.threshold_tokens as u128) * 100)
                                / (context_window as u128))
                                as usize;
                            let compact = pct.clamp(2, 99);
                            thresholds = crate::context_budget::Thresholds {
                                warn: (compact - 1).max(1),
                                compact,
                                reset: thresholds.reset.max(compact + 1).min(100),
                            };
                        }
                    }
                    if let Some(event) =
                        context_pressure_event_with(used, context_window, &thresholds)
                    {
                        self.emit(&event);
                    }
                    let pressure = crate::context_budget::pressure_with(
                        used,
                        &crate::context_budget::Budget::with_floor(context_window, floor),
                        &thresholds,
                    );
                    // v3.0 R11-B1: a round is DUE only when the pace allows it. The
                    // old rule stopped after the first round forever; this one allows
                    // several, one per COMPACTION_COOLDOWN_STEPS, up to the total the
                    // caller allows. A round that is not due is not an error - the
                    // request still fits (the threshold is 85% of the window, not
                    // 100%), so the turn carries on and re-checks next step.
                    // An over-window request ignores the pace: fitting is mandatory,
                    // pacing is only about how eagerly a still-fitting request is
                    // rewritten. The cap is never ignored.
                    let over_window = physical > context_window;
                    // v3.0.6 (model route): a real provider refusal forces ONE round
                    // regardless of the ladder and the pace. Our estimate said "this
                    // fits" and the provider disagreed, which is exactly the case the
                    // pre-flight pressure check cannot cover.
                    let compaction_due = force_compact
                        || (compactions < self.config.max_compactions_per_turn.max(1)
                            && (compactions == 0
                                || over_window
                                || steps.saturating_sub(last_compaction_step)
                                    >= COMPACTION_COOLDOWN_STEPS));
                    // v3.0.6 M1: a fold the MODEL asked for. It bypasses the pressure
                    // thresholds on purpose — the model decides at a subtask boundary,
                    // which is the whole point (AgentFold §3.3, HiAgent §3.2) — but not
                    // the per-turn cap, which exists so a runaway loop cannot fold on
                    // every step.
                    let mut model_checkpoint = self.model_checkpoint.lock().take();
                    if model_checkpoint.is_some()
                        && compactions >= self.config.max_compactions_per_turn.max(1)
                    {
                        tracing::warn!(
                        compactions,
                        cap = self.config.max_compactions_per_turn,
                        "a model-requested fold was dropped: this turn is at its compaction cap"
                    );
                        model_checkpoint = None;
                    }
                    // An explicit refusal (force_compact) is a fold whatever the
                    // pressure says — that is the whole point of the model-route path;
                    // a model-requested fold bypasses pressure and cadence the same way.
                    let folding_now = force_compact
                        || (pressure >= crate::context_budget::Pressure::Compact && compaction_due)
                        || model_checkpoint.is_some();
                    if folding_now {
                        // Reset is a FRESH window, not another pass at the same ceiling.
                        // A forced round (provider said "too big") takes the same road:
                        // the transcript we sent was rejected, so a summary must replace
                        // it rather than a trim at the margin. A model-requested fold is
                        // never a Reset: nothing said the window is full, only that a
                        // subtask ended.
                        let level = if force_compact
                            || (pressure == crate::context_budget::Pressure::Reset
                                && model_checkpoint.is_none())
                        {
                            CompactLevel::Reset
                        } else {
                            CompactLevel::Auto
                        };
                        // v1.4: the semantic hook layer sees the round on BOTH sides.
                        // The context is one per round, so the post call reports the
                        // same identity the pre call did, plus what the round did.
                        let mut compact_ctx = self.hook_context(
                            "",
                            &serde_json::json!({ "used": used, "window": context_window })
                                .to_string(),
                        );
                        if let Some(pre) = self
                            .run_hooks(crate::hooks_runtime::HookPoint::PreCompact, &compact_ctx)
                        {
                            if let Some(reason) = &pre.block_reason {
                                // Not honoured: dropping the round would leave the
                                // request over the window the round exists to restore.
                                tracing::warn!(
                                    reason = %reason,
                                    "pre_compact hook veto ignored; the budget still requires the round"
                                );
                            }
                        }
                        // v3.0 R2-A: compaction aims at what is actually reclaimable —
                        // the window MINUS the floor — never at the window itself.
                        // v3.0 R11-B1: and below the window, so the steps between two
                        // rounded rounds have somewhere to live (see compaction_target).
                        let target = compaction_target(context_window, floor);
                        let Some(target) = target else {
                            anyhow::bail!(
                            "Context window has no compressible space: window is {context_window} tokens, of which {floor} tokens are system prompt and tool declarations (non-compressible). Stopped without sending any request. Choose a model with a larger context window or reduce loaded tools.",
                            );
                        };
                        // v3.0 R11-B1: the round is allowed (checked above); note the
                        // step so the pace is measured from THIS round, not from zero.
                        compactions += 1;
                        last_compaction_step = steps;
                        // The forced round has been paid for; a second provider refusal
                        // must end the turn, not arm another round.
                        force_compact = false;
                        // v3.1.2: deterministic tool-result pruning runs once pressure
                        // qualifies, before range selection; the pruned transcript is
                        // what the summary planner folds.
                        if compaction_engine.prune_config().is_some() {
                            compaction_session.sync_from_messages(&messages, &[]);
                            match compaction_engine.prune_tool_results(&mut compaction_session) {
                                Ok(pr) if !pr.pruned.is_empty() => {
                                    tracing::info!(
                                        pruned = pr.pruned.len(),
                                        chars_removed = pr.chars_removed,
                                        "tool-result pruning applied before compaction"
                                    );
                                    messages = compaction_session.to_messages();
                                }
                                Ok(_) => {}
                                Err(e) => tracing::warn!(error = %e, "tool-result pruning skipped"),
                            }
                        }
                        // v3.0.6: the round carries the dead-end ledger into the
                        // checkpoint. A local counter would be erased here — the exact
                        // "context loss" failure MAST measures (FM-1.4).
                        let (compacted, report) = compact_messages_with_report_and_strategy(
                            &messages,
                            target,
                            crate::compact_policy::DEFAULT_KEEP_RECENT,
                            level,
                            Some(&strategy),
                        );
                        // v2.2: the ladder's rung and the folded count go on the log line,
                        // so an operator can see WHY this transcript lost what it lost.
                        tracing::info!(
                            steps = steps,
                            used = used,
                            window = context_window,
                            kept = compacted.kept,
                            summarized = compacted.summarized,
                            dropped = compacted.dropped,
                            truncated = compacted.truncated,
                            ladder_level = report.ladder_level,
                            folded = report.folded(),
                            ladder_fits = report.ladder_fits,
                            report = %report.summary(),
                            "context compaction applied"
                        );
                        // A round that reports "still does not fit" means the request
                        // we are about to build cannot be served. Sending it anyway is
                        // exactly the spin R2-A removes.
                        //
                        // v3.0.6: FATAL only when the request is genuinely over the
                        // window (`physical`, the raw estimate). A round this loop
                        // started because the CONSERVATIVE number crossed the threshold
                        // is precautionary: if the ladder cannot fold below its target
                        // the transcript still fits, so the turn carries on with a
                        // warning instead of dying on a guess.
                        if !report.ladder_fits && !over_window {
                            tracing::warn!(
                            used = used,
                            physical = physical,
                            window = context_window,
                            overflow_chars = report.ladder_overflow_chars,
                            "precautionary compaction could not fold below its target; the request still fits, continuing"
                        );
                        }
                        if !report.ladder_fits && over_window {
                            anyhow::bail!(
                                "Context window still exceeded after compaction: window is {context_window} tokens, non-compactable floor is {floor} tokens (overflow={} chars). Stopped without sending an over-window request. Choose a larger-window model or reduce loaded tools.",
                                report.ladder_overflow_chars,
                            );
                        }
                        messages = compacted.messages;
                        // v3.0.6 M1: when the MODEL asked for this fold, its four
                        // sections ARE the checkpoint. The deterministic ledger is
                        // appended so the files/decisions it collected survive into the
                        // next fold, which reads those sections back.
                        if let Some(checkpoint) = model_checkpoint.as_ref() {
                            let ledger = DecisionLedger::parse(
                                messages
                                    .iter()
                                    .find(|m| m.content.starts_with(COMPACT_MARKER))
                                    .map(|m| m.content.as_str())
                                    .unwrap_or(""),
                            );
                            let body = model_checkpoint_text(checkpoint, &ledger, report.folded());
                            for message in messages.iter_mut() {
                                if message.content.starts_with(COMPACT_MARKER) {
                                    message.content = body.clone();
                                    break;
                                }
                            }
                            tracing::info!(
                                kept_facts = checkpoint.must_keep.len(),
                                "context compaction: applied the MODEL's checkpoint"
                            );
                        }
                        // v3.0.6 M3: the checkpoint sits next to the newest turn, not at
                        // the head of the transcript (AgentFold §3.2: summaries + latest
                        // interaction; a fact buried at the front is the one forgotten).
                        let checkpoint_at = place_checkpoint_near_tail(
                            &mut messages,
                            crate::compact_policy::DEFAULT_KEEP_RECENT,
                        );
                        if let Some(at) = checkpoint_at {
                            tracing::debug!(
                                at,
                                total = messages.len(),
                                "context compaction: checkpoint placed near the tail"
                            );
                        }
                        compaction_session.sync_from_messages(&messages, &[]);
                        compact_ctx.args_json = serde_json::json!({
                            "used": used,
                            "window": context_window,
                            "kept": compacted.kept,
                            "summarized": compacted.summarized,
                            "dropped": compacted.dropped,
                            "truncated": compacted.truncated,
                            "tokens_after": report.tokens_after,
                        })
                        .to_string();
                        let _ = self
                            .run_hooks(crate::hooks_runtime::HookPoint::PostCompact, &compact_ctx);
                        // v3.0 R11-B3: the record a reader can check afterwards -
                        // WHICH step, how many tokens went away, how many stayed. The
                        // counts alone said what happened to the messages but never
                        // where in the turn it happened or how big it was.
                        self.emit(&LoopEvent::ContextCompacted {
                            step: steps as u64,
                            tokens_before: report.tokens_before as u64,
                            tokens_after: report.tokens_after as u64,
                            kept: compacted.kept,
                            summarized: compacted.summarized,
                            dropped: compacted.dropped,
                            reason: level.reason(),
                        });
                        // Rebuild the request from the compacted transcript; the wrap-up
                        // prompt is re-appended, never compacted.
                        let mut rebuild = messages.clone();
                        if is_last_step {
                            rebuild.push(ChatMessage::assistant(MAX_STEPS_PROMPT.to_string()));
                        }
                        req_messages = wire_messages(rebuild, context_window);
                    } else if physical > context_window {
                        // v3.0 R11-B1: the request is genuinely over the window and no
                        // round is due (the pace or the cap says so). THIS is the only
                        // case that stops the turn: an 85% transcript that is merely
                        // not due yet must still be sent.
                        //
                        // v3.0.6 (P1): judged on `physical`, not on `used`. `used`
                        // carries the 25% estimator margin, so a request that fits the
                        // window with room to spare was refused here — and the message
                        // quoted a number the provider would never have seen.
                        anyhow::bail!(
                            "Context window exceeded: window is {context_window} tokens, non-compactable floor is {floor} tokens, request is about {physical} tokens after {compactions} compactions. Stopped without sending an over-window request. Choose a larger-window model or reduce loaded tools."
                        );
                    }
                    // v3.1.2 (P2-4): the request that is actually about to be sent must
                    // fit its window; refusing here is local and names the numbers.
                    ensure_request_fits(&req_messages, context_window)?;

                    // P-bench task 1: names are captured before `tool_specs` moves into
                    // the request, so embedded-JSON recovery can validate tool names.
                    // v1.0.99: validate recovered names against the WHOLE registry, not
                    // just the wire subset. In search mode most tools are not on the
                    // wire, and a model that emits one by name must still be recoverable
                    // instead of being reported as "unknown tool".
                    let tool_names: Vec<crate::tool::ToolId> = {
                        let reg = self.tools.read();
                        let mut v: Vec<crate::tool::ToolId> =
                            reg.specs().iter().map(|s| s.name.clone()).collect();
                        v.sort();
                        v
                    };

                    // P-fix: take() consumes pending vision — an image is attached to
                    // exactly ONE request. Without this, the same image was re-sent on
                    // every subsequent step, burning tokens and confusing the model.
                    // `mem::take` leaves an empty Vec behind, so the one-shot semantics
                    // are unchanged.
                    let mut vision = std::mem::take(&mut pending_vision);
                    // v3.1.2: enforce the request image budget locally by marking the
                    // oldest retained occurrences offloaded; providers send their
                    // deterministic placeholder text instead of image bytes.
                    // v4.0.2: the request image budget applies to IMAGE parts only;
                    // audio/video attachments in the same slot are not images and must
                    // not be counted or replaced by the image-offload placeholder.
                    let image_positions: Vec<usize> = vision
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| {
                            crate::provider::mime_is_image(&v.mime) || v.mime.is_empty()
                        })
                        .map(|(i, _)| i)
                        .collect();
                    if !image_positions.is_empty() {
                        let all_surface = crate::token_meter::surface_images_from_vision(&vision);
                        let surface: Vec<_> = image_positions
                            .iter()
                            .map(|i| all_surface[*i].clone())
                            .collect();
                        if let Some(need) = crate::compaction_engine::image_offload_required_count(
                            &surface,
                            crate::compaction_engine::DEFAULT_MAX_INLINE_REQUEST_IMAGE_BYTES,
                            crate::compaction_engine::DEFAULT_MAX_IMAGES_PER_REQUEST,
                            crate::compaction_engine::DEFAULT_INLINE_IMAGE_OFFLOAD_BYTE_QUANTUM,
                            crate::compaction_engine::DEFAULT_IMAGE_OFFLOAD_COUNT_QUANTUM,
                        ) {
                            let mut left = need;
                            for idx in image_positions {
                                if left == 0 {
                                    break;
                                }
                                let v = &mut vision[idx];
                                if !v.offloaded {
                                    v.offloaded = true;
                                    left -= 1;
                                }
                            }
                            tracing::warn!(
                            offloaded = need,
                            "request image budget exceeded; oldest images replaced with placeholder text"
                        );
                        }
                    }
                    // v3.1.2 (P2-6): keep a copy for the provider-refusal retry below.
                    // That retry compacts and re-sends THIS step's request; without
                    // the pictures it would silently ask the model about a request it
                    // never saw.
                    let vision_for_retry = vision.clone();

                    // v3.2: agent/request waterfall — may adjust sampling controls,
                    // never provider/model/reasoning effort (fixed at step preparation).
                    let base_controls = crate::loop_state::RequestControls {
                        provider: self.config.provider_id.clone(),
                        model: provider.model().to_string(),
                        temperature: self.config.temperature,
                        max_tokens: self.config.max_tokens,
                        reasoning_effort: self.config.reasoning_effort.map(|e| format!("{e:?}")),
                    };
                    let controls = run_exs.run_request(base_controls.clone(), &mut |c| c);
                    if controls.provider != base_controls.provider
                        || controls.model != base_controls.model
                        || controls.reasoning_effort != base_controls.reasoning_effort
                    {
                        return Err(anyhow::anyhow!(
                        "agent/request proposed {}/{} effort {:?} after step preparation fixed {}/{} effort {:?}",
                        controls.provider,
                        controls.model,
                        controls.reasoning_effort,
                        base_controls.provider,
                        base_controls.model,
                        base_controls.reasoning_effort
                    ));
                    }

                    let req = ChatRequest {
                        model: provider.model().to_string(),
                        messages: req_messages,
                        tools: tool_specs,
                        max_tokens: controls.max_tokens,
                        temperature: controls.temperature,
                        // The reasoning flag is applied to EVERY model call when the
                        // user (or Auto) enabled it. A reasoning-capable model should
                        // use its reasoning on every turn, not just the first — the old
                        // `steps <= 1` cost gate silently disabled thinking during all
                        // tool-calling turns, which looked like "it stopped thinking".
                        reasoning: self.config.reasoning,
                        reasoning_effort: if consecutive_empty_length >= 2 {
                            Some(crate::config::ReasoningEffort::Low)
                        } else {
                            self.config.reasoning_effort
                        },
                        vision,
                    };

                    // Use the streaming path when available; fall back to a single-shot
                    // chunk list (default implementation of chat_stream does this).
                    let turn_start = answer.len();
                    // v3.2: durability checkpoint before the model request (fail-closed).
                    // A checkpoint failure prevents the provider call entirely.
                    if let Some(cb) = &self.on_before_request {
                        if let Err(e) = cb(steps as u32) {
                            return Err(anyhow::anyhow!(
                                "checkpoint before model request failed: {e}"
                            ));
                        }
                    }
                    // P35: retry the whole model turn on transient failures. A dropped
                    // SSE stream / timeout / 5xx mid-turn must NOT kill the task — we
                    // re-issue the exact same request with backoff. Non-retryable
                    // errors (auth, context overflow, etc.) fail immediately.
                    // P-fix (first frame): use the LIVE streaming variant so each chunk is
                    // forwarded to the UI the moment it arrives instead of after the
                    // whole response has streamed in.
                    //
                    // v1.0.104 (audit **C-01**): the turn is a TRANSACTION. Everything
                    // the provider streams lands in `turn_buf`; the buffer is committed
                    // to the run only when the stream finished cleanly. A retry — or a
                    // provider-side `StreamChunk::reset()` — DISCARDS it, so the same
                    // tool can no longer execute twice and the assistant message can no
                    // longer declare the same `tool_call_id` twice.
                    let turn_buf = std::cell::RefCell::new(TurnBuffer::default());
                    // v1.0.75: usage reported by THIS request (last chunk wins — some
                    // providers repeat the same totals on every chunk), and the wall
                    // clock spent inside the request, so tool execution never lands in
                    // the tokens/second denominator.
                    let mut call_usage: Option<TokenUsage> = None;
                    let call_started = Instant::now();
                    // v1.1.22: first token of THIS request, for TTFT.
                    let mut step_first_token: Option<u64> = None;
                    phase = AgentPhase::Requesting;
                    // v3.2: Request -> Streaming on the loop state machine.
                    if let Err(e) = machine.borrow_mut().begin_streaming() {
                        tracing::warn!(error = %e, "loop state machine rejected begin_streaming");
                        break;
                    }
                    self.emit_loop_state(&machine);
                    let ok = {
                        let agent = self;
                        let mut on_chunk = |chunk: &crate::provider::StreamChunk| {
                            // Cancel check between chunks so Stop takes effect promptly.
                            if agent.cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                return;
                            }
                            // v1.1.22: TTFT is the first visible OR reasoning token of
                            // this request. A tool-call-only chunk still counts: the
                            // model did produce a token the user's turn waited for.
                            if step_first_token.is_none()
                                && (!chunk.text.is_empty()
                                    || chunk.reflection.is_some()
                                    || !chunk.tool_calls.is_empty())
                            {
                                step_first_token = Some(call_started.elapsed().as_millis() as u64);
                            }
                            // v1.0.2 + v1.0.104 (audit C-01): a stream was interrupted /
                            // restarted. The provider is about to re-emit the WHOLE turn,
                            // so the partial turn must be DISCARDED — not appended to.
                            // 1.0.104 appended it, which duplicated the answer and the
                            // tool-call list (the same tool executed twice, and the
                            // follow-up request carried a duplicate `tool_call_id` →
                            // HTTP 400 on strict OpenAI-compatible providers).
                            if chunk.reset {
                                turn_buf.borrow_mut().clear();
                                if let Some(cb) = &agent.on_stream_reset {
                                    cb();
                                }
                                return;
                            }
                            let mut buf = turn_buf.borrow_mut();
                            if !chunk.text.is_empty() {
                                buf.text.push_str(&chunk.text);
                                if let Some(cb) = &agent.on_text_delta {
                                    cb(&chunk.text);
                                }
                            }
                            if let Some(r) = &chunk.reflection {
                                if !r.is_empty() {
                                    buf.reasoning.push_str(r);
                                    if let Some(cb) = &agent.on_reflection {
                                        cb(r);
                                    }
                                }
                            }
                            if let Some(u) = chunk.usage {
                                last_usage = Some(u);
                                call_usage = Some(u);
                            }
                            if let Some(tb) = &chunk.thinking {
                                // Order matters: the API replays these before the text
                                // and the tool_use blocks of the same turn.
                                buf.thinking_blocks.push(tb.clone());
                            }
                            if let Some(fr) = &chunk.finish_reason {
                                if !fr.is_empty() {
                                    buf.finish_reason = Some(fr.clone());
                                }
                            }
                            // v1.0.132: forward the EARLY "arguments are being written"
                            // signal before the complete call can arrive. A skeleton card
                            // is a hint; the authoritative call stays `tool_calls`.
                            for p in chunk.preparing.iter() {
                                if let Some(cb) = &agent.on_tool_preparing {
                                    cb(p.index, &p.name, p.args_bytes);
                                }
                            }
                            buf.tool_calls.extend(chunk.tool_calls.iter().cloned());
                        };
                        let (loop_turn, loop_step) = {
                            let m = machine.borrow();
                            (m.turn(), m.step())
                        };
                        match agent.chat_stream_with_retry(
                            &provider,
                            req,
                            &mut on_chunk,
                            &mut |evt| {
                                if let Some(cb) = &agent.on_model_retry {
                                    cb(evt);
                                }
                            },
                            &mut || {
                                // A new attempt starts from a clean slate: the partial
                                // turn of the failed attempt is thrown away.
                                turn_buf.borrow_mut().clear();
                            },
                            &run_exs,
                            &self.config.retry_policy,
                            &self.config.provider_id,
                            loop_turn,
                            loop_step,
                            &retry_notices,
                        ) {
                            Ok(ok) => ok,
                            Err(e) => {
                                // v1.0.11: a user Stop surfaces as a provider-level
                                // cancel error — propagate it verbatim so the runtime
                                // records "cancelled", not a fake retry exhaustion.
                                if cancel_effective(self)
                                    || e.to_string().contains("cancelled by user")
                                {
                                    cancelled = true;
                                    break;
                                }
                                // v3.0.6 (model route): the failure has a CLASS, and
                                // the class decides the next step. The two retry
                                // mechanisms (provider backoff, turn retry) are
                                // untouched: this only adds the third class and the
                                // advice, so a 401 no longer reads like a bad network.
                                let msg = e.to_string();
                                let triage = crate::provider_error::classify(&msg);
                                // v3.1.2: a provider image-limit failure is a durable
                                // surface repair (no model retry budget spent): mark
                                // the oldest retained occurrences offloaded and retry.
                                if let crate::compaction_engine::RequestFailure::ImageOffloadRequired { count } =
                                crate::compaction_engine::classify_request_failure(&msg)
                            {
                                if !image_offload_retried {
                                    let mut repaired = vision_for_retry.clone();
                                    let mut remaining = count;
                                    for v in repaired.iter_mut() {
                                        if remaining == 0 {
                                            break;
                                        }
                                        if !v.offloaded {
                                            v.offloaded = true;
                                            remaining -= 1;
                                        }
                                    }
                                    if remaining < count {
                                        image_offload_retried = true;
                                        pending_vision = repaired;
                                        tracing::warn!(
                                            steps = steps,
                                            offloaded = count - remaining,
                                            "provider requested image offload; retrying with oldest images omitted"
                                        );
                                        continue;
                                    }
                                }
                            }
                                if triage.class == crate::provider_error::Class::ContextOverflow {
                                    let max_retries = compaction_engine
                                        .max_overflow_retries_for(provider.id(), provider.model());
                                    let used_retries =
                                        compaction_engine.overflow_retries(&compaction_agent_key);
                                    if used_retries < max_retries {
                                        compaction_engine
                                            .note_overflow_retry(&compaction_agent_key);
                                        // Engine model-free prune first when the
                                        // transcript holds an over-budget tool result.
                                        compaction_session.sync_from_messages(&messages, &[]);
                                        if compaction_engine.prune_config().is_some() {
                                            if let Ok(pr) = compaction_engine
                                                .prune_tool_results(&mut compaction_session)
                                            {
                                                if !pr.pruned.is_empty() {
                                                    messages = compaction_session.to_messages();
                                                }
                                            }
                                        }
                                        overflow_retried = true;
                                        force_compact = true;
                                        // v3.1.2 (P2-6): the retry re-sends this step's images.
                                        pending_vision = vision_for_retry.clone();
                                        tracing::warn!(
                                            steps = steps,
                                            error = %msg,
                                            retry = used_retries + 1,
                                            max_retries = max_retries,
                                            "provider refused the request as over its context window; compacting and retrying this step"
                                        );
                                        continue;
                                    }
                                }
                                tracing::warn!(
                                    steps = steps,
                                    error = %msg,
                                    class = triage.class.as_str(),
                                    "model turn failed; stopping task with the classified next step"
                                );
                                return Err(anyhow::anyhow!(
                                    "{}",
                                    crate::provider_error::explain(&msg)
                                ));
                            }
                        }
                    };
                    // v1.0.104 (audit **C-01**): COMMIT the turn. Until the stream
                    // finished cleanly the buffer was the only place the turn lived;
                    // a retry could throw it away without leaving a trace in the run.
                    let committed = turn_buf.into_inner();
                    let mut committed = committed;
                    committed.dedupe_tool_calls();
                    // Separate TURNS with a newline — but only ONCE per turn.
                    // (This previously ran before EVERY streamed chunk, so a
                    // token-by-token stream accumulated as "H\ne\nl\nl\no", which
                    // mangled the persisted answer, split the [DONE] marker, and broke
                    // Markdown rendering.)
                    if !committed.text.is_empty() {
                        if turn_start > 0 && answer.len() == turn_start {
                            answer.push('\n');
                        }
                        answer.push_str(&committed.text);
                    }
                    // The tool calls of this turn, committed from the buffer.
                    let mut tool_calls: Vec<ModelToolCall> = committed.tool_calls;
                    // DeepSeek thinking mode + tools: we must echo this turn's
                    // chain-of-thought on later requests or the API returns 400.
                    let turn_reasoning: String = committed.reasoning;
                    // v1.0.117: Anthropic's signed blocks travel with the assistant
                    // message; dropping them turns the next tool request into a 400.
                    let turn_thinking: Vec<crate::provider::ThinkingBlock> =
                        committed.thinking_blocks;
                    // v1.0.57: provider-reported stop reason for THIS turn (e.g.
                    // "length" = the reply was truncated by the output limit).
                    let turn_finish_reason: Option<String> = committed.finish_reason;
                    // v3.0 R11-A: did THIS reply stop at the output-token limit?
                    // Computed once, here, because three places below must agree: the
                    // marker settle, the evidence settle and the truncation handler.
                    // They used to disagree - the evidence gate settled `Done` BEFORE
                    // anyone looked at the stop reason, so a half answer backed by a
                    // real file change ended the turn as a success.
                    let turn_truncated =
                        crate::provider::normalize_stop_reason(turn_finish_reason.as_deref())
                            .is_truncated();
                    turn_reply_truncated = turn_truncated;
                    // v1.0.75: fold this request into the turn totals. The clock is
                    // read here — after the stream ends, before any tool runs — so the
                    // denominator only ever contains model generation time.
                    generation_ms =
                        generation_ms.saturating_add(call_started.elapsed().as_millis() as u64);
                    model_calls += 1;
                    // v3.1.2: a successful assistant response starts a fresh overflow
                    // recovery sequence and clears the one-shot image repair latch.
                    compaction_engine.record_assistant_success(&compaction_agent_key);
                    image_offload_retried = false;
                    let call_out_tokens = match call_usage {
                        Some(u) => u.completion_tokens,
                        None => {
                            // No `usage` at all (local runtimes, some gateways). Count
                            // what actually left the model: visible text, reasoning
                            // text and tool-call arguments.
                            let text = &answer[turn_start.min(answer.len())..];
                            let args: String = tool_calls
                                .iter()
                                .map(|c| format!("{}{}", c.name, c.arguments))
                                .collect();
                            estimate_output_tokens(text)
                                + estimate_output_tokens(&turn_reasoning)
                                + estimate_output_tokens(&args)
                        }
                    };
                    total_completion_tokens =
                        total_completion_tokens.saturating_add(call_out_tokens);
                    if let Some(u) = call_usage {
                        total_prompt_tokens = total_prompt_tokens.saturating_add(u.prompt_tokens);
                        total_cache_read_tokens =
                            total_cache_read_tokens.saturating_add(u.cache_read_tokens);
                        total_cache_creation_tokens =
                            total_cache_creation_tokens.saturating_add(u.cache_creation_tokens);
                    }
                    // v1.1.22: the turn's TTFT is the FIRST request's first token, not
                    // the fastest later one.
                    if turn_ttft_ms == 0 {
                        if let Some(ms) = step_first_token {
                            turn_ttft_ms = ms;
                        }
                    }
                    if !ok {
                        // v1.0.11: Ok(false) also means "cancel seen mid-turn" — record
                        // cancellation instead of a fake retry exhaustion.
                        if cancel_effective(self) {
                            cancelled = true;
                            phase = AgentPhase::Cancelled;
                            ended_by = "cancel".to_string();
                            break;
                        }
                        tracing::warn!(
                            steps = steps,
                            "model turn failed after retries; stopping task with error"
                        );
                        return Err(anyhow::anyhow!(
                        "The model call still failed after multiple retries. Check your network/API quota and try again."
                    ));
                    }
                    // Session isolation (G3): a top-level agent stops only when ITS
                    // flag is set (per-session Stop goes through the kernel; global Stop
                    // cancels every session through the kernel too). Sub-agents also
                    // honour the shared registry so a parent Stop kills its children.
                    if cancel_effective(self) {
                        cancelled = true;
                        phase = AgentPhase::Cancelled;
                        ended_by = "cancel".to_string();
                    }
                    if cancelled {
                        break;
                    }

                    // P-fix: give the model its own reasoning history. Without this, the
                    // conversation is [system, user, user(tool results)...] and the model
                    // never sees what IT said or did on previous steps — it re-infers the
                    // whole state from bare tool results, which craters multi-step quality.
                    // We push the assistant text (turn-scoped) BEFORE tool results so the
                    // model sees: its plan → tool output → its next move.
                    //
                    // First, recover embedded JSON tool calls (weaker models) so the
                    // assistant message we push below can ECHO them — OpenAI protocol
                    // requires a `role=tool` message to follow an assistant message that
                    // declared those tool_calls (DeepSeek rejects it otherwise).
                    if tool_calls.is_empty() {
                        let pre = &answer[turn_start..];
                        let (embedded, cleaned) = extract_embedded_tool_calls(pre, &tool_names);
                        if !embedded.is_empty() {
                            answer = format!("{}{}", &answer[..turn_start], cleaned);
                            tool_calls = embedded;
                            tracing::info!(
                                n = tool_calls.len(),
                                "recovered embedded JSON tool calls from model text"
                            );
                        }
                    }

                    let turn_text: String = answer[turn_start..].to_string();
                    if !turn_truncated || !tool_calls.is_empty() || !turn_text.trim().is_empty() {
                        consecutive_empty_length = 0;
                    }
                    // P-fix: an assistant message MUST precede role=tool results even
                    // when the model emitted NO text (pure tool call) — DeepSeek rejects
                    // a tool message that does not follow an assistant.tool_calls echo.
                    if !turn_text.trim().is_empty() || !tool_calls.is_empty() {
                        let reasoning = if turn_reasoning.trim().is_empty() {
                            None
                        } else {
                            Some(turn_reasoning.clone())
                        };
                        if tool_calls.is_empty() {
                            messages.push(
                                ChatMessage::assistant(turn_text.clone())
                                    .with_reasoning(reasoning)
                                    .with_thinking_blocks(turn_thinking.clone()),
                            );
                        } else {
                            messages.push(
                                ChatMessage::assistant_with_tools(
                                    turn_text.clone(),
                                    tool_calls.clone(),
                                )
                                .with_reasoning(reasoning)
                                .with_thinking_blocks(turn_thinking.clone()),
                            );
                        }
                    } else if turn_truncated && !turn_reasoning.trim().is_empty() {
                        // v5.2.0 (P0): a length-truncated reply whose tokens all went
                        // into reasoning has empty content and no tool calls. Never
                        // leave it out of history or push an empty assistant bubble:
                        // put the preserved reasoning trace into assistant CONTENT so
                        // every wire template sees it on the next request.
                        let chars: Vec<char> = turn_reasoning.chars().collect();
                        let start = chars.len().saturating_sub(8_000);
                        let tail: String = chars[start..].iter().collect();
                        let preserved = format!(
                            "[Prior reasoning preserved from a reply cut off by the output token limit; use this progress directly instead of re-deriving it]\n{tail}"
                        );
                        messages.push(
                            ChatMessage::assistant(preserved)
                                .with_thinking_blocks(turn_thinking.clone()),
                        );
                    }

                    // P25 task 4: the final step already ran the wrap-up turn — the
                    // loop always ends here (TurnOutcome::MaxSteps), regardless of what
                    // the model emitted.
                    if is_last_step {
                        tracing::info!(
                            steps = steps,
                            "max_steps reached; graceful wrap-up turn complete"
                        );
                        outcome = TurnOutcome::MaxSteps;
                        phase = AgentPhase::Exhausted;
                        ended_by = "cap".to_string();
                        // v1.1 (G): the step budget ended the turn, not the model — the
                        // honest terminal is "needs input" (keep going), never "done".
                        claim = Terminal::NeedsInput;
                        turn_evidence.note(format!(
                        "step budget exhausted after {} steps; the task was not reported complete",
                        steps
                    ));
                        break;
                    }

                    // v1.0.104 (audit **C-02 / P0-4**): the completion marker is
                    // decided by the LINE-ANCHORED grammar in `crate::verdict` — the
                    // marker must be the LAST non-empty line of the reply. 1.0.104
                    // matched the token ANYWHERE, so `"the task is [done]"` and
                    // `"I will now output [DONE] as instructed."` both settled the run.
                    //
                    // v3.0.6: the marker is final either way. A tool-free reply settles
                    // here; a reply that carries the marker AND tool calls is refused
                    // and settles in the branch below (the marker used to be ignored so
                    // the calls could run and the loop could continue — the bug the
                    // user saw as "still working after DONE").
                    let verdict = crate::verdict::completion_verdict(&turn_text);
                    if verdict == crate::verdict::CompletionVerdict::Done
                        && tool_calls.is_empty()
                        && !turn_truncated
                    {
                        // v3.0 R14-A (D-01): the failure judgement comes FIRST. A turn
                        // whose only outcome was a refused write must not settle as a
                        // completion because the model printed the marker politely
                        // around the wreckage — the marker is a claim, and this claim is
                        // false.
                        if turn_evidence.has_unrecovered_failure() {
                            claim = crate::turn_outcome::tool_failure_terminal(
                                turn_evidence.as_evidence(),
                            );
                            outcome = TurnOutcome::Settled;
                            phase = AgentPhase::Failed;
                            ended_by = "tool_failure".to_string();
                            tracing::warn!(
                                steps = steps,
                                tool = %turn_evidence
                                    .as_evidence()
                                    .first_failure()
                                    .map(|f| f.tool.clone())
                                    .unwrap_or_default(),
                                "the only outcome of this turn was a failed tool call; settling as failed"
                            );
                            break;
                        }
                        outcome = TurnOutcome::Settled;
                        phase = AgentPhase::Settled;
                        ended_by = "marker".to_string();
                        // v1.1 (G): this is a CLAIM. `turn_outcome::classify` decides
                        // whether the evidence backs it — the marker alone no longer
                        // settles the turn as a success.
                        claim = Terminal::Done;
                        tracing::info!(
                            steps = steps,
                            "model emitted the terminal marker with no tool calls; settling"
                        );
                        break;
                    }
                    if verdict == crate::verdict::CompletionVerdict::Failed
                        || verdict == crate::verdict::CompletionVerdict::Blocked
                    {
                        // A terminal failure marker: the task is NOT complete, and the
                        // GUI must be able to tell "failed" from "completed".
                        outcome = TurnOutcome::Settled;
                        phase = AgentPhase::Failed;
                        ended_by = "verdict".to_string();
                        // v1.1 (G)/§5: both terminal failure markers collapse into
                        // Terminal::Blocked, and the model's own words become the note
                        // classify() checks for a stated blocker.
                        claim = Terminal::Blocked;
                        let stated: String = turn_text
                            .trim()
                            .lines()
                            .filter(|line| !line.trim().is_empty())
                            .take(4)
                            .collect::<Vec<_>>()
                            .join(" ");
                        let stated: String = stated.chars().take(400).collect();
                        turn_evidence.note(if stated.is_empty() {
                            if verdict == crate::verdict::CompletionVerdict::Failed {
                                "model reported FAILED without a reason".to_string()
                            } else {
                                "model reported BLOCKED without a reason".to_string()
                            }
                        } else if verdict == crate::verdict::CompletionVerdict::Failed {
                            format!("model reported FAILED: {stated}")
                        } else {
                            format!("model reported BLOCKED: {stated}")
                        });
                        let note = if verdict == crate::verdict::CompletionVerdict::Failed {
                            "\n\n[Close] The model reported that the task FAILED. The transcript above says why."
                        } else {
                            "\n\n[Close] The model reported that the task is BLOCKED. The transcript above says what blocks it."
                        };
                        answer.push_str(note);
                        if let Some(cb) = &self.on_text_delta {
                            cb(note);
                        }
                        tracing::info!(
                            steps = steps,
                            "model emitted a failure/blocked verdict; settling"
                        );
                        break;
                    }
                    // v3.0.6 (DONE is final): the completion marker is a TERMINAL claim,
                    // so a reply that carries it must not be followed by any more work.
                    //
                    // Before this branch existed, a reply that carried the marker *and*
                    // tool calls ran those calls and continued the loop: the model had
                    // said it was finished, and the harness then started another round
                    // and issued another model request. That is the "still working
                    // after saying [DONE]" symptom -- the marker was a line in the log,
                    //
                    // The contract now matches what the prompt tells the model: once the
                    // marker is the last line of a reply, the turn is over. The pending
                    // calls are REFUSED BY NAME in the transcript — never silently
                    // dropped, which was the v1.0.72 audit's P0-2 complaint — and the
                    // turn settles right here, so no second model request can happen.
                    if verdict == crate::verdict::CompletionVerdict::Done && !tool_calls.is_empty()
                    {
                        let refused: Vec<String> =
                            tool_calls.iter().map(|c| c.name.clone()).collect();
                        let names = refused.join(", ");
                        tracing::warn!(
                            steps = steps,
                            refused = refused.len(),
                            tools = %names,
                            "completion marker is final; refusing the pending tool calls instead of continuing"
                        );
                        turn_evidence.note(format!(
                        "refused {} tool call(s) requested after the completion marker: {names}",
                        refused.len()
                    ));
                        let note = format!(
                        "\n\n[Close] The model requested {} tool call(s) after writing the completion marker ({names}); all were refused. The completion marker is final: no tool runs and no further model request is made after it.",
                        refused.len()
                    );
                        answer.push_str(&note);
                        if let Some(cb) = &self.on_text_delta {
                            cb(&note);
                        }
                        if turn_evidence.has_unrecovered_failure() {
                            claim = crate::turn_outcome::tool_failure_terminal(
                                turn_evidence.as_evidence(),
                            );
                            phase = AgentPhase::Failed;
                            ended_by = "tool_failure".to_string();
                        } else {
                            claim = Terminal::Done;
                            phase = AgentPhase::Settled;
                            ended_by = "marker".to_string();
                        }
                        outcome = TurnOutcome::Settled;
                        break;
                    }

                    if tool_calls.is_empty() {
                        // v1.0.104 (audit **C-09**): this round produced no tool call
                        // at all — count it towards the idle budget.
                        idle_rounds += 1;
                        // ── v1.1 (G): evidence-backed termination ───────────────────
                        // The model wrote a visible answer, asked for no tool, and this
                        // run already holds BOTH halves of the turn_outcome proof: a
                        // real file change AND a command that exited 0. That is a Done
                        // claim the evidence stands behind — nudging for a [DONE] the
                        // model keeps not printing is exactly the blind continuation
                        // 1.1 removes. With no evidence the nudge path below is
                        // unchanged (an unbacked claim must not end a turn).
                        // v1.1.0 (review B1): ONE tool-free round is not proof the task
                        // is over. A model that wrote "a.txt is done; next I will edit
                        // b.txt" used to settle Done right there, half-finished. Require
                        // a nudge first: only the SECOND consecutive tool-free round may
                        // settle on evidence. Any tool call resets idle_rounds (see
                        // `idle_rounds = 0` on the tool path), so a working turn keeps
                        // going.
                        // v3.0 R11-A: a truncated reply is not a finished one, whatever
                        // evidence the run already holds. The truncation branch below
                        // continues it instead.
                        let zero_tool_impl =
                            tool_calls_total == 0 && looks_like_implementation(&input);
                        // Explicit [DONE] stays the normal stop signal. A turn that
                        // actually recorded side effects or commands (even with no
                        // passing check run) may also settle after two tool-free
                        // rounds; pure talk without any recorded work still follows
                        // the explicit-marker rule.
                        let has_recorded_work = turn_evidence.file_count() > 0
                            || !turn_evidence.as_evidence().commands.is_empty()
                            || !turn_evidence.as_evidence().verified_reads.is_empty();
                        if !turn_truncated
                        && !turn_evidence.has_unrecovered_failure()
                        && !zero_tool_impl
                        && has_recorded_work
                        && may_settle_on_evidence(idle_rounds, &turn_text)
                        {
                            tracing::info!(
                                steps = steps,
                                files = turn_evidence.file_count(),
                                "evidence-backed completion; settling without a [DONE] marker"
                            );
                            claim = Terminal::Done;
                            outcome = TurnOutcome::Settled;
                            phase = AgentPhase::Settled;
                            ended_by = "evidence".to_string();
                            break;
                        }
                        // ── Termination semantics (v1.0.57) ────────────────────────────
                        // The ONLY model-driven way to end a turn is the explicit [DONE]
                        // marker (handled immediately above). This block runs when the
                        // model produced NO tool calls AND NO [DONE]: by contract the
                        // turn is therefore NOT finished, so we always continue.
                        //
                        // There is intentionally NO intent word-list and NO nudge cap
                        // here. Both were brittle heuristics that could end a real task
                        // early: a text-only first turn settled instantly when the task
                        // wording missed the list, and six reasoning-only turns were
                        // silently "nudge-exhausted". The only safety endings are the
                        // max_steps wrap-up, a user cancel, the doom-loop/failure
                        // convergence, and the truncation cap below — all VISIBLE.
                        //
                        // A truncated turn (`finish_reason == "length"`) is not a
                        // finished answer either: auto-continue it, bounded.
                        if turn_truncated {
                            short_text_rounds = 0;
                            truncation_count += 1;
                            if turn_text.trim().is_empty() && tool_calls.is_empty() {
                                consecutive_empty_length += 1;
                            }
                            if truncation_count > TRUNCATION_CONTINUE_CAP
                                || consecutive_empty_length >= 3
                            {
                                // Cap reached — end with a VISIBLE note (never silent).
                                // v3.0 R11-A: the FIXED line. Same sentence in the UI
                                // and in history, so a truncated answer is never
                                // presented as a finished one.
                                let extra = if consecutive_empty_length >= 3 {
                                    " Three consecutive replies hit the output token limit during reasoning with no visible content, so automatic continuation stopped to avoid spinning in place. Lower reasoning effort or raise max_tokens to continue."
                                } else {
                                    ""
                                };
                                let note = format!(
                                    "\n\n[Close] {}{}",
                                    crate::turn_outcome::TRUNCATED_ANSWER_NOTE,
                                    extra
                                );
                                answer.push_str(&note);
                                if let Some(cb) = &self.on_text_delta {
                                    cb(&note);
                                }
                                outcome = TurnOutcome::Truncated;
                                phase = AgentPhase::Exhausted;
                                ended_by = "cap".to_string();
                                // v1.1 (G): the CAP stopped it, not the model.
                                claim = Terminal::NeedsInput;
                                if consecutive_empty_length >= 3 {
                                    turn_evidence.note(
                                        "circuit breaker: three consecutive finish=length replies had empty visible content",
                                    );
                                } else {
                                    turn_evidence.note(
                                        "output kept being truncated by the token limit; \
                                     the automatic continuation cap was reached",
                                    );
                                }
                                tracing::warn!(
                                steps = steps,
                                truncation_count = truncation_count,
                                "truncation continuation cap reached; stopping with a visible note"
                            );
                                break;
                            }
                            nudge_count += 1;
                            outcome = TurnOutcome::Nudged;
                            tracing::info!(
                                steps = steps,
                                truncation_count = truncation_count,
                                "finish_reason=length; auto-continuing the truncated turn"
                            );
                            let cut_reminder = if turn_text.trim().is_empty() {
                                if consecutive_empty_length >= 2 {
                                    "<system-reminder>Your previous reply hit the output token limit twice in a row without visible content. Stop long reasoning now. Give the result immediately: call a tool to write or edit the code right away, or give a short final answer.</system-reminder>"
                                } else {
                                    "<system-reminder>Your previous reply was cut off by the output token limit and produced no visible content. Do not repeat long reasoning. Give the result now: immediately call a tool to write the code or make the edit, or give a concise answer.</system-reminder>"
                                }
                            } else {
                                "<system-reminder>Your previous reply was cut off by the output token limit. Output only the remaining part concisely now without repeating what you already wrote. End with [DONE] only when the task is truly complete.</system-reminder>"
                            };
                            messages.push(ChatMessage::user(cut_reminder));
                            continue;
                        }

                        let reasoning_only =
                            turn_text.trim().is_empty() && !turn_reasoning.trim().is_empty();
                        let empty_turn = turn_text.trim().is_empty() && tool_calls_total == 0;
                        let visible_chars = turn_text.trim().chars().count();
                        let short_visible_reply = visible_chars > 0
                            && visible_chars < NO_PROGRESS_MIN_TEXT
                            && !zero_tool_impl
                            && !turn_evidence.has_unrecovered_failure();
                        if short_visible_reply {
                            short_text_rounds += 1;
                        } else {
                            short_text_rounds = 0;
                        }
                        if short_visible_reply && short_text_rounds >= 2 {
                            // v5.3.1 (B-05): the model already answered with
                            // visible text and ignored the one nudge. Settle on
                            // the answer as given; no false "no output" note.
                            tracing::info!(
                                steps = steps,
                                chars = visible_chars,
                                "short visible answer without [DONE]; settling after one nudge"
                            );
                            outcome = TurnOutcome::Settled;
                            phase = AgentPhase::Settled;
                            ended_by = "answered".to_string();
                            claim = Terminal::Done;
                            break;
                        }

                        nudge_count += 1;
                        outcome = TurnOutcome::Nudged;
                        tracing::info!(
                            steps = steps,
                            nudge = nudge_count,
                            zero_tool_impl = zero_tool_impl,
                            reasoning_only = reasoning_only,
                            reason = "no_done_marker_continue",
                            "no [DONE] from the model; continuing"
                        );
                        if reasoning_only {
                            messages.push(ChatMessage::user(
                            "<system-reminder>Your last turn contained only internal reasoning and no visible answer. Continue now: put the actual work or the final answer in your VISIBLE output, and end with [DONE] when the task is complete.</system-reminder>",
                        ));
                        } else if empty_turn {
                            messages.push(ChatMessage::user(
                            "<system-reminder>You produced no output last turn. Answer the user's question again, then end with [DONE] when done.</system-reminder>",
                        ));
                        } else if zero_tool_impl {
                            messages.push(ChatMessage::user(
                            "Start executing for real now: call tools to read files, run commands, or write code. Do not only give a plan. End with [DONE] when complete.",
                        ));
                        } else if crate::verdict::contains_marker(&turn_text) {
                            // v1.0.104 (audit **C-02**): the model wrote the marker but
                            // NOT alone on the final line. Say exactly what is wrong —
                            // a generic "keep going" nudge makes the model repeat the
                            // same mistake.
                            messages.push(ChatMessage::user(
                            "<system-reminder>Your reply contained the completion marker, but it was not alone on the final line. Put [DONE] alone on the LAST line of your next reply, with nothing after it and nothing else on that line.</system-reminder>",
                        ));
                        } else if idle_rounds >= self.config.max_idle_rounds {
                            // v1.0.104 (audit **C-09**): the model has spent several
                            // rounds talking without acting. Ask for the VERDICT — this
                            // is the escalation that turns an unbounded run into a
                            // bounded one.
                            messages.push(ChatMessage::user(
                            "<system-reminder>You have produced several rounds of text without calling a single tool, and the task is not done. Stop narrating. Either call the tools that do the work, or - if the task genuinely cannot be completed - say so and end with the failure marker [FAILED] (or [BLOCKED] when you are waiting on something external).</system-reminder>",
                        ));
                        } else {
                            messages.push(ChatMessage::user(
                            "<system-reminder>Continue if work remains; if you are finished or blocked, end with [DONE], [BLOCKED], or [FAILED] on the last line.</system-reminder>",
                        ));
                        }
                        // v1.0.104 (audit **C-09**): the hard convergence bound. After
                        // twice the idle budget the run ends VISIBLY — never silently,
                        // and never with a transcript that claims success.
                        if idle_rounds >= self.config.max_idle_rounds.saturating_mul(2) {
                            let note = "\n\n[Close] The model kept replying with text instead of acting, so the \
                                    run was stopped to avoid burning tokens without progress. Send a \
                                    message if you want it to continue.";
                            answer.push_str(note);
                            if let Some(cb) = &self.on_text_delta {
                                cb(note);
                            }
                            outcome = TurnOutcome::NoProgress;
                            phase = AgentPhase::Exhausted;
                            ended_by = "guard".to_string();
                            // v1.1 (G): a guard stop is not a completion — the turn
                            // needs the user to decide whether to continue.
                            claim = Terminal::NeedsInput;
                            turn_evidence.note(
                                "stopped by a convergence guard (no progress); \
                             the task was not reported complete",
                            );
                            tracing::warn!(
                                steps = steps,
                                idle_rounds = idle_rounds,
                                "idle-rounds convergence: ending the turn with a visible note"
                            );
                            break;
                        }
                        // v1.0.72 (audit P0-1): a round with no tool calls and no visible
                        // text (a reasoning-only or empty turn) is exactly the "idle
                        // spin" the report calls out. The nudge above tells the model
                        // what to do; this guard closes the run if it keeps doing it.
                        if no_progress.observe(false, turn_text.trim().chars().count(), 0, 0)
                            == RoundAction::Settle
                        {
                            let note = "\n\n[Close] Several rounds in a row produced neither tool calls nor any \
                                    visible output, so the run was stopped. Send a message if you \
                                    want it to continue.";
                            answer.push_str(note);
                            if let Some(cb) = &self.on_text_delta {
                                cb(note);
                            }
                            outcome = TurnOutcome::NoProgress;
                            phase = AgentPhase::Exhausted;
                            ended_by = "guard".to_string();
                            // v1.1 (G): a guard stop is not a completion — the turn
                            // needs the user to decide whether to continue.
                            claim = Terminal::NeedsInput;
                            turn_evidence.note(
                                "stopped by a convergence guard (no progress); \
                             the task was not reported complete",
                            );
                            tracing::warn!(
                                steps = steps,
                                "no-progress convergence (text-only rounds): ending the turn"
                            );
                            break;
                        }
                        continue;
                    }
                    // v1.0.72 (audit P0-1): the no-progress judge below needs this
                    // round's call count, but `tool_calls` is moved into
                    // `response_tool_calls` on the next line and drained during
                    // execution — capture it while it is still intact.
                    let round_tool_call_count = tool_calls.len();
                    let mut response_tool_calls = tool_calls;
                    // v1.0.104 (audit **C-09**): the model acted — the idle budget is
                    // refreshed. A real tool call also breaks any run of short
                    // text-only replies.
                    idle_rounds = 0;
                    short_text_rounds = 0;
                    // P1.1 (tool-name repair): a
                    // tool name that only differs by case is auto-repaired before
                    // execution. Genuinely unknown names fall through to a helpful
                    // error the model can recover from (see tool_missing_message).
                    {
                        let reg = self.tools.read();
                        for call in response_tool_calls.iter_mut() {
                            if !reg.has(&call.name) {
                                let lower = call.name.to_lowercase();
                                if reg.has(&lower) {
                                    tracing::warn!(from = %call.name, to = %lower, "repaired tool name case");
                                    call.name = lower;
                                }
                            }
                        }
                    }
                    // v1.0.104 (audit **C-04**): give every tool call in this round a
                    // UNIQUE identity. Two IDENTICAL calls (same tool, same arguments)
                    // used to share one id, so the frontend's
                    // `querySelector('.tool-card[data-call="…"]')` returned the FIRST
                    // match and the second card stayed in the ⏳ running state forever.
                    // The id is now `<run nonce>-<counter>[-<provider id>]`: unique
                    // within the round, unique within the run, and NEVER derived from
                    // the arguments.
                    let call_ids: Vec<String> = response_tool_calls
                        .iter()
                        .map(|c| self.mint_call_id(&c.id))
                        .collect();
                    phase = AgentPhase::Executing;
                    // v3.2: Streaming -> ToolBatch on the loop state machine.
                    if !response_tool_calls.is_empty() {
                        let batched = machine.borrow_mut().begin_tool_batch().is_ok();
                        if batched {
                            self.emit_loop_state(&machine);
                        }
                    }

                    // Execute requested tools and backfill results.
                    //
                    // NOTE: tool results are injected as OpenAI `role=tool` messages,
                    // echoed from the assistant.tool_calls declared above (OpenAI
                    // protocol; DeepSeek requires the assistant echo).
                    //
                    // P25 task 4: read-only tools run concurrently (scoped threads);
                    // results are keyed by original call index so the serial pass below
                    // emits them in the exact order the model requested. Mutating tools
                    // stay serial so journal snapshots and undo/trash tracking are safe.
                    let mut read_results: Vec<(usize, (bool, String))> = Vec::new();
                    // v3.0 R12-D: the read-only calls announced their start HERE.
                    //
                    // They run in the scoped block below, which is entered BEFORE the
                    // serial pass reaches its own start hook — so the hook fired after
                    // the tool had already finished, and the row appeared only once it
                    // was done (measured: a 3 s fetch produced its first card at 3.27 s,
                    // in the same flush as the finish). Announce the start before
                    // spawning, and remember the indices so the serial pass does not
                    // announce the same call twice.
                    let mut pre_started: Vec<usize> = Vec::new();
                    // v3.2 (agent loop parity): parallel scheduling moved into the
                    // serial pass below — a contiguous run of pipeline-declared
                    // parallel-safe calls starts at its own model index and runs
                    // through the bounded rolling pool; exclusive calls (or a dynamic
                    // downgrade) form barriers that drain the pool before they start.

                    // v1.0.104 (audit **C-03 / P1-7**): the wire contract is now
                    // MECHANICAL, not advisory. See the comment next to `wire_names`.
                    //
                    // The rule: a schema that never rode the wire cannot be guessed.
                    // If the registry knows the tool, the call still EXECUTES — the
                    // registry has the real spec, so arguments are validated against
                    // it — but the schema is loaded for the next request, and the miss
                    // is counted. Refusing a call the tool can serve would be the very
                    // "got dumber" failure this finding describes.
                    // R24-C: the notes this run wants the model to read are collected
                    // here and appended AFTER the tool results they are about. A note
                    // pushed BETWEEN an assistant's tool_calls and their answers
                    // breaks the pair, and a strict provider (DeepSeek) rejects the
                    // WHOLE request with 400 "insufficient tool messages following
                    // tool_calls message" - the turn dies on the next request.
                    let mut reminders: Vec<ChatMessage> = Vec::new();
                    for (idx, call) in response_tool_calls.iter().enumerate() {
                        // v1.0.104 (audit C-04): this call's unique identity.
                        let call_id = call_ids[idx].clone();
                        // ── v3.2 (agent loop parity): bounded rolling parallel group ──
                        // The pipeline classification (ToolRegistry::execution_mode,
                        // fail-closed) decides membership. A contiguous run of
                        // parallel-safe calls starting at this index runs through the
                        // scheduler; exclusive calls and dynamic downgrades are left to
                        // the serial pass below as barriers. Results are stored by
                        // model index so the serial bookkeeping still commits in order.
                        if !read_results.iter().any(|(i, _)| *i == idx) {
                            let head_safe = {
                                let reg = self.tools.read();
                                reg.concurrency_class(&call.name, &call.arguments)
                                    == crate::tool_scheduler::ConcurrencyClass::Parallel
                                    && crate::safety::classify_with_rule(
                                        &call.name,
                                        &call.arguments,
                                        &self.config.cwd,
                                    )
                                    .0 != crate::safety::RiskLevel::Blocked
                            };
                            if head_safe {
                                let mut group: Vec<crate::tool_scheduler::ScheduledCall> =
                                    Vec::new();
                                let mut p = idx;
                                while p < response_tool_calls.len() {
                                    let c = &response_tool_calls[p];
                                    let safe = {
                                        let reg = self.tools.read();
                                        reg.concurrency_class(&c.name, &c.arguments)
                                            == crate::tool_scheduler::ConcurrencyClass::Parallel
                                            && crate::safety::classify_with_rule(
                                                &c.name,
                                                &c.arguments,
                                                &self.config.cwd,
                                            )
                                            .0 != crate::safety::RiskLevel::Blocked
                                    };
                                    if !safe {
                                        break;
                                    }
                                    group.push(crate::tool_scheduler::ScheduledCall {
                                        index: p,
                                        call_id: call_ids[p].clone(),
                                        name: c.name.clone(),
                                        arguments: c.arguments.clone(),
                                    });
                                    p += 1;
                                }
                                let max_parallel = self.config.max_parallel_tool_calls.max(1);
                                let cancel_for_sched = {
                                    let flag = self.cancel_flag.clone();
                                    let sub = is_sub_agent;
                                    move || {
                                        flag.load(std::sync::atomic::Ordering::Relaxed)
                                        || (sub && crate::process_registry::is_cancel_requested_here())
                                    }
                                };
                                let started_idx = std::sync::Mutex::new(Vec::<usize>::new());
                                let task_for_group = self.config.task_id.clone();
                                let (tool_turn, tool_step) = {
                                    let m = machine.borrow();
                                    (m.turn(), m.step())
                                };
                                let log_for_tools = self.loop_log.clone();
                                let on_start = |sc: &crate::tool_scheduler::ScheduledCall| {
                                    let args_json =
                                        serde_json::to_string(&sc.arguments).unwrap_or_default();
                                    if let Some(cb) = &self.on_tool_start {
                                        cb(&sc.call_id, &sc.name, &args_json);
                                    }
                                    log_for_tools.append(crate::loop_log::LoopRecord::ToolCall {
                                        turn: tool_turn,
                                        step: tool_step,
                                        call_id: sc.call_id.clone(),
                                        name: sc.name.clone(),
                                        arguments: args_json,
                                    });
                                    turn_clock.set_tool(&sc.name);
                                    started_idx
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .push(sc.index);
                                };
                                let on_finish =
                                |_sc: &crate::tool_scheduler::ScheduledCall,
                                 _o: &crate::tool_scheduler::CallOutcome| {};
                                let hooks = crate::tool_scheduler::BatchHooks {
                                    on_start: &on_start,
                                    on_finish: &on_finish,
                                };
                                let classify = |sc: &crate::tool_scheduler::ScheduledCall| {
                                    self.tools.read().concurrency_class(&sc.name, &sc.arguments)
                                };
                                let body = |sc: &crate::tool_scheduler::ScheduledCall| {
                                    crate::journal::set_current_task(&task_for_group);
                                    if crate::process_registry::is_task_cancel_requested() {
                                        return crate::tool_scheduler::CallOutcome::failure(
                                            "cancelled",
                                        );
                                    }
                                    // v3.2: fail-closed durability checkpoint before the
                                    // tool body runs (session-events on_before_tool). A
                                    // failure skips the body entirely and answers with an
                                    // error result; the tool never runs.
                                    if let Some(cb) = &self.on_before_tool {
                                        let args_json = serde_json::to_string(&sc.arguments)
                                            .unwrap_or_default();
                                        if let Err(e) = cb(&sc.call_id, &sc.name, &args_json) {
                                            return crate::tool_scheduler::CallOutcome::failure(format!(
                                            "Error: checkpoint before tool dispatch failed: {e}; the tool was not executed"
                                        ));
                                        }
                                    }
                                    match self.run_tool_hooked(
                                        &sc.name,
                                        sc.arguments.clone(),
                                        &sc.call_id,
                                    ) {
                                        Ok((ok, content)) => {
                                            if ok {
                                                crate::tool_scheduler::CallOutcome::success(content)
                                            } else {
                                                crate::tool_scheduler::CallOutcome::failure(content)
                                            }
                                        }
                                        Err(e) => {
                                            let msg = e.to_string();
                                            if msg.contains("Tool not found") {
                                                crate::tool_scheduler::CallOutcome::failure(
                                                    self.tool_missing_message(&sc.name),
                                                )
                                            } else {
                                                crate::tool_scheduler::CallOutcome::failure(
                                                    format!("Error: {}", friendly_error(&e)),
                                                )
                                            }
                                        }
                                    }
                                };
                                match crate::tool_scheduler::execute_tool_batch(
                                    &group,
                                    &classify,
                                    max_parallel,
                                    &cancel_for_sched,
                                    &body,
                                    Some(&hooks),
                                ) {
                                    Ok(outcome) => {
                                        pre_started.extend(
                                            started_idx
                                                .into_inner()
                                                .unwrap_or_else(|e| e.into_inner()),
                                        );
                                        for res in &outcome.results {
                                            if res.outcome.panicked {
                                                let detail = res
                                                    .outcome
                                                    .content
                                                    .split("panicked: ")
                                                    .nth(1)
                                                    .and_then(|s| {
                                                        s.split("). The file system").next()
                                                    })
                                                    .unwrap_or("unknown panic")
                                                    .to_string();
                                                tool_panicked = Some(format!(
                                                    "a tool panicked while running: {detail}"
                                                ));
                                            }
                                            read_results.push((
                                                res.index,
                                                (res.outcome.ok, res.outcome.content.clone()),
                                            ));
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, "tool scheduler rejected batch");
                                    }
                                }
                            }
                        }
                        // v3.0.3 F5.2: the heartbeat says which tool is running, so a
                        // 10-minute line answers "what is it doing" and not just "alive".
                        turn_clock.set_tool(&call.name);
                        if !wire_names.iter().any(|n| n == &call.name) {
                            self.mark_loaded(&call.name);
                            // An unknown name is a hallucination, not a lazy load: the
                            // existing unknown-tool path below answers it with the real
                            // catalogue. Only count a miss when the tool DOES exist.
                            if self.tools.read().has(&call.name) {
                                schema_misses += 1;
                                tracing::info!(
                                    tool = %call.name,
                                    "tool schema was withheld; executed via the registry and loaded for the next request"
                                );
                            }
                        }
                        if self.cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            cancelled = true;
                            // Answer every call this round declared but will never run.
                            // Breaking here used to leave `assistant.tool_calls` with no
                            // reply, and the user's next message rebuilt the request from
                            // that history → HTTP 400, permanently, for the session.
                            answer_skipped(
                                &mut messages,
                                &response_tool_calls[idx..],
                                "the turn was stopped before this call ran.",
                            );
                            break;
                        }
                        let args_json = serde_json::to_string(&call.arguments).unwrap_or_default();

                        // P16: absolute protection — Close's own data directory is
                        // silently refused. Everything else is self-policed by the model
                        // via ask_user (no more mechanical confirmation).
                        //
                        // v3.1.1 (P1-2): this gate is NOT an approval gate, so Plan
                        // (read-only) mode must not skip it: close.db / journal reads
                        // are blocked there exactly like in Build mode.
                        {
                            let (risk, rule_id) = crate::safety::classify_with_rule(
                                &call.name,
                                &call.arguments,
                                &self.config.cwd,
                            );

                            if risk == crate::safety::RiskLevel::Blocked {
                                // A blocked call MUST still be answered with a `role=tool`
                                // message tied to this assistant.tool_calls id. Pushing a
                                // plain user message here leaves the tool_call unpaired and
                                // strict OpenAI-compatible providers (DeepSeek) reject the
                                // ENTIRE next request with HTTP 400 ("An assistant message
                                // with 'tool_calls' must be followed by tool messages
                                // responding to each 'tool_call_id'").
                                messages.push(ChatMessage::tool(
                                    call.id.clone(),
                                    call.name.clone(),
                                    format!(
                                        "[blocked] The tool call to '{name}' targets Close's own \
                                     journal/trash/database. This is forbidden and cannot be \
                                     overridden. Do not attempt to bypass this.",
                                        name = call.name
                                    ),
                                ));
                                tracing::warn!(tool = %call.name, rule = ?rule_id, "blocked: close-data protection");
                                // v1.1 (G): the command never ran — record it as skipped
                                // so a blocked test run can never look like a pass.
                                turn_evidence.record_command(command_run_for(
                                    &call.name,
                                    &call.arguments,
                                    false,
                                    "",
                                    true,
                                ));
                                if let Some(cb) = &self.on_blocked {
                                    let summary: String = args_json.chars().take(120).collect();
                                    cb(
                                        &call.name,
                                        &summary,
                                        "close-data protection: cannot be overridden",
                                    );
                                }
                                continue;
                            }
                        }

                        let tool_args = call.arguments.clone();

                        // P22 task 3: Doom Loop breaker — if this tool call repeats a
                        // pattern (same call 3x in a row, or an A-B-A-B cycle), reject it
                        // outright. Read-only tools are exempt (legitimate re-reads).
                        let mut rejected = false;
                        // P31: doom-loop detection focuses on REPEATED MUTATION (writing
                        // the same file over and over) — the true signature of a stuck
                        // loop. Re-running python_exec / cargo_exec with the same
                        // command is legitimate test/verify iteration (fix → rerun →
                        // verify), so those are exempt from the cycle breaker.
                        if matches!(
                            call.name.as_str(),
                            "write_file" | "edit_file" | "delete_file"
                        ) {
                            let last3: Vec<&(String, String)> =
                                recent_calls.iter().rev().take(3).collect();
                            let same3 = last3.len() == 3
                                && last3.iter().all(|c| c.0 == call.name && c.1 == args_json);
                            let cycle = recent_calls.len() >= 3
                                && recent_calls[recent_calls.len() - 2].0 == call.name
                                && recent_calls[recent_calls.len() - 2].1 == args_json
                                && recent_calls[recent_calls.len() - 1].0
                                    == recent_calls[recent_calls.len() - 3].0
                                && recent_calls[recent_calls.len() - 1].1
                                    == recent_calls[recent_calls.len() - 3].1;
                            if same3 || cycle {
                                tracing::warn!(tool = %call.name, "doom loop detected; rejecting repeat call");
                                if let Some(cb) = &self.on_blocked {
                                    cb(&call.name, "repeat call rejected", "doom_loop");
                                }
                                doom_rejections += 1;
                                // Answer with a `role=tool` message (not a user message) so
                                // the assistant.tool_calls stays paired — otherwise strict
                                // providers (DeepSeek) 400 the next request.
                                // v3.0.6: hand over what has already been tried, so
                                // "change strategy" is actionable and not a slogan. The
                                // ledger is fed by the same run, read-only calls too.
                                let tried_note = match loop_guard.tried() {
                                    [] => String::new(),
                                    tried => format!("\nAlready tried: {}.", tried.join("; ")),
                                };
                                messages.push(ChatMessage::tool(
                                call.id.clone(),
                                call.name.clone(),
                                format!(
                                    "Doom loop detected: you keep repeating the same write operation with no progress. Change strategy, use a different tool, or call ask_user to ask the user for help. If the task truly cannot continue, give a closing summary conclusion.{tried_note}"
                                ),
                            ));
                                rejected = true;
                            }
                        }
                        // v3.0.6: the dead-end gate. A call whose (tool, canonical
                        // arguments) already failed FAILURE_THRESHOLD times in this
                        // epoch does not run again — it is answered with the recorded
                        // reason and the concrete alternative. This is the difference
                        // between "advise a strategy change" and "require one".
                        // Once the ledger has concluded, no call in this batch may run:
                        // the remaining ones are answered as skipped so the assistant's
                        // tool_calls stay paired (strict providers 400 otherwise), and
                        // the loop closes after the batch.
                        if strategy_stop.is_some() {
                            answer_skipped(
                                &mut messages,
                                &response_tool_calls[idx..],
                                "the strategy ledger concluded this turn before this call ran.",
                            );
                            break;
                        }
                        match strategy.gate(&call.name, &call.arguments) {
                            crate::strategy::Gate::Run => {}
                            crate::strategy::Gate::Refuse { message, concluded } => {
                                tracing::warn!(
                                    tool = %call.name,
                                    switches = strategy.switches(),
                                    "strategy gate refused a recorded dead end"
                                );
                                messages.push(ChatMessage::tool(
                                    call.id.clone(),
                                    call.name.clone(),
                                    message,
                                ));
                                if concluded {
                                    strategy_stop = Some(strategy.conclusion());
                                    answer_skipped(
                                    &mut messages,
                                    &response_tool_calls[idx + 1..],
                                    "the strategy ledger concluded this turn before this call ran.",
                                );
                                    break;
                                }
                                continue;
                            }
                        }
                        if rejected {
                            if doom_rejections >= 2 {
                                tracing::warn!(tool = %call.name, "doom loop repeated rejections; ending turn");
                                // Same reason as the cancel exit above: the calls after
                                // this one stay unanswered, and an unanswered call makes
                                // the next request 400 on strict providers.
                                answer_skipped(
                                    &mut messages,
                                    &response_tool_calls[idx + 1..],
                                    "the turn ended before this call ran.",
                                );
                                // v3.1.2 (P2-2): `break` only leaves the for(call)
                                // loop; flag the round so the while loop closes too.
                                doom_stop = true;
                                break;
                            }
                            continue;
                        }
                        // M3: count a tool call only once it passes the blocked and
                        // doom-loop gates — rejected calls must not inflate the total
                        // that feeds the fabricated-report detection.
                        tool_calls_total += 1;
                        // Record test-file writes only so a failing test run below can
                        // explain test-vs-code failure attribution (no completion gate).
                        if matches!(call.name.as_str(), "write_file" | "edit_file" | "delete_file") {
                            if let Some(path) = call.arguments.get("path").and_then(|v| v.as_str()) {
                                let fname = std::path::Path::new(path)
                                    .file_name()
                                    .map(|f| f.to_string_lossy().to_lowercase())
                                    .unwrap_or_default();
                                if fname.starts_with("test_")
                                    || fname.ends_with("_test")
                                    || fname.contains(".test.")
                                    || fname == "test"
                                {
                                    tests_written = true;
                                }
                            }
                        }
                        // v1.0.72 (audit P0-1): a call is a duplicate when the exact
                        // (tool, args) pair already ran this turn. Only duplicate-only
                        // rounds count as unproductive, so reading NEW files stays
                        // progress.
                        let call_was_duplicate = recent_calls
                            .iter()
                            .any(|c| c.0 == call.name && c.1 == args_json);
                        if call_was_duplicate {
                            round_duplicate_calls += 1;
                        }
                        recent_calls.push((call.name.clone(), args_json.clone()));
                        if recent_calls.len() > 8 {
                            recent_calls.remove(0);
                        }

                        // The tool row must exist BEFORE a card can be clicked: the
                        // persisted row (not an SSE event) is the card's data source.
                        // This is why the start hook moved above the gate in 1.0.126.
                        if let Some(cb) = &self.on_tool_start {
                            // A read-only call already announced itself when its
                            // parallel block started; announcing again would persist a
                            // second row for one call.
                            if !pre_started.contains(&idx) {
                                cb(&call_id, &call.name, &args_json);
                            }
                        }
                        if !pre_started.contains(&idx) {
                            // v3.2: durable tool/call fact for serial (exclusive) calls;
                            // parallel groups record theirs from the scheduler's
                            // model-ordered on_start hook.
                            let (lt, ls) = {
                                let m = machine.borrow();
                                (m.turn(), m.step())
                            };
                            self.loop_log.append(crate::loop_log::LoopRecord::ToolCall {
                                turn: lt,
                                step: ls,
                                call_id: call_id.clone(),
                                name: call.name.clone(),
                                arguments: args_json.clone(),
                            });
                        }

                        // v1.0.126: the approval gate. A high-risk call PARKS inside
                        // this call until the card is clicked, then continues and
                        // returns the REAL result — or returns "[user denied] …".
                        // There is no token and no second model call.
                        if !self.config.read_only {
                            match self.intercept_gate(
                                &call.name,
                                &call.arguments,
                                &args_json,
                                &call_id,
                                &mut gate_state,
                            ) {
                                crate::intercept::Gate::Allow => {}
                                crate::intercept::Gate::Answer { result, status } => {
                                    // Finish the row the start hook just persisted. The
                                    // model reads a normal tool result; the user sees a
                                    // red card with the same text.
                                    if let Some(cb) = &self.on_tool {
                                        cb(&call_id, &call.name, &args_json, status, 0, &result);
                                    }
                                    // v1.1 (G): refused by the gate — the command was
                                    // NOT run, so it is skipped, not passed.
                                    turn_evidence.record_command(command_run_for(
                                        &call.name,
                                        &call.arguments,
                                        false,
                                        "",
                                        true,
                                    ));
                                    messages.push(ChatMessage::tool(
                                        call.id.clone(),
                                        call.name.clone(),
                                        result,
                                    ));
                                    continue;
                                }
                            }
                            // v3.0.6: a judge timeout is decided by the deterministic
                            // table. Report it once per call so the user can see that
                            // this was a TABLE decision, not a model judgement — the
                            // whole point is that the gate stopped being silent about
                            // the difference.
                            if let Some(note) = gate_state.take_fallback() {
                                if let Some(sink) = &self.on_event {
                                    sink(
                                        &crate::event::LoopEvent::JudgeFallback {
                                            tool: note.tool.clone(),
                                            decision: note.decision().to_string(),
                                            category: note.category.to_string(),
                                            timeout_ms: note.timeout_ms,
                                        }
                                        .to_json(),
                                    );
                                }
                            }
                        }

                        let start_tool = Instant::now();

                        // Journal: before MUTATING tools only (read-only tools change
                        // nothing). We snapshot metadata for change detection and back
                        // up ONLY the specific files the tool targets — never the whole
                        // directory (bulk dir copies caused run-away journal growth).
                        let mutates = is_side_effecting(&call.name);
                        let journal =
                            self.config.journal_enabled && !self.config.task_id.is_empty();
                        // v3.0.6 (D-01/D-02): the ledger scope comes from what this call
                        // actually changes, through two channels - never from the tool
                        // argument NAMES (apply_patch has only a patch, run_shell only a
                        // command line, so name-derived scope watched nothing at all).
                        //
                        //   DECLARED: the writer reports each path it is about to write
                        //   (journal::note_write, drained after the call).
                        //   OBSERVED: for a tool that starts a program, the delta of a
                        //   recursive, metadata-only index of the directory it runs in.
                        let cwd = Path::new(&self.config.cwd).to_path_buf();
                        let target_files = crate::journal::arg_target_files(&call.arguments);
                        let exec_scope =
                            crate::journal::exec_scope_dirs(&call.name, &call.arguments, &cwd);
                        let snapshot_before = if journal && mutates {
                            // v3.0.6 (D-04): the before side of the OBSERVED channel keeps
                            // the bytes of small files. A shell command's targets are
                            // unknown until it has run, so without this capture a change
                            // could be noticed but never undone - which is exactly what
                            // `close undo` reported for a `sed -i`/`python -c` edit.
                            let index = exec_scope
                                .as_ref()
                                .map(|dirs| crate::journal::index_tree_with_pre_images(dirs));
                            let jdir = crate::journal::journal_dir(&self.config.task_id);
                            let report =
                                crate::journal::backup_paths_report_detailed(&target_files, &jdir);
                            // Start the per-call recorder, then attribute every declared
                            // path to the call about to run, with the state it has NOW
                            // (before the write) - that is what makes the entry a fact
                            // instead of a later guess. A path we hold no pre-image for
                            // and that already existed is NOT declared: calling it
                            // declared would promise an undo the journal cannot perform.
                            crate::journal::begin_call_writes();
                            for p in &target_files {
                                let existed = p.exists();
                                let backup = report
                                    .backups
                                    .iter()
                                    .find(|(orig, _)| crate::path_policy::same_file(orig, p))
                                    .map(|(_, b)| b.clone());
                                if existed && backup.is_none() {
                                    continue;
                                }
                                crate::journal::note_write(p, existed, backup, "declared");
                            }
                            tracing::info!(
                                tool = %call.name,
                                indexed = index.as_ref().map(|i| i.entries_seen).unwrap_or(0),
                                index_dirs = index.as_ref().map(|i| i.dirs_seen).unwrap_or(0),
                                index_complete = index.as_ref().map(|i| i.complete).unwrap_or(true),
                                index_ms = index.as_ref().map(|i| i.elapsed_ms).unwrap_or(0),
                                declared = target_files.len(),
                                "journal scope"
                            );
                            Some((index, report, exec_scope, cwd))
                        } else {
                            None
                        };

                        // P25 task 4: use the pre-computed concurrent result for
                        // read-only calls; everything else (and panic recovery) runs
                        // serially here.
                        let result = read_results
                        .iter()
                        .find(|(i, _)| *i == idx)
                        .map(|(_, r)| r.clone())
                        .unwrap_or_else(|| {
                            // v3.2: fail-closed durability checkpoint before the
                            // tool body runs. A failure skips the body entirely and
                            // answers with an error result; the tool never runs.
                            if let Some(cb) = &self.on_before_tool {
                                if let Err(e) = cb(&call_id, &call.name, &args_json) {
                                    return (
                                        false,
                                        format!(
                                            "Error: checkpoint before tool dispatch failed: {e}; the tool was not executed"
                                        ),
                                    );
                                }
                            }
                            // v1.0.81: isolate tool panics. Only `spawn_agent` and
                            // the dynamic-tool host used `catch_unwind`; a panic in
                            // any other tool (an index bug in a parser, an
                            // unexpected `unwrap`) unwound straight out of the turn,
                            // so the UI sat on "running" forever with no error
                            // event. Convert it into an ordinary tool failure the
                            // model can see and recover from.
                            let tool_name = call.name.clone();
                            // v1.0.125: `tool_args`, not the raw arguments — the
                            // confirmation token never reaches the tool.
                            let args = tool_args.clone();
                            let fork_brief = if matches!(
                                tool_name.as_str(),
                                "spawn_agent" | "fork_agent" | "delegate_external_agent"
                            ) {
                                crate::tools::spawn_agent::brief_from_messages(&input, &messages)
                            } else {
                                String::new()
                            };
                            let _fork_guard = crate::tools::spawn_agent::ParentBriefGuard::install(fork_brief);
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                self.run_tool_hooked(&tool_name, args, &call_id)
                            })) {
                                Ok(Ok(r)) => r,
                                Ok(Err(e)) => {
                                    let msg = e.to_string();
                                    if msg.contains("Tool not found") {
                                        (false, self.tool_missing_message(&call.name))
                                    } else {
                                        (false, format!("Error: {}", friendly_error(&e)))
                                    }
                                }
                                Err(panic) => {
                                    let detail = panic_message(&panic);
                                    tool_panicked = Some(format!(
                                        "a tool panicked while running: {detail}"
                                    ));
                                    (
                                        false,
                                        format!(
                                            // v3.0 R3-B: the word "panicked" is what the
                                            // failure classifier reads to put this failure in the
                                            // tool stage; "crashed" is what the transcript has
                                            // always said, and existing tests pin it.
                                            "Error: the `{}` tool crashed (panicked: {detail}). The file system and the \
                                             conversation are intact. Retry with different arguments, or use a \
                                             different tool.",
                                            call.name
                                        ),
                                    )
                                }
                            }
                        });

                        // v3.2: durable tool/result fact (model order; covers both the
                        // serial body and a scheduler-resolved parallel outcome).
                        {
                            let (lt, ls) = {
                                let m = machine.borrow();
                                (m.turn(), m.step())
                            };
                            self.loop_log
                                .append(crate::loop_log::LoopRecord::ToolResult {
                                    turn: lt,
                                    step: ls,
                                    call_id: call_id.clone(),
                                    name: call.name.clone(),
                                    ok: result.0,
                                    content: result.1.clone(),
                                });
                        }

                        // P12 task 3: surface a sub-agent report as an artifact card.
                        if call.name == "spawn_agent" {
                            if let Some(cb) = &self.on_subagent_report {
                                if let Some(path) = extract_report_path(&result.1) {
                                    cb(&path, "sub-agent report");
                                }
                            }
                        }

                        // Journal: diff after the tool ran, record changes + backups.
                        // v3.0.6 (plan ledger): the mark is taken BEFORE the journal
                        // block below, so the plan step can point at exactly the
                        // changes this call produced (D-01 rewrote the block's body
                        // but kept this boundary).
                        let journal_mark = journal_changes.len();
                        if let Some((index_before, protection, exec_scope, cwd)) = snapshot_before {
                            use crate::journal::FileChange as JournalChange;
                            let mut changes: Vec<JournalChange> = Vec::new();

                            // ---- 1. DECLARED: what the writer said it wrote ----
                            // A path the tool reported but never actually wrote is
                            // dropped here: the ledger records CHANGES, not intentions.
                            let declared_writes = crate::journal::take_call_writes();
                            let declared_count = declared_writes.len();
                            for w in declared_writes {
                                let exists = w.path.is_file();
                                let kind = if !w.existed {
                                    if !exists {
                                        continue;
                                    }
                                    "created"
                                } else if exists {
                                    // Declared, but did anything change? A write of the
                                    // same bytes (a patch whose hunk was already
                                    // applied, a `>file` that reproduced it) is not an
                                    // edit, and the tool card must not show one.
                                    let unchanged =
                                        match (&w.backup, crate::journal::content_hash(&w.path)) {
                                            (Some(b), Some(now)) => {
                                                crate::journal::content_hash(b).as_deref()
                                                    == Some(now.as_str())
                                            }
                                            _ => false,
                                        };
                                    if unchanged {
                                        continue;
                                    }
                                    "modified"
                                } else {
                                    "deleted"
                                };
                                let backup = w.backup.clone().filter(|b| b.is_file());
                                let hash = if kind == "created" {
                                    crate::journal::content_hash(&w.path)
                                } else {
                                    None
                                };
                                // The status must describe what we actually hold: a
                                // declared write with no pre-image is not "backed_up".
                                let status = match (&backup, kind) {
                                    (_, "created") => "new_file",
                                    (Some(_), _) => "backed_up",
                                    (None, _) => "backup_missing",
                                };
                                changes.push(JournalChange {
                                    path: w.path,
                                    kind: kind.into(),
                                    backup_path: backup,
                                    backup_status: status.into(),
                                    origin: "declared".into(),
                                    content_hash: hash,
                                    ..Default::default()
                                });
                            }

                            // ---- 2. Declared by ARGUMENT for tools that carry a path
                            // but do not report through the journal themselves
                            // (edit_file / multi_edit): accept the path only when the
                            // bytes on disk really differ from the pre-image taken
                            // above. A declared-but-unchanged path is not a change.
                            for (orig, backup) in &protection.backups {
                                if changes
                                    .iter()
                                    .any(|c| crate::path_policy::same_file(&c.path, orig))
                                {
                                    continue;
                                }
                                let kind = if orig.is_file() {
                                    if crate::journal::content_hash(orig)
                                        == crate::journal::content_hash(backup)
                                    {
                                        continue;
                                    }
                                    "modified"
                                } else {
                                    "deleted"
                                };
                                changes.push(JournalChange {
                                    path: orig.clone(),
                                    kind: kind.into(),
                                    backup_path: Some(backup.clone()),
                                    backup_status: "backed_up".into(),
                                    origin: "declared".into(),
                                    ..Default::default()
                                });
                            }

                            // ---- 3. OBSERVED: the delta of the index ----
                            // Only for a tool that could not declare anything. The
                            // index is metadata-only and bounded; a change it cannot
                            // attest is reported but never deleted by undo.
                            if let Some(before) = index_before {
                                let dirs = exec_scope.unwrap_or_else(|| vec![cwd.clone()]);
                                let after = crate::journal::index_tree(&dirs);
                                journal_snapshot_truncated |= !before.complete || !after.complete;
                                for o in crate::journal::diff_index(&before, &after) {
                                    if changes
                                        .iter()
                                        .any(|c| crate::path_policy::same_file(&c.path, &o.path))
                                    {
                                        continue;
                                    }
                                    let backup = crate::journal::existing_pre_image(
                                        &self.config.task_id,
                                        &o.path,
                                    )
                                    .or_else(|| {
                                        protection
                                            .backups
                                            .iter()
                                            .find(|(p, _)| {
                                                crate::path_policy::same_file(p, &o.path)
                                            })
                                            .map(|(_, b)| b.clone())
                                    })
                                    .or_else(|| {
                                        // Nothing declared this path, so the only
                                        // pre-image is the one the before-index
                                        // captured. A creation has none by definition
                                        // (undo deletes it instead).
                                        if o.kind == "created" {
                                            None
                                        } else {
                                            before.pre_images.get(&o.path).and_then(|bytes| {
                                                crate::journal::store_pre_image_bytes(
                                                    &self.config.task_id,
                                                    &o.path,
                                                    bytes,
                                                )
                                            })
                                        }
                                    });
                                    let hash = if o.kind == "created" {
                                        crate::journal::content_hash(&o.path)
                                    } else {
                                        None
                                    };
                                    changes.push(JournalChange {
                                        path: o.path,
                                        kind: o.kind,
                                        backup_path: backup.clone(),
                                        backup_status: match (&backup, o.attested) {
                                            (Some(_), _) => "backed_up".to_string(),
                                            (None, _) if !o.attested => "unattested".to_string(),
                                            (None, _) => "backup_missing".to_string(),
                                        },
                                        origin: if o.attested {
                                            "observed".to_string()
                                        } else {
                                            "observed_unattested".to_string()
                                        },
                                        diff_note: o.why,
                                        content_hash: hash,
                                        ..Default::default()
                                    });
                                }
                            }
                            // Unprotected paths from the pre-image pass still have to
                            // be reported: "recorded" never means "guaranteed",
                            for (path, _reason) in &protection.unprotected {
                                if changes
                                    .iter()
                                    .any(|c| crate::path_policy::same_file(&c.path, path))
                                {
                                    journal_unprotected.push(path.clone());
                                }
                            }
                            // v3.0.3 B-01: the row's +N/-M, measured from the journal's
                            // own before-backup and the file on disk now. A new file is
                            // "new file" (added = its lines, removed = 0); a pair that
                            // cannot be read carries the reason instead of a number
                            // nobody measured.
                            for c in changes.iter_mut() {
                                crate::journal::fill_line_counts(c);
                            }
                            // Deleted files with a backup are treated as trashed: the
                            // backup copy is the trash, undo restores it.
                            for c in changes.iter().filter(|c| c.kind == "deleted") {
                                if let Some(bk) = &c.backup_path {
                                    journal_trashed.push(crate::journal::TrashEntry {
                                        original_path: c.path.clone(),
                                        trash_path: bk.clone(),
                                    });
                                }
                            }
                            // P8 task 6: notify the UI with this call's file changes so it
                            // can draw causality arrows under the tool node.
                            if let Some(cb) = &self.on_tool_file_changes {
                                cb(&call_id, &call.name, &args_json, &changes);
                            }
                            // v1.1 (G): the very same diff is this turn's FILE
                            // evidence — a real path, and 0/0 line counts because the
                            // journal snapshot does not carry them.
                            let files_before = turn_evidence.file_count();
                            turn_evidence.record_journal(&call.name, &changes);
                            if turn_evidence.file_count() > files_before {
                                progress_observed = true;
                            }
                            // v3.0.6 (D-01): one line per mutating call, so a ledger
                            // that recorded NOTHING can be told apart from one that was
                            // never asked. tools/journal scope logs the before side.
                            tracing::info!(
                                tool = %call.name,
                                declared = declared_count,
                                observed_changes = changes.len(),
                                observed_attested = changes
                                    .iter()
                                    .filter(|c| c.provenance() != "observed_unattested")
                                    .count(),
                                "journal call result"
                            );
                            journal_changes.extend(changes);
                        }
                        // v3.0.6 (plan ledger): the same real outcome is what a plan
                        // step may later point at. Recorded right next to the journal
                        // evidence, so a tick and the turn's own proof read one truth —
                        // a failed call records a failure, never a pass.
                        crate::plan_ledger::observe(
                            &self.config.task_id,
                            &call.name,
                            &call.arguments,
                            result.0,
                            &result.1,
                            &journal_changes[journal_mark..],
                        );

                        let elapsed_ms = start_tool.elapsed().as_millis() as u64;
                        let ok = result.0;
                        // v3.0 R14-A (D-01): a FAILED call is evidence in its own
                        // right. Without this line a turn that only managed to be
                        // refused was indistinguishable from a pure answer.
                        if !ok {
                            turn_evidence.record_tool_failure(&call.name, &result.1);
                        }
                        // v3.0.6: feed the ledger. A successful MUTATING call is
                        // progress (the workspace changed, so a re-run is a new attempt);
                        // a failure counts against this exact operation. The Switch
                        // verdict is logged only: no untagged user nudge is injected
                        // into model context. The Exhausted hard stop stays intact.
                        match strategy.observe(
                            &call.name,
                            &call.arguments,
                            ok,
                            &result.1,
                            ok && mutates,
                        ) {
                            crate::strategy::Verdict::Quiet => {}
                            crate::strategy::Verdict::Switch { instruction } => {
                                tracing::warn!(
                                    tool = %call.name,
                                    switches = strategy.switches(),
                                    instruction = %instruction,
                                    "strategy switch observed after repeated failure (log only)"
                                );
                            }
                            crate::strategy::Verdict::Exhausted { conclusion } => {
                                tracing::warn!(
                                switches = strategy.switches(),
                                "strategy ledger exhausted; the turn will close with a failure report"
                            );
                                strategy_stop = Some(conclusion);
                                // Do NOT break here: this call's result has not been
                                // pushed yet (it is added after the vision handling
                                // below). The loop-top guard answers the remaining calls
                                // of the batch, and the check after the batch closes the
                                // turn.
                            }
                        }
                        // v3.0 R14-D (D-10): a successful read of a file this turn
                        // already wrote is a read-back — the artifact half of proof.
                        if ok && call.name == "read_file" {
                            if let Some(path) = call.arguments.get("path").and_then(|v| v.as_str())
                            {
                                turn_evidence.record_read_back(path);
                            }
                        }
                        // v1.1 (G): an exec-class call is COMMAND evidence, with the
                        // child's real exit status when it printed one.
                        let command_run = command_run_for(
                            &call.name,
                            &call.arguments,
                            ok,
                            &result.1,
                            false,
                        );
                        if let Some(run) = command_run.as_ref() {
                            if !run.skipped {
                                match command_exit_codes.get(&run.command) {
                                    Some(&prev) if prev != run.exit_code => {
                                        progress_observed = true;
                                    }
                                    Some(_) => {}
                                    None => {
                                        progress_observed = true;
                                    }
                                }
                                command_exit_codes.insert(run.command.clone(), run.exit_code);
                            }
                        }
                        turn_evidence.record_command(command_run);
                        // v5.3.1: a new tool result (not a repeated identical call)
                        // counts as observable progress; repeated identical failures
                        // stay out so a doomed loop cannot reset the stall counter.
                        if ok && !call_was_duplicate && !result.1.trim().is_empty() {
                            progress_observed = true;
                        }
                        // v1.0.72 (audit P0-1): a round "changed the workspace" only
                        // when a side-effecting tool actually succeeded.
                        if ok && mutates {
                            round_mutated = true;
                        }
                        // P-32: count a verification-style run only when it SUCCEEDED,
                        // and record the step index so a write-after-verify (stale
                        // product) is detected at settle time.
                        // P2.1/P2.2: also detect test commands (pytest/cargo test/
                        // unittest) so the test-mandatory gate and the test-failure
                        // self-check guidance work.
                        let is_test_cmd = if matches!(call.name.as_str(), "python_exec") {
                            let code = call
                                .arguments
                                .get("code")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_lowercase();
                            code.contains("pytest")
                                || code.contains("unittest")
                                || code.contains("-m test")
                                || code.contains("test_task")
                                || code.contains("test_")
                                || code.contains("_test")
                                || code.contains(" tests")
                        } else if matches!(call.name.as_str(), "cargo_exec") {
                            let cmd = call
                                .arguments
                                .get("command")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_lowercase();
                            cmd == "test"
                                || cmd.contains("cargo test")
                                || cmd.contains("pytest")
                                || cmd.contains("unittest")
                        } else if matches!(call.name.as_str(), "run_shell") {
                            let cmd = call
                                .arguments
                                .get("command")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_lowercase();
                            cmd.contains("pytest")
                                || cmd.contains("cargo test")
                                || cmd.contains("unittest")
                                || cmd.contains("-m test")
                                || cmd.contains(" test")
                        } else {
                            false
                        };
                        if call.name == "fetch_page" && ok {
                            read_count += 1;
                        }
                        // P2.2: a test run that FAILED — guide the model to determine
                        // whether the test or the code is wrong before blindly retrying.
                        if is_test_cmd && !ok && tests_written {
                            reminders.push(ChatMessage::user(
                            "<system-reminder>Test run failed. Do NOT blindly retry the same command: first read the failed assertion details and decide whether the TEST is wrong (assertion does not match the requirement -> fix the test) or the CODE is buggy (fix the implementation). Fix, then re-run until all pass or you can state a clear failure reason.</system-reminder>",
                        ));
                        }
                        // P34: still counted for the advisor's signals. v3.0.6 removed
                        // the old "advise a strategy change" reminder from here: the
                        // strategy ledger above both records the dead end and refuses the
                        // repeat, so a counter that reset itself and only spoke once per
                        // three failures would be a second, weaker mechanism.
                        consecutive_tool_failures =
                            if ok { 0 } else { consecutive_tool_failures + 1 };
                        // Trace callback (TUI tool-log pane) — result string included
                        // (P17 task 2: source · title for the tool card).
                        if let Some(cb) = &self.on_tool {
                            let status = if ok { "ok" } else { "error" };
                            cb(
                                &call_id, &call.name, &args_json, status, elapsed_ms, &result.1,
                            );
                        }

                        // Vision handling: any tool result that embeds an image payload
                        // (`screenshot`, `browser` screenshot, …) is attached to the NEXT
                        // model request as multimodal content when vision is enabled.
                        // v1.0.80: belt-and-braces cap on what a tool may hand the
                        // model. Tool results used to be forwarded verbatim, so one
                        // binary read (or a runaway log tail) could push the request
                        // past the provider's limit and 400 the whole turn. The cap is
                        // generous enough that no legitimate tool output is touched.
                        // v3.0 R9-H3-1: the cap and its marker live in cap_for_context so
                        // the exit that feeds the model context can be asserted on directly
                        // (200 MB in, cap + marker out) instead of only being reachable
                        // through a live turn that happens to produce 200 MB.
                        let mut user_result = cap_for_context(&result.1);
                        // v4.0.2: read_media results are attached to the next request
                        // through the capability-aware media bridge (audio/video).
                        if call.name == "read_media" {
                            let wire = self.media_wire_name();
                            if let Some(replaced) = bridge_read_media_result(
                                &call.name,
                                &result.1,
                                &self.config,
                                &wire,
                                &mut pending_vision,
                            ) {
                                user_result = replaced;
                            }
                        }
                        // v1.0.87: vision over paths (see read_image_for_vision). The legacy
                        // `[IMAGE_DATA]` marker is still honoured for older transcripts and
                        // for plugins that emit it.
                        //
                        // v4.5.0: truthful image bridge. `binary=true` is an explicit
                        // request for base64 text, so it is not hijacked into an image
                        // attachment. Every other image result reports per-image status:
                        // attached (with citable metadata and attachment ordinal) or NOT
                        // attached (with the concrete reason and a visible next step).
                        let binary_read = call.name == "read_file"
                            && call
                                .arguments
                                .get("binary")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                        let legacy_img = if binary_read {
                            None
                        } else {
                            parse_image_data(&result.1)
                        };
                        let candidates = if binary_read {
                            Vec::new()
                        } else {
                            vision_candidate_paths(&call.name, &call.arguments, &result.1)
                        };
                        if legacy_img.is_some() || !candidates.is_empty() {
                            let paste_lines = if call.name == "show_image" {
                                paste_lines_from_result(&result.1)
                            } else {
                                Vec::new()
                            };
                            if let Some(replaced) = bridge_image_result(
                                &call.name,
                                &result.1,
                                &candidates,
                                legacy_img,
                                paste_lines,
                                self.config.vision_enabled,
                                &mut pending_vision,
                            ) {
                                user_result = replaced;
                            }
                        }

                        // T3: test-output key-line extraction — when a test run fails,
                        // prepend a compact summary (failed test names, errors, key
                        // assertions, stack head/tail) so the model doesn't have to
                        // wade through thousands of lines of raw output.
                        if is_test_cmd && !ok {
                            if let Some(key_lines) = extract_test_key_lines(&user_result) {
                                user_result = format!("[TEST FAILURE KEY LINES]\n{key_lines}\n--- full output (truncated) ---\n{user_result}");
                            }
                        }

                        // P-fix: use the standard OpenAI tool-result role with the call id
                        // so the model can distinguish "user said this" from "tool returned
                        // this". Kept as a tool message; if a provider rejects this, the
                        // fallback path (role=user) is one line below.
                        // v3.0.6: EVERY call goes through the loop ledger — read-only
                        // tools included. The observation is the model-facing result
                        // (after vision/T3 rewriting), because that is what the model
                        // would see again: DeLoop §3.1 compares the call AND the
                        // observation, so a re-read of a changed file is productive.
                        if let Some(notice) =
                            loop_guard.observe(&call.name, &call.arguments, &user_result)
                        {
                            tracing::warn!(
                                tool = %notice.tool,
                                repeats = notice.repeats,
                                escalation = notice.escalation,
                                line = %notice.line,
                                "loop: the same call returned the same observation again"
                            );
                            let resets_stall = notice.resets_stall;
                            // Recorded in session state and logs above; never injected
                            // as an untagged [loop] user message into model context.
                            if resets_stall {
                                no_progress.note_intervention();
                            }
                        }
                        // v5.0.0: invitation for a tool OUTSIDE the built-in
                        // activity table (MCP, plugin, self-evolved tools). It is
                        // appended to the model-facing tool result only; the UI
                        // and stored row keep the raw result. Deduped per session
                        // per tool name, at most 2 per turn / 10 per session, and
                        // skipped for sub-agents, denied/pending approvals and
                        // results that contain a credential shape.
                        if !is_sub_agent && !crate::narration::is_builtin_tool(&call.name) {
                            let lowered = result.1.to_ascii_lowercase();
                            let denied_or_pending = lowered.contains("awaiting approval")
                                || lowered.contains("approval denied")
                                || lowered.contains("approval timed out")
                                || result.1.contains("[guard")
                                || lowered.contains("cancelled by user");
                            // A tool result above the pruner head+tail budget is the
                            // compaction pruner's input: its contract keeps the head
                            // and the tail verbatim (4096 + marker + 1024 code
                            // points), so appending a framework line to it would
                            // change the tail bytes the pruner promises to preserve.
                            // Skip the invitation for those (the tool still counts
                            // as an external tool in the activity summary).
                            let invite_size_ok = user_result.chars().count() <= 4_096;
                            if invite_size_ok
                                && !denied_or_pending
                                && !crate::narration::contains_secret_shape(&user_result)
                            {
                                let invite_session = if !self.config.session_id.is_empty() {
                                    self.config.session_id.clone()
                                } else if !self.config.task_id.is_empty() {
                                    self.config.task_id.clone()
                                } else {
                                    self.call_nonce.clone()
                                };
                                let invite_key = format!("tool:{}", call.name);
                                if crate::narration::invite_allowed(
                                    &invite_session,
                                    &invite_key,
                                    &mut turn_invites,
                                ) {
                                    user_result.push('\n');
                                    user_result.push_str(&crate::narration::tool_invitation(
                                        &call.name,
                                    ));
                                }
                            }
                        }
                        messages.push(ChatMessage::tool(
                            call.id.clone(),
                            call.name.clone(),
                            user_result,
                        ));

                        // P17 task 1: search saturation guard — track normalized
                        // queries and nudge when the model keeps re-searching similar
                        // terms instead of fetching/advancing.
                        if call.name == "web_search" {
                            if let Some(q) = call.arguments.get("query").and_then(|v| v.as_str()) {
                                let norm = normalize_query(q);
                                if !norm.is_empty() {
                                    search_queries.push(norm);
                                }
                            }
                            let similar = search_queries
                                .iter()
                                .filter(|q| {
                                    jaccard_similar(
                                        q,
                                        search_queries.last().map(|s| s.as_str()).unwrap_or(""),
                                    ) > 0.6
                                })
                                .count();
                            if similar >= 3 {
                                search_queries.clear();
                                tracing::warn!(
                                    similar = similar,
                                    "search saturation guard triggered (log only)"
                                );
                            }
                        }
                    }

                    // v5.2.0 (P0): no keyword-driven "load this skill now" reminder is
                    // injected when the model calls other tools.

                    // R24-C: the notes come AFTER the tool results they talk about, so
                    // every assistant's tool_calls is still followed by its own
                    // answers and nothing else.
                    messages.extend(reminders);
                    // v3.2: ToolBatch -> Request after the batch settled (all exits from
                    // the serial pass still land here, so the step can close cleanly).
                    if !response_tool_calls.is_empty() {
                        let settled = machine.borrow_mut().end_tool_batch().is_ok();
                        if settled {
                            self.emit_loop_state(&machine);
                        }
                    }

                    // v3.1.2 (P2-2): the doom-loop breaker rejected the same write a
                    // second time. Close the turn here with a visible note and a
                    // NeedsInput claim, instead of letting no_progress count the round
                    // as progress and repeat until max_steps.
                    if doom_stop {
                        let note = "\n\n[Close] The same file write was rejected repeatedly as a doom loop \
                                (no change in approach), so the run was stopped. Send a message if you \
                                want it to continue.";
                        answer.push_str(note);
                        if let Some(cb) = &self.on_text_delta {
                            cb(note);
                        }
                        outcome = TurnOutcome::NoProgress;
                        phase = AgentPhase::Exhausted;
                        ended_by = "guard".to_string();
                        claim = Terminal::NeedsInput;
                        turn_evidence.note(
                            "stopped by the doom-loop guard (repeated identical writes); \
                         the task was not reported complete",
                        );
                        tracing::warn!(steps = steps, "doom loop guard closed the turn");
                        break;
                    }

                    // v3.0.6: the ledger concluded. Do not run another tool, do not wait
                    // for max_steps: append the failure report (the excluded directions
                    // included) and close the turn as failed. This is the bounded stop
                    // Reflexion §4.1 describes — a run that stopped improving after a
                    // few trials is terminated, not looped.
                    if let Some(conclusion) = strategy_stop.take() {
                        turn_evidence.note(conclusion.clone());
                        answer.push_str("\n\n");
                        answer.push_str(&conclusion);
                        if let Some(cb) = &self.on_text_delta {
                            cb(&conclusion);
                        }
                        outcome = TurnOutcome::Settled;
                        phase = AgentPhase::Failed;
                        ended_by = "strategy_exhausted".to_string();
                        claim = Terminal::Failed {
                            stage: "strategy".to_string(),
                            cause: crate::turn_outcome::EXHAUSTED_CAUSE.to_string(),
                        };
                        strategy_failure = Some(claim.clone());
                        tracing::warn!(
                            steps = steps,
                            switches = strategy.switches(),
                            excluded = strategy.excluded().len(),
                            "strategy exhausted; closing the turn with the excluded directions"
                        );
                        break;
                    }

                    // v1.0.104 (audit **C-02 / P0-4**): the `[DONE]` marker that
                    // arrived WITH tool calls no longer ends the turn. The tools have
                    // run, their results are in the conversation, and the model gets to
                    // react to them. 1.0.104 ended the run here, which is the exact
                    // "the model does not continue after the tool result" symptom.
                    //
                    // v1.0.104 (audit **P1-1**): the phase machine names the transition.
                    phase = AgentPhase::Collecting;

                    // v1.0.72 (audit P0-1): judge the round we just finished. Steps stay
                    // unlimited — this only closes a run that is provably going nowhere,
                    // and it does so VISIBLY (no dialog, no silent truncation).
                    match no_progress.observe(
                        round_mutated,
                        turn_text.trim().chars().count(),
                        round_duplicate_calls,
                        round_tool_call_count,
                    ) {
                        RoundAction::Continue => {}
                        RoundAction::Hint(msg) => {
                            tracing::info!(steps = steps, hint = %msg, "no-progress hint observed (log only)");
                        }
                        RoundAction::Settle => {
                            let note = "\n\n[Close] Several rounds in a row repeated the same tool calls \
                                    without changing anything on disk and without producing any \
                                    output, so the run was stopped. Send a message if you want it to \
                                    continue.";
                            answer.push_str(note);
                            if let Some(cb) = &self.on_text_delta {
                                cb(note);
                            }
                            outcome = TurnOutcome::NoProgress;
                            phase = AgentPhase::Exhausted;
                            ended_by = "guard".to_string();
                            // v1.1 (G): a guard stop is not a completion — the turn
                            // needs the user to decide whether to continue.
                            claim = Terminal::NeedsInput;
                            turn_evidence.note(
                                "stopped by a convergence guard (no progress); \
                             the task was not reported complete",
                            );
                            tracing::warn!(
                                steps = steps,
                                "no-progress convergence: ending the turn with a visible note"
                            );
                            break;
                        }
                    }
                }
                // ── v3.2 turn boundary: close step, run agent/turn-stopping, followup ──
                loop_close_step(&machine, &run_exs, &loop_session, None);
                if !machine.borrow().is_active() {
                    break;
                }
                let settled_normally = !cancelled
                    && matches!(
                        ended_by.as_str(),
                        "marker" | "verdict" | "evidence" | "tool_failure" | "strategy_exhausted" | "answered"
                    );
                if settled_normally {
                    // Serial `agent/turn-stopping` extension point: no `next`. A
                    // listener that injects next-step input keeps the turn open so the
                    // loop claims that input and opens another step (turn-end injection).
                    let turn_no = machine.borrow().turn();
                    let stopping = machine.borrow_mut().enter_turn_stopping().is_ok();
                    if stopping {
                        self.emit_loop_state(&machine);
                        let inbox_for_hook = self.inbox.clone();
                        let injector: Arc<dyn Fn(String) + Send + Sync> =
                            Arc::new(move |text: String| {
                                let _ = inbox_for_hook.append(
                                    crate::inbox::InboxTarget::NextStep,
                                    crate::inbox::InboxMessage::new(text, "turn-stopping"),
                                );
                            });
                        let ts_input = crate::loop_state::TurnStoppingInput::new(
                            turn_no,
                            loop_session.clone(),
                        )
                        .with_injector(injector);
                        run_exs.run_turn_stopping(&ts_input);
                        let injected = self
                            .inbox
                            .claim(crate::inbox::InboxTarget::NextStep, turn_no);
                        if !injected.is_empty() && steps < self.config.max_steps {
                            let _ = machine.borrow_mut().reopen_after_stopping();
                            for msg in injected {
                                messages.push(ChatMessage::user(msg.text));
                            }
                            self.inbox.settle_claims();
                            outcome = TurnOutcome::Nudged;
                            ended_by = "turn_stopping".to_string();
                            self.emit_loop_state(&machine);
                            continue;
                        }
                    }
                }
                // An error/cancel ending before the claimed batch settled returns it
                // to the next-turn head before turn/end settles the claim.
                if !settled_normally {
                    self.inbox.return_claims();
                }
                // Close the durable turn (turn/end) exactly once.
                let turn_reason = loop_turn_end_reason(
                    &outcome,
                    &claim,
                    &ended_by,
                    cancelled,
                    turn_timeout.as_deref(),
                    pre_reject_reason.as_deref(),
                );
                let turn_no = machine.borrow().turn();
                let ended = machine.borrow_mut().end_turn(turn_reason.clone()).is_ok();
                if ended {
                    let ctx = crate::loop_state::TurnContext {
                        turn: turn_no,
                        session_id: loop_session.clone(),
                    };
                    run_exs.notify_turn_end(&ctx, &turn_reason);
                    self.emit_loop_state(&machine);
                }
                if cancelled || steps >= self.config.max_steps {
                    break;
                }
                // followup: a queued next-turn prompt opens a fresh turn in this run.
                if !self.inbox.next_turn().is_empty() {
                    let claimed = self
                        .inbox
                        .claim(crate::inbox::InboxTarget::NextTurn, turn_no + 1);
                    let follow: Vec<String> = claimed.into_iter().map(|m| m.text).collect();
                    if !follow.is_empty() {
                        if let Err(e) = machine.borrow_mut().start_turn() {
                            tracing::warn!(error = %e, "followup start_turn failed");
                            break;
                        }
                        {
                            let new_turn = machine.borrow().turn();
                            let ctx = crate::loop_state::TurnContext {
                                turn: new_turn,
                                session_id: loop_session.clone(),
                            };
                            run_exs.notify_turn_start(&ctx);
                        }
                        for text in follow {
                            messages.push(ChatMessage::user(text));
                        }
                        self.inbox.settle_claims();
                        idle_rounds = 0;
                        nudge_count = 0;
                        outcome = TurnOutcome::Settled;
                        claim = Terminal::NeedsInput;
                        ended_by = "followup".to_string();
                        self.emit_loop_state(&machine);
                        continue;
                    }
                }
                break;
            } // end outer turn loop
            Ok(())
        })();

        // v3.2: an early `return Err` inside the loop closure still closes the
        // durable turn exactly once (turn/end is never left dangling).
        if machine.borrow().is_active() {
            loop_close_step(&machine, &run_exs, &loop_session, None);
            let reason = if cancelled {
                crate::loop_state::TurnEndReason::Aborted {
                    reason: "user".to_string(),
                }
            } else if let Err(e) = &loop_result {
                crate::loop_state::TurnEndReason::Error {
                    code: "loop_error".to_string(),
                    message: e.to_string(),
                }
            } else {
                loop_turn_end_reason(
                    &outcome,
                    &claim,
                    &ended_by,
                    cancelled,
                    turn_timeout.as_deref(),
                    pre_reject_reason.as_deref(),
                )
            };
            let ended = machine.borrow_mut().end_turn(reason.clone()).is_ok();
            if ended {
                let turn_no = machine.borrow().turn();
                let ctx = crate::loop_state::TurnContext {
                    turn: turn_no,
                    session_id: loop_session.clone(),
                };
                run_exs.notify_turn_end(&ctx, &reason);
                self.emit_loop_state(&machine);
            }
        }

        // v3.1.2 (P2-3): persist BEFORE propagating the loop's error.
        if self.config.journal_enabled && !self.config.task_id.is_empty() {
            let mut m = crate::journal::load_manifest(&self.config.task_id)
                .unwrap_or_else(|_| crate::journal::UndoManifest::create(&self.config.task_id));
            // v3.0.6 (D-01): merge this turn changes into the manifest by
            // (path, kind). A tool that pre-imaged the file itself already put
            // a bare entry there; before this, the richer entry from the loop
            // was DISCARDED, so the tool card and the review view showed a
            // change with no line counts and no diff at all. Fill the gaps
            // instead of dropping the evidence.
            for c in std::mem::take(&mut journal_changes) {
                let slot = m
                    .changes
                    .iter_mut()
                    .find(|e| crate::path_policy::same_file(&e.path, &c.path) && e.kind == c.kind);
                match slot {
                    None => m.changes.push(c),
                    Some(e) => {
                        if e.added.is_none() {
                            e.added = c.added;
                        }
                        if e.removed.is_none() {
                            e.removed = c.removed;
                        }
                        if e.diff_note.is_empty() {
                            e.diff_note = c.diff_note.clone();
                        }
                        if e.backup_path.is_none() {
                            e.backup_path = c.backup_path.clone();
                        }
                        if e.content_hash.is_none() {
                            e.content_hash = c.content_hash.clone();
                        }
                        if e.origin.is_empty() {
                            e.origin = c.origin.clone();
                        }
                    }
                }
            }
            m.unprotected
                .extend(std::mem::take(&mut journal_unprotected));
            m.unprotected.sort();
            m.unprotected.dedup();
            m.snapshot_truncated |= journal_snapshot_truncated;
            for t in std::mem::take(&mut journal_trashed) {
                if !m.trashed.iter().any(|x| x.original_path == t.original_path) {
                    m.trashed.push(t);
                }
            }
            if !m.changes.is_empty() || !m.trashed.is_empty() {
                if let Err(e) = crate::journal::save_manifest(&m) {
                    tracing::warn!(error = %e, "failed to save journal manifest");
                }
            }
        }
        // v5.3.1: publish the partial transcript BEFORE propagating a loop
        // error. A provider failure after ten tool calls used to return Err
        // with the work discarded; the next "continue" saw an empty history.
        *self.last_turn_transcript.lock() = Some(transcript_messages(messages.clone()));
        loop_result?;

        // P25 task 1: log how the loop converged (asserted by tests).
        tracing::info!(
            ?outcome,
            steps = steps,
            reads = read_count,
            "agent loop finished"
        );

        // ── v1.1 (P0-4): settle the turn's TERMINAL STATE ───────────────────
        // The loop's `claim` is what happened; `classify` decides what may be
        // reported, from the evidence this run actually collected. A user Stop
        // is authoritative (it keeps whatever evidence exists), so it overrides
        // the claim here rather than in every break above.
        // v3.0 R11-A: a reply cut by the output-token limit cannot be reported
        // `Done`, even when the evidence backs the work: the ANSWER the user is
        // about to read is incomplete. The fixed line is appended HERE too, so
        // every truncation-ended turn carries it - including one that truncated
        // on its final step, which never reaches the cap branch above.
        let claim = crate::turn_outcome::truncation_downgrades(claim, turn_reply_truncated);
        if turn_reply_truncated {
            turn_evidence
                .note("the last reply was cut by the output token limit; the answer is incomplete");
            if !answer.contains(crate::turn_outcome::TRUNCATED_ANSWER_NOTE) {
                let note = format!("\n\n[Close] {}", crate::turn_outcome::TRUNCATED_ANSWER_NOTE);
                answer.push_str(&note);
                if let Some(cb) = &self.on_text_delta {
                    cb(&note);
                }
            }
        }
        let evidence = turn_evidence.finish();
        // v3.0 R8-H1: a crash outranks the model's claim. Stop is still
        // absolute (the user's intent), so it is checked first.
        let claimed = if cancelled {
            Terminal::Cancelled
        } else if let Some(cause) = tool_panicked.clone() {
            Terminal::Failed {
                stage: "tool".to_string(),
                cause,
            }
        } else if let Some(strategy_terminal) = strategy_failure.clone() {
            // v3.0.6: a turn the dead-end ledger closed is a STRATEGY failure.
            // The evidence-based branch below would otherwise relabel it as a
            // plain tool failure and lose the reason it stopped.
            strategy_terminal
        } else if evidence.has_unrecovered_failure() {
            // v3.0 R14-A (D-01): the same closing as the panic path above — a
            // turn whose only outcome was a failed tool call did not finish,
            // whatever the loop claimed on its way out (a guard stop, a nudge
            // cap, a question for the user). Stop still wins, because it is
            // checked first: the user's intent outranks the turn's accounting.
            crate::turn_outcome::tool_failure_terminal(&evidence)
        } else if let Some(cause) = turn_timeout.clone() {
            // v3.0 R9-H3-3: the ceiling was hit, so the turn did not finish on
            // its own terms. The stage is stated here rather than inferred, so
            // the wire always says "timeout" and never has to guess.
            Terminal::Failed {
                stage: "timeout".to_string(),
                cause,
            }
        } else {
            claim
        };
        let turn_verdict =
            crate::turn_outcome::classify(claimed, evidence, no_verify_reason.as_deref());
        if let Some(reason) = &turn_verdict.downgrade_reason {
            tracing::warn!(
                terminal = ?turn_verdict.terminal,
                reason = %reason,
                "turn outcome downgraded"
            );
        }
        tracing::info!(
            terminal = ?turn_verdict.terminal,
            files = turn_verdict.evidence.files.len(),
            commands = turn_verdict.evidence.commands.len(),
            notes = turn_verdict.evidence.notes.len(),
            "turn outcome settled"
        );
        let (failed_stage, failed_cause) = match &turn_verdict.terminal {
            crate::turn_outcome::Terminal::Failed { stage, cause } => {
                (Some(stage.clone()), Some(cause.clone()))
            }
            _ => (None, None),
        };
        self.emit(&LoopEvent::TurnOutcome {
            terminal: turn_verdict.terminal.clone(),
            downgrade_reason: turn_verdict.downgrade_reason.clone(),
            evidence: turn_verdict.evidence.clone(),
            stage: failed_stage,
            cause: failed_cause,
            // v3.0.3 F3: the UI's timeout sentence names the limit it hit.
            limit_secs: if ended_by == "timeout" {
                Some(self.config.max_turn_secs)
            } else {
                None
            },
        });

        if cancelled {
            // v3.1.1 (P1-1): only a real assistant message can stand in for the
            // missing final answer. The last message here is usually a tool
            // result (often the `[not executed]` note pushed above), and that is
            // bookkeeping, never the model's answer.
            let partial = if answer.is_empty() {
                messages
                    .last()
                    .filter(|m| m.role == crate::provider::Role::Assistant)
                    .map(|m| m.content.clone())
                    .unwrap_or_default()
            } else {
                answer
            };
            return Ok(AgentOutcome {
                answer: strip_reflect_lines(partial),
                steps,
                duration_ms: start.elapsed().as_millis() as u64,
                tool_calls: tool_calls_total,
                progress: progress_observed,
                cancelled: true,
                outcome,
                usage: last_usage,
                total_completion_tokens,
                total_prompt_tokens,
                ttft_ms: turn_ttft_ms,
                total_cache_read_tokens,
                total_cache_creation_tokens,
                generation_ms,
                model_calls,
                phase: if cancelled {
                    AgentPhase::Cancelled
                } else {
                    phase
                },
                ended_by,
                schema_misses,
                wire_tools,
                // v1.1 (G): the settled terminal, its downgrade reason and the evidence.
                terminal: turn_verdict.terminal,
                downgrade_reason: turn_verdict.downgrade_reason.clone(),
                evidence: turn_verdict.evidence.clone(),
                transcript: transcript_messages(messages),
            });
        }

        if answer.is_empty() {
            // If we never got a final answer, try to salvage a genuinely useful
            // last assistant message (not a tool result, not a loop hint).
            let salvaged = messages.last().and_then(|last| {
                // v3.1.1 (P1-1): a tool result (or any non-assistant message) is
                // never the final answer, however much it looks like text.
                if last.role != crate::provider::Role::Assistant {
                    return None;
                }
                let content = last.content.trim();
                let is_tool_result = content.starts_with("[tool result]")
                    || content.starts_with("[user rejected]")
                    || content.starts_with("You keep calling the same tool");
                if content.is_empty() || is_tool_result {
                    None
                } else {
                    Some(content.to_string())
                }
            });
            if let Some(content) = salvaged {
                tracing::warn!(
                    steps = self.config.max_steps,
                    "steps exhausted; returning last partial content"
                );
                answer = content;
            } else if ended_by == "cap" && matches!(&outcome, TurnOutcome::MaxSteps) {
                // A true step-budget exhaustion with no assistant text is the
                // only case that is an error. A timeout / guard / strategy stop
                // still returns its settled outcome, with an EMPTY answer.
                return Err(anyhow::anyhow!(
                        "Agent exhausted {} steps without a final answer. The model kept calling tools and never produced an answer — try a clearer prompt or a different model.",
                        self.config.max_steps
                    ));
            }
        }

        Ok(AgentOutcome {
            answer: strip_reflect_lines(answer),
            steps,
            duration_ms: start.elapsed().as_millis() as u64,
            tool_calls: tool_calls_total,
            progress: progress_observed,
            cancelled: false,
            outcome,
            usage: last_usage,
            total_completion_tokens,
            total_prompt_tokens,
            ttft_ms: turn_ttft_ms,
            total_cache_read_tokens,
            total_cache_creation_tokens,
            generation_ms,
            model_calls,
            phase,
            ended_by,
            schema_misses,
            wire_tools,
            // v1.1 (G): the settled terminal, its downgrade reason and the evidence.
            terminal: turn_verdict.terminal,
            downgrade_reason: turn_verdict.downgrade_reason.clone(),
            evidence: turn_verdict.evidence.clone(),
            transcript: transcript_messages(messages),
        })
    }
}
