use super::*;

impl Tool for SpawnAgentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "spawn_agent".into(),
            description: "Spawn parallel sub-agents for subtasks. \
 USE THIS for large-directory exploration, multi-file research, API \
 auditing, and any independent, well-scoped, self-contained sub-tasks \
 (explore a directory, research an API, audit a file, draft a design) \
 so you keep your own context focused. Launch SEVERAL in ONE message \
 to run in PARALLEL; they execute concurrently and return when all complete. \
 Returns a concise summary for each; sub-agents may also write report files. \
 A sub-agent may itself spawn one further level (max depth 2). \
 When ONE call dispatches two or more sub-tasks inside a git repository, \
 each sub-agent runs in its own git worktree (own branch, own cwd) so \
 parallel edits cannot collide; the worktree is kept for inspection \
 unless worktree_cleanup is set."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["tasks"],
                serde_json::json!({
                    "tasks": {
                        "type": "array",
                        "description": "Array of sub-tasks to delegate (1 to unlimited, dynamically capped by user settings). Each sub-agent runs independently.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "task": { "type": "string", "description": "The sub-task description" },
                                "prompt": { "type": "string", "description": "Optional custom prompt/instructions for this specific sub-agent" },
                                "model": { "type": "string", "description": "Optional model override (provider id)" },
                                "read_only": { "type": "boolean", "description": "Optional tri-state. true = force read-only; false = force writable; omitted = inherit the parent agent's mode." },
                                "max_steps": { "type": "integer", "minimum": 0, "description": "Optional step budget for THIS sub-agent. 0 = follow the parent agent's max_steps; omitted = the call default, then [model].subagent_max_steps, then 40." },
                                "timeout_secs": { "type": "integer", "minimum": 0, "description": "Optional wall-clock limit for THIS sub-agent in seconds. 0 or omitted = no limit (the parent agent's loop owns the lifetime)." }
                            },
                            "required": ["task"]
                        },
                        "minItems": 1
                    },
                    "sync": { "type": "boolean", "description": "true (default) blocks until every sub-agent finishes and returns their inline summaries. false = fire-and-forget: sub-agents run in the background (progress in the sub-agents panel, full reports under <data>/reports/) and the call returns immediately.", "default": true },
                    "max_steps": { "type": "integer", "minimum": 0, "description": "Optional default step budget for every sub-agent in this call (a per-task max_steps overrides it). 0 = follow the parent agent's max_steps; omitted = [model].subagent_max_steps, then 40." },
                    "timeout_secs": { "type": "integer", "minimum": 0, "description": "Optional default wall-clock limit for every sub-agent in this call. 0 or omitted = no limit." },
                    "max_concurrency": { "type": "integer", "minimum": 0, "description": "Upper bound on concurrent sub-agents for this call. 0 or omitted = follow the configured cap (which may be unlimited); a positive value is clamped to the configured cap. The configured cap default is 100 for a single task and 3 for a multi-task batch (unlimited when set to blank/0)." },
                    "max_queue": { "type": "integer", "minimum": 0, "description": "How many sub-agents may WAIT for a concurrency slot before a multi-task batch is refused. Default 8; a batch larger than max_concurrency + max_queue fails up front with a clear queue-full error and nothing starts." },
                    "worktree_cleanup": { "type": "boolean", "description": "Only affects batches of 2+ sub-tasks dispatched inside a git repository, where each sub-agent already runs in its own worktree. true = remove those worktrees afterwards, but only when git reports them clean (uncommitted or untracked work is never discarded). false or omitted = keep the worktrees so the changes can be inspected or merged." }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let tasks_value = args.get("tasks").and_then(|v| v.as_array());
        let tasks = match tasks_value {
            Some(arr) if !arr.is_empty() => arr,
            _ => {
                return Err(anyhow::anyhow!(
                    "spawn_agent: missing or empty 'tasks' array"
                ))
            }
        };

        let depth = DEPTH.with(|d| d.get());
        if depth >= MAX_DEPTH {
            // v3.0.10: this used to be Ok(...), i.e. a call that spawned
            // NOTHING reported success: true to the model and on the tool row
            // (the old localized "1 sub-agent dispatched" row for a batch that
            // never started). A refusal is a failed call; the wording is
            // unchanged, only its status.
            return Err(anyhow::anyhow!(
                "spawn_agent: depth limit ({MAX_DEPTH}) reached, cannot spawn deeper"
            ));
        }

        // v1.0.57/v1.0.58: `cap` is a CONCURRENCY bound ONLY — it limits how many
        // sub-agents run at the same time, never how many tasks are accepted.
        // `None` = unlimited (∞). See docs/adr/0006.
        let cap = resolve_cap(&args, effective_cap());
        // W4: async mode (default off unless `sync:false`) — return immediately.
        let sync = args.get("sync").and_then(|v| v.as_bool()).unwrap_or(true);

        // Capture parent context BEFORE spawning threads (thread-local doesn't cross threads).
        let parent_ctx = capture_parent_context();
        // CA-007: capture the provider on THIS thread and pass it explicitly to
        // each child; never read a process-global slot from child threads.
        let inherited = inherited_provider();
        // v1.0.90: remember which conversation this spawn belongs to so a
        // per-session Stop can reach the sub-agents it started. Sub-agent task
        // ids are fresh UUIDs; without this mapping `tasks_for_session()` never
        // saw them and "Stop this session only" left them running.
        let parent_task_id = crate::journal::current_task();
        let parent_session = crate::journal::task_session(&parent_task_id);

        // v1.0.57: resolve each sub-agent's step budget. Precedence: per-task
        // `max_steps` > per-call `max_steps` > `[model].subagent_max_steps` >
        // default 40; 0 = follow the parent. See docs/adr/0005.
        let call_steps = args.get("max_steps").and_then(|v| v.as_u64());
        let call_timeout = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0);
        let cfg_subagent = crate::config::Config::load_auto()
            .model
            .as_ref()
            .and_then(|m| m.subagent_max_steps);
        let parent_max = parent_ctx.max_steps;

        // Per-child worktree isolation. Trigger (BOTH required): this batch
        // carries >= 2 sub-tasks, and the agent's cwd is inside a git working
        // tree. `current_workspace()` is the thread-local workspace the running
        // agent installed (falling back to the sandbox policy), i.e. exactly the
        // cwd the tools of this call would use -- so a non-git or single-task
        // batch keeps the historical shared cwd, untouched.
        let shared_cwd = crate::tools::use_skill::current_workspace();
        let iso_repo = isolation_repo(&shared_cwd, tasks.len());
        let iso_root = worktree_root();
        // Removal is opt-in: a kept worktree is inspectable and mergeable, a
        // removed one is gone. Cleanup still refuses anything git calls dirty.
        let cleanup_worktrees = args
            .get("worktree_cleanup")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let _depth_guard = DepthGuard(depth);
        DEPTH.with(|d| d.set(depth + 1));

        // One ChildSpec per dispatched child, in SUBMISSION order. The policy of
        // HOW a batch runs (concurrency cap, bounded queue, failure isolation,
        // aggregation) is owned by subagent_pool; this loop only DESCRIBES each
        // child. Tasks are never dropped: a batch beyond cap + queue is refused
        // up front with a clear error instead of being silently truncated.
        let mut specs: Vec<ChildSpec> = Vec::with_capacity(tasks.len());
        for (idx, task_val) in tasks.iter().enumerate() {
            // Model-supplied array elements may not be objects; never panic.
            let task_obj = match task_val.as_object() {
                Some(obj) => obj,
                None => continue,
            };
            // T-P1-29: a whitespace-only `task` is not an instruction. It used to
            // pass the non-empty test and start a sub-agent with nothing to do.
            let task = task_obj
                .get("task")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if task.is_empty() {
                continue;
            }
            let custom_prompt = task_obj
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let model_override = task_obj
                .get("model")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            // v1.0.58 (B): tri-state - None (unspecified) inherits the parent.
            let read_only_override: Option<bool> =
                task_obj.get("read_only").and_then(|v| v.as_bool());
            let item_steps = task_obj.get("max_steps").and_then(|v| v.as_u64());
            let max_steps =
                resolve_subagent_max_steps(item_steps, call_steps, cfg_subagent, parent_max);
            let timeout_secs = task_obj
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .filter(|&n| n > 0)
                .or(call_timeout);
            let child_task_id = uuid::Uuid::new_v4().to_string();
            if let Some(sess) = parent_session.as_deref() {
                crate::journal::set_task_session(&child_task_id, sess);
            }
            // Isolation for THIS child. A creation failure degrades to the
            // shared cwd instead of failing the dispatch, and the reason travels
            // into the sub-agent's own result section.
            let iso = match iso_repo.as_ref() {
                Some(repo) => isolate_child(repo, &iso_root, &shared_cwd, &child_task_id),
                None => ChildIsolation::shared(),
            };
            let pos = specs.len();
            specs.push(ChildSpec {
                pos,
                idx,
                task,
                custom_prompt,
                model_override,
                read_only_override,
                max_steps,
                timeout_secs,
                cancel: Arc::new(AtomicBool::new(false)),
                child_task_id,
                cwd: iso.worktree.as_ref().map(|w| w.path.clone()),
                worktree: iso.worktree,
                isolation_line: iso.line,
            });
        }

        if specs.is_empty() {
            // v3.0.6 tool audit (T-P1-29): every element without a non-empty
            // `task` string was skipped, and a batch of NOTHING returned
            // Ok("") — a successful-looking result for a call that started no
            // sub-agent at all. Refuse, and say what a task looks like.
            return Err(anyhow::anyhow!(
                "spawn_agent: none of the {} submitted task(s) has a non-empty `task` string, so no sub-agent was started. Each element of `tasks` must be an object like {{\"task\": \"what the sub-agent should do\"}}.",
                tasks.len()
            ));
        }

        // W4: async mode - hand each sub-agent to a reaper that joins it and
        // releases its slot on completion, then return immediately so the parent
        // keeps streaming. Progress is surfaced via the live sub-agent store and
        // full reports are written to <data>/reports/. Async mode has no inline
        // results to aggregate, so it does not go through the pool; the
        // process-wide slot cap still bounds how many run at once.
        if !sync {
            let started = specs.len();
            for spec in specs.iter() {
                let run = spawn_child_worker(spec, cap, depth + 1, &parent_ctx, &inherited);
                let cleanup_me = if cleanup_worktrees {
                    run.worktree.clone()
                } else {
                    None
                };
                std::thread::spawn(move || {
                    // v1.0.61: background agents have no implicit deadline.
                    //
                    // T-P2-72: `sync:false` silently dropped every per-task
                    // `timeout_secs` — the child ran with no deadline while the
                    // call had accepted a deadline for it. The deadline is
                    // honoured here; a timed-out child is cancelled and its
                    // processes are killed, and the reaper does NOT join it
                    // (a Rust thread cannot be force-killed, and joining would
                    // hang the reaper on exactly the case the deadline exists
                    // for).
                    // v3.1.2 (P2-11): a timed-out child was NOT joined (we
                    // only asked it to stop), so it may still be writing in its
                    // worktree. Only a child that actually finished may have
                    // its checkout cleaned up.
                    let mut child_finished = false;
                    match run.timeout_secs {
                        Some(secs) => match run
                            .rx
                            .recv_timeout(std::time::Duration::from_secs(secs))
                        {
                            Ok(_) => {
                                let _ = run.handle.join();
                                child_finished = true;
                            }
                            Err(_) => {
                                run.cancel.store(true, Ordering::SeqCst);
                                crate::process_registry::request_cancel_task(&run.child_task_id);
                                crate::process_registry::kill_processes_for_task(
                                    &run.child_task_id,
                                );
                                tracing::warn!(
                                    subagent = %run.child_task_id,
                                    secs,
                                    "async sub-agent reached its timeout_secs; cancelled and its processes were killed"
                                );
                            }
                        },
                        None => {
                            let _ = run.rx.recv();
                            let _ = run.handle.join();
                            child_finished = true;
                        }
                    }
                    // Nothing is reported inline in async mode, so cleanup is
                    // best-effort + logged. force stays false: a dirty checkout
                    // is kept, never thrown away.
                    if child_finished {
                        if let Some(wt) = cleanup_me {
                            if let Err(e) = cleanup_worktree(&wt) {
                                tracing::warn!(
                                    path = %wt.path.display(),
                                    error = %e,
                                    "sub-agent worktree kept: cleanup refused"
                                );
                            }
                        }
                    } else if cleanup_me.is_some() {
                        tracing::info!(
                            "timed-out async sub-agent still winding down; its worktree is kept"
                        );
                    }
                });
            }
            let shown = cap.map(|c| c.to_string()).unwrap_or_else(|| "unlimited".into());
            return Ok(format!(
                "[subagent_async] started {started} background sub-agent(s) (concurrency <= {shown}). \
                 They run in parallel; progress appears in the sub-agents panel and full reports \
                 are written under <data>/reports/. Do not wait for their results inline - continue \
                 working, and read the relevant report file when you need it. (Pass sync:true to \
                 block for inline results.)"
            ));
        }

        // Sync mode: one result row per child, in submission order.
        //
        //  * 2+ tasks -> the SubagentPool owns the batch: at most "concurrency"
        //    children run at once, the rest WAIT in a bounded queue, a batch
        //    larger than concurrency + queue is refused before anything starts,
        //    one child failing or timing out never cancels its siblings, and the
        //    batch is marked failed only when nothing succeeded.
        //  * 1 task -> the historical direct path (a single task cannot queue).
        let mut rows: Vec<ChildEndRow> = Vec::with_capacity(specs.len());
        // Worktrees created for this batch: (task index, worktree, whether the
        // child reached its own end). A timed-out child may still be winding
        // down, so its worktree is never touched.
        let mut created: Vec<(usize, Worktree, bool)> = Vec::new();
        let mut batch_note: Option<String> = None;
        let mut all_failed = false;

        if batch_uses_pool(specs.len(), sync) {
            let concurrency = pool_concurrency(&args, specs.len(), configured_pool_cap());
            let max_queue = resolve_max_queue(&args);
            let pool = SubagentPool::new(concurrency).with_max_queue(max_queue);
            let token = CancelToken::new();
            // The pool keeps only a truncated summary, so the exact text each
            // child produced is stored here; the BatchOutcome drives the verdict
            // (ok / failed / cancelled) of every task.
            let texts: Vec<parking_lot::Mutex<Option<Result<String, String>>>> = specs
                .iter()
                .map(|_| parking_lot::Mutex::new(None))
                .collect();

            // A Stop on the parent's task ends the batch; nothing else does.
            let done = Arc::new(AtomicBool::new(false));
            let watchdog = spawn_batch_cancel_watchdog(
                parent_task_id.clone(),
                token.clone(),
                specs.iter().map(|s| s.cancel.clone()).collect(),
                done.clone(),
            );
            let outcome = run_pooled_batch(&pool, &specs, &token, |pos, spec, _batch| {
                let result = run_child_sync(spec, cap, depth + 1, &parent_ctx, &inherited);
                *texts[pos].lock() = Some(result.clone());
                match &result {
                    Ok(text) => Ok(summarize(text, crate::subagent_pool::DEFAULT_SUMMARY_CHARS)),
                    Err(reason) => Err(reason.clone()),
                }
            });
            done.store(true, Ordering::Relaxed);
            if let Some(handle) = watchdog {
                let _ = handle.join();
            }
            let outcome: BatchOutcome = match outcome {
                Ok(outcome) => outcome,
                Err(refusal) => {
                    // v3.1.2 (P2-12): nothing started (queue full). The
                    // worktrees and branches were created while building the
                    // specs, before the queue check; they belonged to a batch
                    // that never ran, so release them unconditionally instead
                    // of leaking .git/worktrees and close/wt/* silently. If a
                    // release fails, the error names the checkout.
                    let mut kept: Vec<String> = Vec::new();
                    for spec in &specs {
                        if let Some(wt) = spec.worktree.as_ref() {
                            if let Err(e) = cleanup_worktree(wt) {
                                kept.push(format!("{} ({e})", wt.path.display()));
                            }
                        }
                    }
                    let leftover = if kept.is_empty() {
                        String::new()
                    } else {
                        format!(" Worktrees left behind: {}.", kept.join("; "))
                    };
                    return Err(anyhow::anyhow!("spawn_agent: {refusal}{leftover}"));
                }
            };

            for (pos, spec) in specs.iter().enumerate() {
                // The POOL's verdict wins for a deadline. Once the pool expires
                // a task it also asks the child to stop, and a stopping child
                // can still hand back a perfectly fine-looking answer --
                // reporting that as Done would tell the model a timed-out
                // sub-agent finished its work.
                let pooled_timeout = outcome
                    .results
                    .iter()
                    .find(|r| r.id == spec.pos.to_string())
                    .filter(|r| r.timed_out())
                    .map(|_| match spec.timeout_secs {
                        Some(secs) => format!(
                            "timed out after {secs}s (batch deadline); the sub-agent was told to stop and its child processes were killed"
                        ),
                        None => "timed out (batch deadline); the sub-agent was told to stop and its child processes were killed".to_string(),
                    });
                let ended = match pooled_timeout {
                    Some(reason) => ChildEnd::Failed(reason),
                    None => match texts[pos].lock().take() {
                        Some(result) => child_end_from_result(result),
                        // The pool never started it: the batch was cancelled.
                        None => ChildEnd::Cancelled,
                    },
                };
                let finished = matches!(ended, ChildEnd::Done(_));
                rows.push(ChildEndRow {
                    idx: spec.idx,
                    isolation: spec.isolation_line.clone(),
                    ended,
                });
                if let Some(wt) = spec.worktree.clone() {
                    created.push((spec.idx, wt, finished));
                }
            }

            // Only an EXCEPTIONAL batch gets a footer; the happy path keeps the
            // exact text the pre-pool implementation produced.
            if outcome.cancelled > 0 {
                batch_note = Some(format!(
                    "=== Batch ===\nbatch cancelled: {} of {} sub-agent(s) never started.\n",
                    outcome.cancelled,
                    outcome.total()
                ));
            } else if outcome.all_failed() {
                batch_note = Some(format!(
                    "=== Batch ===\nall {} sub-agent(s) failed; no result was produced.\n",
                    outcome.total()
                ));
            }
            all_failed = outcome.all_failed();
        } else {
            for spec in specs.iter() {
                let run = spawn_child_worker(spec, cap, depth + 1, &parent_ctx, &inherited);
                let worktree = run.worktree.clone();
                let (finished, result) = wait_child(run);
                let ended = child_end_from_result(result);
                rows.push(ChildEndRow {
                    idx: spec.idx,
                    isolation: spec.isolation_line.clone(),
                    ended,
                });
                if let Some(wt) = worktree {
                    created.push((spec.idx, wt, finished));
                }
            }
            all_failed = rows.iter().all(|r| !matches!(r.ended, ChildEnd::Done(_)));
        }

        let mut combined = render_sections(&rows);
        if let Some(note) = batch_note {
            combined.push_str(&note);
            combined.push('\n');
        }

        // Worktree lifecycle. Default = KEEP: an inspectable, mergeable checkout
        // is the point of the feature, and deleting one is irreversible.
        // Removal happens only on an explicit worktree_cleanup, only for a child
        // that reached its own end, and always with force = false -- a dirty or
        // locked checkout is kept and the refusal is reported.
        if !created.is_empty() {
            combined.push_str("=== Worktrees ===\n");
            for (idx, wt, finished) in &created {
                let outcome = if !cleanup_worktrees {
                    format!("kept, branch {}", wt.branch)
                } else if !*finished {
                    format!("kept -- sub-agent still winding down, branch {}", wt.branch)
                } else {
                    match cleanup_worktree(wt) {
                        Ok(()) => "removed".to_string(),
                        Err(e) => format!("kept -- cleanup refused: {e}"),
                    }
                };
                combined.push_str(&format!(
                    "sub-agent {}: {} -- {outcome}\n",
                    idx + 1,
                    wt.path.display()
                ));
            }
        }

        let rendered = combined.trim_end().to_string();
        if all_failed {
            // A call that produced no successful child is a failed call, not
            // success=true with the failure buried in the body text.
            return Err(anyhow::anyhow!("{rendered}"));
        }
        Ok(rendered)
    }
}

