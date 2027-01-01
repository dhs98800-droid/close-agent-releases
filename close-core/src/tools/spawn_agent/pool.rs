use super::*;

/// Start the worker thread for one child.
///
/// The thread marks itself as a sub-agent (so it cannot spawn deeper) and takes
/// a concurrency slot INSIDE the thread, which keeps the process-wide cap honest
/// even when several batches run at once. A panicking child becomes an Err, not
/// a leaked slot: the SlotGuard is released during unwinding.
pub(super) fn spawn_child_worker(
    spec: &ChildSpec,
    cap: Option<u32>,
    child_depth: u32,
    parent_ctx: &ParentContext,
    inherited: &Option<(Arc<crate::provider::ProviderRegistry>, String)>,
) -> ChildRun {
    let (tx, rx) = std::sync::mpsc::channel();
    let task = spec.task.clone();
    let custom_prompt = spec.custom_prompt.clone();
    let model_override = spec.model_override.clone();
    let read_only_override = spec.read_only_override;
    let max_steps = spec.max_steps;
    let cancel_for_thread = spec.cancel.clone();
    let child_task_id_for_thread = spec.child_task_id.clone();
    let child_cwd_for_thread = spec.cwd.clone();
    let parent_ctx = parent_ctx.clone();
    let inherited = inherited.clone();
    let child_session_for_thread = parent_ctx.session_id.clone();
    let child_name_for_thread = format!(
        "subagent-{}",
        &child_task_id_for_thread.chars().take(8).collect::<String>()
    );

    // v5.3.1: the child gets a HANDLE. The registry keeps an inbox (the
    // next-step queue the agent run loop claims at every step boundary), the
    // cancel flag and a restart closure, so the parent can steer the child
    // while it runs, stop it, or send it another instruction after it
    // finished.
    let inbox = crate::subagent_registry::new_inbox();
    let parent_task_id = crate::journal::current_task();
    let restart_task = task.clone();
    let restart_model = model_override.clone();
    let restart_ctx = parent_ctx.clone();
    let restart_prompt = custom_prompt.clone();
    let restart_read_only = read_only_override;
    let restart_steps = max_steps;
    let restart_inherited = inherited.clone();
    let restart_cwd = child_cwd_for_thread.clone();
    let restart_task_id = child_task_id_for_thread.clone();
    // The restarted round shares the handle's cancel flag, so interrupt_agent
    // still reaches it; the flag is cleared as the new round starts.
    let restart_cancel = cancel_for_thread.clone();
    let restart_fn: crate::subagent_registry::RestartFn = Arc::new(move |message: &str| {
        let combined = format!(
            "{restart_task}\n\n---\n\nFOLLOW-UP INSTRUCTION: {message}"
        );
        restart_cancel.store(false, Ordering::SeqCst);
        run_sub_agent_with_model(
            &combined,
            restart_model.clone(),
            Some(restart_ctx.clone()),
            restart_prompt.clone(),
            restart_read_only,
            restart_steps,
            restart_inherited.clone(),
            restart_cancel.clone(),
            restart_task_id.clone(),
            restart_cwd.clone(),
        )
        .map_err(|e| e.to_string())
    });
    let entry = crate::subagent_registry::register(
        &child_task_id_for_thread,
        &parent_task_id,
        &task,
        &child_session_for_thread,
        inbox,
        cancel_for_thread.clone(),
        restart_fn,
    );
    let entry_id = entry.id.clone();

    let handle = std::thread::spawn(move || {
        // Mark THIS thread as a sub-agent so it cannot spawn deeper.
        DEPTH.with(|d| d.set(child_depth));
        // v3.1.2: automation tools see the parent's conversation and a stable
        // agent name for Team task ownership in child threads too.
        crate::automation::set_current_session(&child_session_for_thread);
        crate::automation::set_current_agent(&child_name_for_thread);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Acquire a concurrency slot (blocks if the cap is reached; the
            // guard releases it on drop, including on panic).
            //
            // v3.0.6 tool audit (T-P1-28): ONLY a sub-agent the MAIN loop
            // started claims a slot. A grandchild (depth 2) runs INSIDE its
            // parent's slot, because the parent is blocked waiting for it:
            // with a cap of 1 — the default for a local model — the old code
            // deadlocked by construction. The depth-1 parent held the only slot
            // and waited for its child; the child waited for a slot that could
            // only be released by the parent. Nothing could break the cycle, and
            // the wait was unbounded, so the whole turn hung.
            //
            // MAX_DEPTH is 2, so one slot covers a subtree of at most two levels
            // and the cap still bounds how many MODEL STREAMS run at once.
            let _slot = if !child_claims_slot(child_depth) {
                None
            } else {
                match acquire_slot_blocking(cap, &child_task_id_for_thread, &cancel_for_thread) {
                    Some(guard) => Some(guard),
                    None => {
                        let shown = cap.map(|c| c.to_string()).unwrap_or_else(|| "unlimited".into());
                        return Err(format!(
                            "cancelled while queued for a concurrency slot (cap {shown})"
                        ));
                    }
                }
            };
            run_sub_agent_with_model(
                &task,
                model_override,
                Some(parent_ctx),
                custom_prompt,
                read_only_override,
                max_steps,
                inherited,
                cancel_for_thread,
                child_task_id_for_thread,
                child_cwd_for_thread,
            )
            .map_err(|e| e.to_string())
        }))
        .unwrap_or_else(|_| Err("panicked".to_string()));
        // v5.3.1: the handle must learn how the child ended, so a parent that
        // waits for it gets the result instead of a timeout.
        crate::subagent_registry::finish(&entry_id, &result);
        let _ = tx.send(result);
    });
    ChildRun {
        handle,
        rx,
        timeout_secs: spec.timeout_secs,
        cancel: spec.cancel.clone(),
        child_task_id: spec.child_task_id.clone(),
        worktree: spec.worktree.clone(),
    }
}

