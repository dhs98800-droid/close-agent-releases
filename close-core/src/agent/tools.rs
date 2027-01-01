use super::*;

impl Agent {
    /// v1.0.99 — the specs that go on the wire this step.
    ///
    /// In `full` mode this is every tool (the pre-1.0.99 behaviour). In
    /// `search` mode it is `CORE_WIRE_TOOLS` plus whatever the model has
    /// already looked up or called. Selection is automatic: a large registry
    /// pays for itself through search, a small one does not.
    pub(super) fn wire_specs(&self, is_last_step: bool) -> Vec<crate::tool::ToolSpec> {
        if is_last_step {
            return Vec::new();
        }
        let media_enabled = self.config.video_enabled || self.config.audio_enabled;
        let all: Vec<crate::tool::ToolSpec> = {
            let reg = self.tools.read();
            let mut specs = reg.specs();
            // v4.0.2: read_media is capability-gated. It is a built-in withheld
            // from the static surface and injected ONLY while the active model
            // declares video or audio input support.
            if media_enabled {
                if let Some(spec) = reg.spec("read_media") {
                    if !specs.iter().any(|s| s.name == "read_media") {
                        specs.push(spec);
                    }
                }
            }
            specs
                .into_iter()
                .filter(|s| s.name != "read_media" || media_enabled)
                .filter(|s| !(self.config.read_only && is_side_effecting(&s.name)))
                // W6: in paranoid mode, withhold arbitrary-execution tools.
                .filter(|s| {
                    !(self.config.paranoid_mode
                        && matches!(s.name.as_str(), "run_shell" | "python_exec"))
                })
                .collect()
        };

        let mut loaded = self.loaded_tools.read().clone();
        if media_enabled {
            loaded.insert("read_media".to_string());
        }
        let base = self.base_wire_tools();
        select_wire_specs(all, &loaded, &tool_wire_mode(), {
            let resolved = self
                .resolved_window
                .load(std::sync::atomic::Ordering::Relaxed);
            if resolved > 0 {
                resolved
            } else {
                self.config.context_window as usize
            }
        }, &base)
    }