pub(super) fn run_sub_agent_with_model(
    task: &str,
    model_override: Option<String>,
    parent_ctx: Option<ParentContext>,
    custom_prompt: Option<String>,
    read_only_override: Option<bool>,
    max_steps: usize,
    inherited: Option<(Arc<crate::provider::ProviderRegistry>, String)>,
    cancel: Arc<AtomicBool>,
    task_id: String,
    // Where this child must run: Some(worktree path) when the batch qualified
    // for isolation; None keeps the historical shared cwd.
    workdir: Option<PathBuf>,
) -> anyhow::Result<ToolOutput> {
    use crate::config::Config;
    use crate::openai_provider::{OpenAIConfig, OpenAIProvider};
    use crate::provider::ProviderRegistry;
    use crate::tool::ToolRegistry;
    use crate::tools::register_builtins;

    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    register_builtins(&tools.read());

    // v1.0.9: prefer the parent session's provider registry (installed by the
    // parent Agent::run_from). This is what makes GUI sub-agents use the SAME
    // model/config the parent is using. Only when no parent provider exists
    // (standalone CLI) do we fall back to building one from the file's
    // [[providers]] array.
    let parent_ctx = parent_ctx.or_else(|| Some(capture_parent_context()));
    if let Some((providers, provider_id)) = inherited {
        let effective_provider_id = model_override.unwrap_or(provider_id);
        return run_sub_agent_inner_scoped(
            providers,
            tools,
            effective_provider_id,
            task,
            parent_ctx,
            custom_prompt,
            read_only_override,
            max_steps,
            Some(task_id),
            Some(cancel),
            workdir,
        );
    }

    let cfg = Config::load_auto();
    let providers = Arc::new(ProviderRegistry::new());

    let mut provider_id = "mock".to_string();
    if let Some(pc) = cfg.providers.first() {
        let oai = OpenAIConfig::from_provider_config(pc);
        providers.register(OpenAIProvider::new(oai)?);
        provider_id = pc.id.clone();
    }

    let effective_provider_id = model_override.unwrap_or(provider_id);
    run_sub_agent_inner_scoped(
        providers,
        tools,
        effective_provider_id,
        task,
        parent_ctx,
        custom_prompt,
        read_only_override,
        max_steps,
        Some(task_id),
        Some(cancel),
        workdir,
    )
}