/// Wait for one started child, enforcing ITS timeout and nothing else.
///
/// Returns (reached_its_own_end, result). A timeout requests cooperative
/// cancellation and kills only this child's processes; siblings keep running.
pub(super) fn wait_child(run: ChildRun) -> (bool, Result<String, String>) {
    let received = match run.timeout_secs {
        Some(secs) => run
            .rx
            .recv_timeout(std::time::Duration::from_secs(secs))
            .map_err(|e| match e {
                std::sync::mpsc::RecvTimeoutError::Timeout => Some(secs),
                std::sync::mpsc::RecvTimeoutError::Disconnected => None,
            }),
        // v1.0.61: default = wait for the sub-agent indefinitely. The parent's
        // own loop/cancel controls the overall task lifetime.
        None => run.rx.recv().map_err(|_| None),
    };
    match received {
        Ok(result) => {
            let _ = run.handle.join();
            (true, result)
        }
        Err(Some(secs)) => {
            // CA-002: request cooperative cancellation + kill only THIS
            // sub-agent's child processes. A Rust thread cannot be force-killed,
            // so report that it is still winding down.
            run.cancel.store(true, Ordering::SeqCst);
            crate::process_registry::request_cancel_task(&run.child_task_id);
            let killed = crate::process_registry::kill_processes_for_task(&run.child_task_id);
            tracing::warn!(
                subagent = %run.child_task_id,
                killed_processes = killed,
                "sub-agent timed out; cancellation requested"
            );
            (
                false,
                Err(format!(
                    "timed out after {secs}s (caller limit); cancellation requested, \
                     {killed} child process(es) killed. The worker thread is winding down."
                )),
            )
        }
        Err(None) => {
            let _ = run.handle.join();
            (true, Err("panicked or exited without result".to_string()))
        }
    }
}

/// Run one child to completion on the calling thread.
pub(super) fn run_child_sync(
    spec: &ChildSpec,
    cap: Option<u32>,
    child_depth: u32,
    parent_ctx: &ParentContext,
    inherited: &Option<(Arc<crate::provider::ProviderRegistry>, String)>,
) -> Result<String, String> {
    let run = spawn_child_worker(spec, cap, child_depth, parent_ctx, inherited);
    let (_finished, result) = wait_child(run);
    result
}

/// Whether this batch goes through the pool.
///
/// A single task cannot queue and never shares a cap decision, so it keeps the
/// historical direct path. Async mode returns before any result exists and has
/// nothing to aggregate, so it stays fire-and-forget.
pub(super) fn batch_uses_pool(spec_count: usize, sync: bool) -> bool {
    sync && spec_count > 1
}

/// The configured sub-agent concurrency cap, if the user set one.
///
/// - None      = nothing configured (the pool default applies)
/// - Some(0)   = unlimited (ADR 0006 sentinel)
/// - Some(n)   = that cap
pub(super) fn configured_pool_cap() -> Option<u32> {
    if let Ok(v) = std::env::var("CLOSE_CODE_SUBAGENT_CAP") {
        let t = v.trim();
        if t.is_empty() {
            return Some(0);
        }
        if let Ok(n) = t.parse::<u32>() {
            return Some(n);
        }
    }
    let cfg = crate::config::Config::load_auto();
    let m = cfg.model.clone().unwrap_or_default();
    let is_local = m.base_url.contains("127.0.0.1") || m.base_url.contains("localhost");
    if is_local {
        m.cap_local
    } else {
        m.cap_cloud
    }
}