    /// v5.2.0 (FINAL-SPEC §5.5): resident wire tools for this run's prompt mode.
    /// Normal gets T0 (8) + todo_write + present (present is filtered out of the
    /// registry on surfaces where it is hidden). Atelier roles get their role set.
    pub(super) fn base_wire_tools(&self) -> Vec<&'static str> {
        match self.config.prompt_mode {
            crate::atelier_prompts::PromptMode::Normal => {
                let mut v = CORE_WIRE_TOOLS.to_vec();
                v.push("todo_write");
                v.push("present");
                v
            }
            crate::atelier_prompts::PromptMode::Atelier(role) => {
                role.base_wire_tools().to_vec()
            }
        }
    }

    /// v4.0.2: the wire the currently selected provider actually speaks.
    pub(super) fn media_wire_name(&self) -> String {
        if let Some(p) = self.providers.get(&self.config.provider_id) {
            let w = p.wire_name();
            if !w.is_empty() {
                return w.to_string();
            }
        }
        let w = self.config.wire_api.trim().to_ascii_lowercase();
        if w.is_empty() {
            "openai".to_string()
        } else {
            w
        }
    }

    /// v3.0.6: expose the two internals an integration test needs to prove the
    /// cross-turn schema promise without running a whole turn.
    ///
    /// `#[doc(hidden)]` on purpose: the pair is a test seam, not a public API —
    /// the same shape `intercept::clear_cache_for_tests` uses. They exist so the
    /// assertion is about the REAL `wire_specs` selection, not a reimplementation.
    #[doc(hidden)]
    pub fn mark_loaded_for_tests(&self, name: &str) {
        self.mark_loaded(name);
    }

    /// v3.0.6: the tool names this Agent would put on the wire right now.
    #[doc(hidden)]
    pub fn wire_spec_names_for_tests(&self) -> Vec<String> {
        self.wire_specs(false).into_iter().map(|s| s.name).collect()
    }

    /// v1.0.99 — make `name` available on the wire from the next step on.
    pub(super) fn mark_loaded(&self, name: &str) {
        let mut set = self.loaded_tools.write();
        if set.len() < 512 {
            set.insert(name.to_string());
        }
    }

    /// P1.1: friendly message when the model calls an unknown tool (
    /// tool). Lists the available tools so the model can
    /// recover with the correct name instead of the turn ending on a terse error.
    pub(super) fn tool_missing_message(&self, name: &str) -> String {
        let available = self
            .tools
            .read()
            .specs()
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Unknown tool '{name}'. Available tools: {available}. \
             Call one of the listed tools with the correct name and arguments."
        )
    }

    /// v1.0.125 (review P1-3): this agent's inherit-able policy context. Read by
    /// every tool call (see `ParentCtxGuard`) and by `spawn_agent`.
    pub(super) fn parent_context(&self) -> crate::tools::spawn_agent::ParentContext {
        crate::tools::spawn_agent::ParentContext {
            autonomy: self.config.autonomy_level,
            read_only: self.config.read_only,
            max_steps: self.config.max_steps,
            intercept: self.config.intercept,
            judge_enabled: self.config.judge_enabled,
            bg_scope: self.config.bg_scope,
            session_id: self.config.session_id.clone(),
            approval_timeout_secs: self.config.approval_timeout_secs,
            judge_timeout_ms: self.config.judge_timeout_ms,
            has_policy: true,
        }
    }

    /// Execute a single tool (synchronous; fast enough for CLI)
    ///
    /// v1.0.104 (audit **C-04**): `call_id` is the call's unique identity. It
    /// is threaded into the progress callback so the UI can attach live output
    /// to the RIGHT card — two identical calls used to be indistinguishable.
    /// v1.3.0: the tool call with hooks around it. A pre_tool_use hook that
    /// exits 2 vetoes the call and the model receives the reason as a normal
    /// tool failure (not a crash); a post_tool_use hook's stdout is appended to
    /// the result so the model sees it without a second tool call.
    pub(super) fn run_tool_hooked(
        &self,
        name: &str,
        args: Value,
        call_id: &str,
    ) -> anyhow::Result<(bool, String)> {
        // v1.4: one early exit, so a run with neither hook layer pays nothing.
        if self.hooks.is_empty() && self.hook_runtime.is_none() {
            return self.run_tool(name, args, call_id);
        }
        let mut args = args;
        // ── v1.4: the semantic layer runs FIRST ──────────────────────────
        // PreTool may rewrite the arguments (the shell hook below and the tool
        // itself then see the new value) or veto the call. A veto travels the
        // SAME path as the shell hook's: an ordinary failed tool result, which
        // the loop answers with a `role=tool` message tied to this call id —
        // so a refused call never leaves an unpaired `tool_call`.
        if self.hook_runtime.is_some() {
            let ctx = self.hook_context(name, &serde_json::to_string(&args).unwrap_or_default());
            if let Some(report) = self.run_hooks(crate::hooks_runtime::HookPoint::PreTool, &ctx) {
                if let Some(reason) = report.block_reason {
                    if let Some(cb) = &self.on_blocked {
                        let summary: String = serde_json::to_string(&args).unwrap_or_default();
                        cb(name, &summary, &reason);
                    }
                    return Ok((
                        false,
                        format!(
                            "[blocked by hook] {}. The call did not run. \
                             Do not retry it unless the reason is resolved.",
                            reason.trim()
                        ),
                    ));
                }
                if report.final_args != ctx.args_json {
                    match serde_json::from_str::<Value>(&report.final_args) {
                        Ok(rewritten) => args = rewritten,
                        Err(e) => tracing::warn!(
                            tool = %name,
                            error = %e,
                            "pre_tool hook rewrote args to invalid JSON; keeping the original arguments"
                        ),
                    }
                }
            }
        }
        // ── v1.3.0 shell hooks, behaviour unchanged ─────────────────────
        let payload = if self.hooks.is_empty() {
            None
        } else {
            Some(serde_json::json!({
                "tool": name,
                "args": args,
                "call_id": call_id,
                "cwd": self.config.cwd,
                "session_id": self.config.session_id,
                "task_id": self.config.task_id,
            }))
        };
        if let Some(payload) = &payload {
            let pre = self
                .hooks
                .run(crate::hooks::HookEvent::PreToolUse, name, payload);
            if pre.blocked {
                if let Some(cb) = &self.on_blocked {
                    let summary: String = serde_json::to_string(&args).unwrap_or_default();
                    cb(name, &summary, &pre.message);
                }
                return Ok((
                    false,
                    format!(
                        "[blocked by pre_tool_use hook] {}. The call did not run. \
                         Do not retry it unless the reason is resolved.",
                        pre.message.trim()
                    ),
                ));
            }
        }
        let args_json = serde_json::to_string(&args).unwrap_or_default();
        let result = self.run_tool(name, args, call_id);
        // ── v1.4: PostTool (Inject) ─────────────────────────────────────
        // PostTool cannot un-run the call and never changes the arguments, so a
        // Block here is logged and ignored. Injected text lands at the END of
        // the tool result, where the model reads it as part of the call.
        let mut injected = String::new();
        if self.hook_runtime.is_some() {
            let ctx = self.hook_context(name, &args_json);
            if let Some(report) = self.run_hooks(crate::hooks_runtime::HookPoint::PostTool, &ctx) {
                if let Some(reason) = &report.block_reason {
                    tracing::warn!(
                        tool = %name,
                        reason = %reason,
                        "post_tool hook tried to block an already executed call; ignored"
                    );
                }
                injected = report.injected_text();
            }
        }
        let shell_output = payload
            .as_ref()
            .map(|payload| {
                let post = self
                    .hooks
                    .run(crate::hooks::HookEvent::PostToolUse, name, payload);
                for e in &post.errors {
                    tracing::warn!(error = %e, tool = %name, "post_tool_use hook failed");
                }
                post.output
            })
            .unwrap_or_default();
        match result {
            Ok((ok, mut out)) => {
                if !shell_output.trim().is_empty() {
                    out.push_str("\n\n[hook output]\n");
                    out.push_str(shell_output.trim());
                }
                if !injected.trim().is_empty() {
                    out.push_str("\n\n[hook note]\n");
                    out.push_str(injected.trim());
                }
                Ok((ok, out))
            }
            Err(e) => Err(e),
        }
    }

    /// v1.4: the identity every `hooks_runtime` context of this run carries.
    ///
    /// A run is a turn, and the task id is what the rest of the loop already
    /// uses to name one, so hooks see a stable value without a second identity
    /// scheme or a new field.
    pub(super) fn hook_turn_id(&self) -> String {
        if !self.config.task_id.is_empty() {
            self.config.task_id.clone()
        } else {
            self.config.session_id.clone()
        }
    }

    /// A `HookContext` for this run. `tool_name` / `args_json` are empty for
    /// the points that are not about one tool call.
    pub(super) fn hook_context(
        &self,
        tool_name: &str,
        args_json: &str,
    ) -> crate::hooks_runtime::HookContext {
        crate::hooks_runtime::HookContext::new(
            self.config.session_id.clone(),
            self.hook_turn_id(),
            tool_name,
            args_json,
            self.config.cwd.clone(),
            now_ms(),
        )
    }

    /// Run one point, if a runtime is attached. Failures NEVER propagate: a
    /// broken hook is logged and the chain continues (`HookOutcome::Failed`
    /// is not a veto), which is what keeps one bad hook from stalling a turn.
    pub(super) fn run_hooks(
        &self,
        point: crate::hooks_runtime::HookPoint,
        ctx: &crate::hooks_runtime::HookContext,
    ) -> Option<crate::hooks_runtime::HookReport> {
        let runtime = self.hook_runtime.as_ref()?;
        let report = runtime.run(point, ctx);
        for failure in &report.failures {
            tracing::warn!(
                point = %point,
                hook = %failure.hook,
                error = %failure.error,
                timed_out = failure.timed_out,
                "lifecycle hook failed; the turn continues"
            );
        }
        Some(report)
    }

    pub(super) fn run_tool(
        &self,
        name: &str,
        args: Value,
        call_id: &str,
    ) -> anyhow::Result<(bool, String)> {
        // v1.0.125 (review P1-3): publish THIS agent's policy for the duration of
        // the call. Without it, a sub-agent built one level down could only inherit
        // through the `spawn_agent` branch, and every other tool saw a stale/empty
        // context — which is how `intercept`/`bg_scope` were lost.
        let _parent_guard =
            crate::tools::spawn_agent::ParentCtxGuard::install(self.parent_context());
        // v3.0.6 (plan ledger): a plan and the evidence that justifies its ticks
        // must be keyed to ONE task id. The model is never told the real id (it
        // guesses), so publish this run's id for the duration of the call. A
        // thread-local scope (like the guards above) keeps two conversations in one
        // process apart.
        let _plan_scope = crate::plan_ledger::TaskScope::install(&self.config.task_id);
        // v1.1.22: tools that resolve the WORKSPACE (use_skill) must see THIS run's
        // cwd, not whichever Agent::new touched the process-global sandbox last.
        // v5.3.1: when the session is inside a user-visible git worktree, the
        // workspace IS that worktree, so every tool of the session works
        // inside it.
        let session_cwd = crate::session_worktree::effective_cwd(
            &self.config.session_id,
            std::path::Path::new(&self.config.cwd),
        );
        let _cwd_guard = crate::tools::use_skill::ToolCwdGuard::install(session_cwd.clone());
        // v3.2: publish the tool execution context (owner/session/workspace and the
        // nested-call bridge run_code uses). Thread-local stack, restored on drop.
        let nested_policy = NestedPolicy {
            tools: self.tools.clone(),
            providers: self.providers.clone(),
            intercept: self.config.intercept,
            judge_enabled: self.config.judge_enabled,
            provider_id: self.config.provider_id.clone(),
            bg_scope: self.config.bg_scope,
            auto_approve: self.config.auto_approve_subagent,
            cwd: session_cwd.to_string_lossy().to_string(),
            approval_timeout_secs: self.config.approval_timeout_secs,
            judge_timeout_ms: self.config.judge_timeout_ms,
            task_id: self.config.task_id.clone(),
            session_id: self.config.session_id.clone(),
            read_only: self.config.read_only,
            cancel: self.cancel_flag.clone(),
            approval_router: self.approval_router.clone(),
            // v4.0.0 (P1-3): the nested bridge installs the same ambient context on
            // whatever thread it runs (run_code's parallel workers), including the
            // write-ahead checkpoint that gates the nested tool body.
            parent: self.parent_context(),
            on_before_tool: self.on_before_tool.clone(),
            // v4.0.0 QA (B2): nested run_code calls report their own start/finish
            // so the session log records a real tool/result (ok/error) instead of
            // being finalized as cancelled/unknown at turn end.
            on_tool_start: self.on_tool_start.clone(),
            on_tool: self.on_tool.clone(),
        };
        let nested_caller: crate::tool_ctx::NestedToolCaller = {
            let policy = nested_policy;
            std::sync::Arc::new(
                move |tool_name: &str, tool_args: Value, tool_call_id: &str| {
                    nested_tool_call(&policy, tool_name, tool_args, tool_call_id)
                },
            )
        };
        let _tool_ctx_guard = crate::tool_ctx::enter(crate::tool_ctx::ToolExecCtx {
            owner_id: if self.config.session_id.is_empty() {
                self.config.task_id.clone()
            } else {
                self.config.session_id.clone()
            },
            session_id: self.config.session_id.clone(),
            task_id: self.config.task_id.clone(),
            turn: 0,
            cwd: std::path::PathBuf::from(&self.config.cwd),
            read_only: self.config.read_only,
            call_id: call_id.to_string(),
            nested: Some(nested_caller),
            registry: Some(self.tools.clone()),
        });
        // v3.2: publish THIS session's call context for the duration of the tool
        // call so Policy::current() resolves the per-session sandbox override, the
        // session's cwd and its registered writable roots (reference per-call policy).
        let call_ctx_args = serde_json::to_string(&args).unwrap_or_default();
        let _sandbox_call_guard =
            crate::sandbox_policy::CallContextGuard::install(crate::sandbox_policy::CallContext {
                session_id: if self.config.session_id.is_empty() {
                    None
                } else {
                    Some(self.config.session_id.clone())
                },
                cwd: if self.config.cwd.is_empty() {
                    None
                } else {
                    Some(session_cwd.to_string_lossy().to_string())
                },
                call_id: if call_id.is_empty() {
                    None
                } else {
                    Some(call_id.to_string())
                },
                args_json: Some(call_ctx_args),
            });
        // v3.0 R9-H3-4: the process-wide ceiling on concurrently RUNNING tools.
        //
        // Waiting is normal (the queue is bounded and the wait is timed); a refusal
        // is an ordinary tool failure carrying its reason, so the model can send
        // fewer calls and the transcript keeps the explanation. A sub-agent call runs
        // inside a parent call that already holds a permit, so it is not charged
        // again — otherwise one spawn_agent could wait on the permit its own parent
        // is holding.
        let gate_owned: Option<Arc<crate::tool_gate::ToolGate>> = self.config.tool_gate.clone();
        let _permit = if self.config.tool_gate_nested {
            None
        } else {
            let gate: &crate::tool_gate::ToolGate = match gate_owned.as_deref() {
                Some(g) => g,
                None => crate::tool_gate::global(),
            };
            match gate.acquire(None) {
                Ok(permit) => Some(permit),
                Err(refusal) => {
                    tracing::warn!(
                        tool = %name,
                        reason = %refusal.message(),
                        "tool call refused by the concurrency gate"
                    );
                    return Ok((false, refusal.message()));
                }
            }
        };
        // v1.0.99 — once the model touches a tool (looking it up or calling it),
        // keep it on the wire. A failed call must not make the tool disappear:
        // that would turn one bad argument into a lost capability.
        self.mark_loaded(name);
        if name == "tool_help" {
            if let Some(list) = args.get("tools").and_then(|v| v.as_array()) {
                for item in list {
                    if let Some(n) = item.as_str() {
                        self.mark_loaded(n.trim().trim_matches('`'));
                    }
                }
            }
        }
        // P21 task 1: hard gate — Plan (read-only) mode rejects mutating tools,
        // EXCEPT write_file into the plans/ directory (design documents).
        if self.config.read_only && !plan_allowed(name, &args) {
            return Err(anyhow::anyhow!("Plan mode is read-only: tool '{name}' cannot execute here. The only exception is write_file into plans/*.md design documents."));
        }
        // H3: self_evolve compiles and loads arbitrary Rust into this process —
        // gate it behind trust mode (or Full autonomy) so a normal session cannot
        // be turned into a persistent RCE vector by prompt injection.
        if name == "self_evolve"
            && !self.config.trust_mode
            && self.config.autonomy_level != crate::config::AutonomyLevel::Full
        {
            return Err(anyhow::anyhow!(
                "self_evolve is disabled: this tool compiles and loads model-provided Rust code into the current process. \
                 Enable Trust Mode in settings or use the Full autonomy level to use it."
            ));
        }
        let call_id = call_id.to_string();
        // P-fix: forward incremental output to the registered progress callback
        // (the UI streams it as live command output). The callback is invoked
        // with (call_id, name, args_json, delta).
        let args_json = serde_json::to_string(&args).unwrap_or_default();
        let progress: std::sync::Arc<dyn Fn(&str) + Send + Sync> = {
            let handler = self.on_tool_progress.clone();
            let name_owned = name.to_string();
            let args_json = args_json.clone();
            let call_id_owned = call_id.clone();
            std::sync::Arc::new(move |delta: &str| {
                if let Some(cb) = &handler {
                    cb(&call_id_owned, &name_owned, &args_json, delta);
                }
            })
        };
        // P-self-evolve fix: run self_evolve WITHOUT holding a read lock on the
        // active registry, and install it as the session registry so the new
        // tool is registered into the CURRENT session (callable in later turns).
        // A read lock held across the call would deadlock when self_evolve
        // registers its new tool into the same registry (write).
        if name == "self_evolve" {
            let active = self.tools.clone();
            let progress2 = progress.clone();
            let call_id2 = call_id.clone();
            let name2 = name.to_string();
            let args2 = args.clone();
            let res = crate::tools::self_evolve::with_session_registry(active, || {
                let handle = self
                    .tools
                    .read()
                    .tool(&name2)
                    .ok_or_else(|| anyhow::anyhow!("Tool not found: {}", name2))?;
                let start = std::time::Instant::now();
                let out = handle.run_with_progress(args2, &progress2);
                let output = match out {
                    Ok(text) => text,
                    Err(e) => format!("{}{e}", crate::tool::TOOL_ERROR_PREFIX),
                };
                // v3.1.1 (P1-36): the registry's ONE success rule, not is_ok().
                let success = !crate::tool::tool_output_is_error(&output);
                Ok(crate::tool::ToolResult {
                    call_id: call_id2.clone(),
                    name: name2.clone(),
                    success,
                    output,
                    duration_ms: start.elapsed().as_millis() as u64,
                })
            })?;
            return Ok((
                res.success,
                crate::journal::maybe_truncate_output_for(name, &res.output, &call_id),
            ));
        }
        // v3.2: run_code is executed WITHOUT holding the registry read lock so
        // its nested tool calls can re-enter the registry (execute_via_arc).
        if name == "run_code" {
            let progress2 = progress.clone();
            let res = crate::tool::execute_via_arc(&self.tools, name, args, &call_id, &progress2)?;
            return Ok((
                res.success,
                crate::journal::maybe_truncate_output_for(name, &res.output, &call_id),
            ));
        }
        let reg = self.tools.read();
        if name == "spawn_agent" {
            // P13 task 4: pass parent autonomy to the sub-agent (P16 retired
            // allowlist + confirm router). P-fix: also pass read_only so Plan
            // mode's explore sub-agents stay read-only.
            // v1.0.57: sub-agents that request "follow parent" (max_steps 0)
            // inherit this agent's own budget. v1.0.125 (review P1-3): the
            // intercept policy travels with the spawn too.
            let ctx = self.parent_context();
            let res = crate::tools::spawn_agent::with_parent_ctx(ctx, || {
                reg.execute_with_progress(name, args, &call_id, &progress)
            })?;
            // P21 task 3: apply the same truncation rule to the sub-agent summary
            // so a verbose sub-agent can't bloat the main context.
            return Ok((
                res.success,
                crate::journal::maybe_truncate_output_for(name, &res.output, &call_id),
            ));
        }
        // v3.0 P2: the two context tools read the window this run published.
        // Installing it around the call is the same thread-local pattern
        // ask_user uses, so the tool sees the numbers of THIS request.
        if name == "context_budget" || name == "new_context_window" {
            let state = *self.window_state.read();
            let Some(state) = state else {
                return Ok((
                    true,
                    format!(
                        "{name}: this run does not know its context window (no window was \
                         published). Treat the budget as unknown, not unlimited."
                    ),
                ));
            };
            // v3.1.2 (P2-7): reuse the registry read guard already held by this
            // call (`let reg = self.tools.read();` above). A second read() on
            // the same parking_lot RwLock while a writer waits deadlocks.
            let opener = self.on_new_window.clone();
            let res =
                crate::tools::context_window::with_window_state(state, || match (&opener, name) {
                    (Some(op), "new_context_window") => {
                        crate::tools::context_window::with_new_window(op.clone(), || {
                            reg.execute_with_progress(name, args, &call_id, &progress)
                        })
                    }
                    _ => reg.execute_with_progress(name, args, &call_id, &progress),
                })?;
            return Ok((res.success, res.output));
        }
        if name == "context_checkpoint" {
            // v3.0.6 M1: the model asks for a fold. The tool writes into this
            // agent's slot; the LOOP applies it at the next request boundary,
            // so a tool call never rewrites the transcript under itself.
            let slot = self.model_checkpoint.clone();
            let sink: crate::tools::context_window::CheckpointSink = Arc::new(move |cp| {
                *slot.lock() = Some(cp);
            });
            let res = crate::tools::context_window::with_checkpoint_sink(sink, || {
                reg.execute_with_progress(name, args, &call_id, &progress)
            })?;
            return Ok((res.success, res.output));
        }
        if name == "ask_user" {
            // P16: install the ask router so ask_user can reach the UI.
            let router = self.on_ask.clone();
            let res = match router {
                Some(r) => crate::tools::ask_user::with_ask_router(r, || {
                    reg.execute_with_progress(name, args, &call_id, &progress)
                })?,
                None => reg.execute_with_progress(name, args, &call_id, &progress)?,
            };
            return Ok((res.success, res.output));
        }
        let res = reg.execute_with_progress(name, args, &call_id, &progress)?;
        // P21 task 2: runtime truncation (Context Saver).
        Ok((
            res.success,
            crate::journal::maybe_truncate_output_for(name, &res.output, &call_id),
        ))
    }
}