pub(super) fn run_sub_agent_inner_scoped(
    providers: Arc<crate::provider::ProviderRegistry>,
    tools: Arc<RwLock<crate::tool::ToolRegistry>>,
    provider_id: String,
    task: &str,
    parent_ctx: Option<ParentContext>,
    custom_prompt: Option<String>,
    read_only_override: Option<bool>,
    max_steps: usize,
    task_id_override: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
    workdir: Option<PathBuf>,
) -> anyhow::Result<ToolOutput> {
    use crate::agent::{Agent, AgentConfig};
    // P13 task 4: inherit the parent's autonomy (P16 retired allowlist/confirm).
    let autonomy = parent_ctx
        .as_ref()
        .map(|ctx| ctx.autonomy)
        .unwrap_or(crate::config::AutonomyLevel::Balanced);
    // v1.0.58 (B): tri-state. Unspecified (None) INHERITS the parent mode;
    // explicit true/false forces read-only / writable. The old `|| parent.read_only`
    // could never turn a writable sub-agent ON (the default was always true).
    let parent_read_only = parent_ctx
        .as_ref()
        .map(|ctx| ctx.read_only)
        .unwrap_or(false);
    let read_only = read_only_override.unwrap_or(parent_read_only);

    let task_id = task_id_override.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    crate::process_registry::clear_cancel_task(&task_id);
    // v1.0.125 (review P1-3): inherit the parent's intercept policy. A sub-agent
    // used to reset to `smart` + bg_scope=false, so `block`/`off` and "no user in
    // this job" were both lost one level down.
    let policy = parent_ctx.clone().unwrap_or_default();
    // R23-A: which conversation this sub-agent belongs to. The parent context
    // carries it (it is the running agent's own `session_id`); `task_session` is
    // the fallback, and it is written at dispatch time — before this thread
    // starts. An empty result means "no conversation" (a CLI run, a direct tool
    // call): the entry is then served to nobody.
    let live_session = if policy.session_id.is_empty() {
        crate::journal::task_session(&task_id).unwrap_or_default()
    } else {
        policy.session_id.clone()
    };
    // v1.0.8: register the live entry so the GUI can show where the sub-agent
    // is right now.
    live_register(&task_id, task, &live_session);

    // v1.0.8: forward the sub-agent's internal activity into the live store.
    // Text deltas, reflections and tool calls all become visible lines.
    let tid_text = task_id.clone();
    // v4.0.4: a sub-agent inherits the same Config-owned runtime fields as its
    // parent (max_tokens, wire/window, reasoning, media caps, max_turn_secs,
    // context thresholds, retry policy, ...). Parent policy fields below still
    // win over the config where the parent's call context is authoritative.
    let sub_cfg = crate::config::Config::load_auto();
    let mut ac = AgentConfig::default();
    ac.apply_config(&sub_cfg);
    // v1.0.57: caller/config-resolved budget (was a hardcoded 6).
    ac.max_steps = max_steps;
    ac.provider_id = provider_id;
    ac.autonomy_level = autonomy;
    ac.read_only = read_only;
    ac.task_id = task_id.clone();
    ac.intercept = policy.intercept;
    ac.judge_enabled = policy.judge_enabled;
    ac.bg_scope = policy.bg_scope;
    // A sub-agent is delegated work: smart auto-approves its high-risk
    // calls instead of asking the user. block/bg_scope/sandbox still apply.
    ac.auto_approve_subagent = true;
    // v3.0 R9-H3-4: the parent call already holds a permit on the tool
    // ceiling; charging the child again would let spawn_agent wait on the
    // permit its own parent is holding. The sub-agent pool has its own
    // cap (cap_cloud / cap_local), so this stays bounded.
    ac.tool_gate_nested = true;
    ac.session_id = policy.session_id.clone();
    ac.approval_timeout_secs = policy.approval_timeout_secs;
    ac.judge_timeout_ms = policy.judge_timeout_ms;
    // Isolation lands HERE: `cwd` is what the run uses as its workspace --
    // it builds the system prompt and is installed for the tool layer -- so
    // pointing it at the child's worktree is what actually keeps two
    // parallel children out of each other's checkout. None keeps the
    // historical shared cwd (the process cwd) untouched.
    ac.cwd = workdir
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string())
        });
    let mut agent = Agent::new(providers, tools, ac)
        // v4.0.4: sub-agents use the same [compaction] engine as their parent.
        .with_compaction_engine(std::sync::Arc::new(sub_cfg.compaction_engine()))
        .with_text_delta({
            let tid = tid_text.clone();
            move |text| {
                live_push(&tid, text.to_string());
            }
        })
        .with_reflection({
            let tid = tid_text.clone();
            move |text| {
                live_push(&tid, format!("[thinking] {text}"));
            }
        })
        .with_tool_start({
            let tid = tid_text.clone();
            move |_call_id, name, _args| {
                live_push(&tid, format!("[tool] {name}"));
            }
        })
        .with_tool_trace({
            let tid = tid_text.clone();
            move |_call_id, name, _args, status, ms, result| {
                let first = result
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect::<String>();
                if status == "ok" {
                    live_push(&tid, format!("[tool done] {name} ({ms}ms): {first}"));
                } else {
                    live_push(&tid, format!("[tool {status}] {name} ({ms}ms): {first}"));
                }
            }
        })
        .with_model_retry({
            let tid = tid_text.clone();
            move |evt| {
                if let Some((cur, total)) = evt {
                    live_push(&tid, format!("[retry] model call {cur}/{total}"));
                }
            }
        });
    // v1.0.126: a sub-agent does NOT get the user's approval router. Its
    // high-risk calls are auto-approved by `auto_approve_subagent`; if that
    // flag is ever false (a hand-built test child), no router means "refuse",
    // never "silently allow".
    // CA-002: cooperative cancellation flag owned by the spawning parent.
    if let Some(flag) = cancel {
        agent = agent.with_cancel(flag);
    }
    // v5.3.1: the child runs with the inbox its HANDLE points at, so a
    // message the parent sends while the child is running is picked up at the
    // child's next step boundary (the run loop claims the next-step queue
    // there).
    if let Some(entry) = crate::subagent_registry::find_by_task_id(&task_id) {
        agent = agent.with_inbox(entry.inbox);
    }

    // Save the parent task before running the sub-agent: agent.run() sets the
    // thread-local current task (empty for a sub-agent), which would silently
    // wipe the parent task's journal/undo bookkeeping on return.
    let parent_task = crate::journal::current_task();
    // Also isolate the sub-agent's read/CAS tracking: a fresh sub-agent calls
    // file_session::reset(), which would wipe the parent's read-before-edit
    // records and CAS baselines and break the parent's next edit_file.
    let fs_snapshot = crate::tools::file_session::snapshot();
    // Prepend custom prompt to task if provided
    let full_task = custom_prompt
        .map(|p| format!("{p}\n\n---\n\nTASK: {task}"))
        .unwrap_or_else(|| task.to_string());
    let run_result = agent.run(&full_task);
    crate::journal::set_current_task(&parent_task);
    crate::process_registry::clear_cancel_task(&task_id);
    fs_snapshot.restore();
    // v1.0.90: a FAILED sub-agent must still leave the live store. The old
    // `let outcome = outcome?` returned before `live_set_status`, and
    // `live_snapshot` keeps every entry whose status is "running" FOREVER
    // (no TTL for running) — so a crashed sub-agent showed a spinner in the
    // panel permanently and could never be dismissed.
    let outcome = match run_result {
        Ok(o) => o,
        Err(e) => {
            live_set_status(&task_id, "error");
            live_push(&task_id, format!("error: {e}"));
            record_finished(&task_id);
            crate::journal::forget_task_session(&task_id);
            return Err(e);
        }
    };
    let answer = outcome.answer.clone();

    // v1.0.8: mark the live entry done/error.
    live_set_status(
        &task_id,
        if outcome.cancelled {
            "cancelled"
        } else {
            "done"
        },
    );
    let summary_line = first_line(&answer, 120);
    live_push(
        &task_id,
        if outcome.cancelled {
            "stopped (user pressed Stop)".to_string()
        } else {
            format!("done: {summary_line}")
        },
    );

    // P12 task 3: write the FULL report to <data>/reports/<task_id>.md with a
    // table of contents (## sections). No 800-char truncation.
    // v1.0.90: best-effort. A failed report write must NOT turn a successful
    // sub-agent into an error handed back to the parent — the work is done,
    // only the summary file is missing. (This used to `?`.)
    let report_path = match write_report(
        &task_id,
        &full_task,
        &answer,
        outcome.steps,
        outcome.tool_calls,
        outcome.duration_ms,
    ) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(subagent = %task_id, error = %e, "sub-agent report write failed");
            live_push(&task_id, format!("report write failed: {e}"));
            std::path::PathBuf::new()
        }
    };
    // v1.0.8: attach the report path to the live entry so the GUI's done-item
    // can offer "open report".
    {
        let mut map = live_map().write();
        if let Some(entry) = map.get_mut(&task_id) {
            entry.report_path = report_path.to_string_lossy().to_string();
        }
    }
    // v3.0 R8-F3: the finished list is not memory-only. See record_finished.
    record_finished(&task_id);

    // Return only a 2-3 line inline status to the parent (what was done /
    // conclusion / report path). The parent reads the report file on demand.
    // M6: cap inline result to prevent context explosion.
    // The task is over: drop its session mapping so per-session Stop stops
    // seeing it (and the map does not grow without bound).
    crate::journal::forget_task_session(&task_id);
    let report_note = if report_path.as_os_str().is_empty() {
        "(report file could not be written)".to_string()
    } else {
        report_path.display().to_string()
    };
    if outcome.cancelled {
        // A stopped child is NOT a completed result: the parent model must see
        // that the delegation was cancelled, never a done: summary.
        let partial = first_line(&answer, 80);
        let detail = if partial.is_empty() {
            format!("the sub-agent was stopped before producing an answer (report: {report_note})")
        } else {
            format!("the sub-agent was stopped; partial output: {partial} (report: {report_note})")
        };
        return Err(anyhow::anyhow!("{CANCELLED_RESULT_PREFIX} {detail}"));
    }
    let done = first_line(&answer, 80);
    let conclusion = last_line(&answer, 80);
    let inline = format!(
        "{REPORT_MARKER} {}\ndone: {}\nconclusion: {}\nreport: {}",
        report_note, done, conclusion, report_note
    );
    // Cap at 20KB to avoid blowing up the parent's context.
    const MAX_INLINE: usize = 20_000;
    if inline.len() > MAX_INLINE {
        let capped: String = inline.chars().take(MAX_INLINE).collect();
        Ok(format!(
            "{}...<truncated, {} bytes total, see report: {}>",
            capped,
            inline.len(),
            report_path.display()
        ))
    } else {
        Ok(inline)
    }
}