/// Concurrency for a POOLED batch.
///
/// Precedence: per-call max_concurrency (0 = follow the configured cap), then
/// the configured cap, then DEFAULT_POOL_CONCURRENCY (3). A positive per-call
/// value is clamped to a finite configured cap, exactly like resolve_cap. An
/// unlimited configured cap (0) lets every task run.
pub(super) fn pool_concurrency(
    args: &ToolArgs,
    batch_len: usize,
    configured: Option<u32>,
) -> usize {
    let unlimited = batch_len.max(1);
    match configured {
        Some(0) => unlimited,
        Some(cap) => match resolve_cap(args, Some(cap)) {
            Some(n) if n > 0 => n as usize,
            _ => unlimited,
        },
        None => match args.get("max_concurrency").and_then(|v| v.as_u64()) {
            Some(n) if n > 0 => n as usize,
            _ => DEFAULT_POOL_CONCURRENCY,
        },
    }
}

/// How many tasks may WAIT for a slot (default DEFAULT_MAX_QUEUE), overridable
/// per call with max_queue.
pub(super) fn resolve_max_queue(args: &ToolArgs) -> usize {
    args.get("max_queue")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_QUEUE)
}

/// Watch the parent task's stop flag and cancel the batch when it is set.
///
/// Only THIS batch's parent stop tears the queue down: a Stop in another session
/// (or the process-global flag) must not cancel a healthy batch. Running
/// children are asked to stop too, through their own cancel flags.
pub(super) fn spawn_batch_cancel_watchdog(
    parent_task: String,
    token: CancelToken,
    child_flags: Vec<Arc<AtomicBool>>,
    done: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    if parent_task.is_empty() {
        return None;
    }
    Some(std::thread::spawn(move || {
        while !done.load(Ordering::Relaxed) {
            if token.is_cancelled() {
                break;
            }
            if crate::process_registry::is_task_cancelled(&parent_task) {
                token.cancel();
                for flag in &child_flags {
                    flag.store(true, Ordering::SeqCst);
                }
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }))
}

/// Drive a batch through the pool, resolving each pool task id back to the
/// ChildSpec it was built from.
///
/// The executor is injected so the scheduling policy can be tested without a
/// model, a provider or a real agent loop.
pub(super) fn run_pooled_batch<E>(
    pool: &SubagentPool,
    specs: &[ChildSpec],
    cancel: &CancelToken,
    exec: E,
) -> Result<BatchOutcome, PoolError>
where
    E: Fn(usize, &ChildSpec, &CancelToken) -> Result<String, String> + Sync,
{
    // The pool correlates by id, so encode each child's POSITION in its id.
    //
    // v3.0.6: this is where a pooled batch's deadline is declared. It used to
    // build SubagentTask::new(...) and stop there, so SubagentTask::timeout was
    // always None and the pool's "enforce each task's own deadline" branch was
    // unreachable -- the pool could not expire anything, ever. Every child now
    // hands its own timeout_secs to the pool.
    let tasks: Vec<SubagentTask> = specs
        .iter()
        .map(|spec| {
            let task = SubagentTask::new(spec.pos.to_string(), spec.task.clone());
            match spec.timeout_secs {
                Some(secs) if secs > 0 => task.with_timeout(std::time::Duration::from_secs(secs)),
                _ => task,
            }
        })
        .collect();
    pool.run_batch_with_cancel(tasks, cancel, |task, token| {
        let pos: usize = task.id.parse().unwrap_or(0);
        let Some(spec) = specs.get(pos) else {
            return Err(format!("no sub-agent describes task slot {}", task.id));
        };
        // ONE deadline owner per child. The pool holds the timer now, so the
        // child is started WITHOUT its own: two timers armed for the same
        // second would race, and the loser would report a timeout the pool
        // never saw.
        let mut pooled = spec.clone();
        pooled.timeout_secs = None;
        // The pool cannot pre-empt a thread, so its deadline has to arrive as a
        // cancellation the child honours: this link is what makes an expired
        // pool task actually stop (and kill its processes) instead of being
        // recorded as "timed out" while it kept running.
        let link = TokenLink::start(
            token.clone(),
            spec.cancel.clone(),
            spec.child_task_id.clone(),
        );
        let result = exec(pos, &pooled, token);
        link.finish();
        result
    })
}
