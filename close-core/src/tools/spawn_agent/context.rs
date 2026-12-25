use super::*;

impl ParentBriefGuard {
    pub fn install(brief: String) -> Self {
        let old = PARENT_BRIEF.with(|slot| {
            slot.replace(if brief.trim().is_empty() {
                None
            } else {
                Some(brief)
            })
        });
        Self { old }
    }
}

impl Drop for ParentBriefGuard {
    fn drop(&mut self) {
        let old = self.old.take();
        PARENT_BRIEF.with(|slot| *slot.borrow_mut() = old);
    }
}

/// Build a bounded brief of the parent conversation for a forked child.
pub fn brief_from_messages(task: &str, messages: &[crate::provider::ChatMessage]) -> String {
    crate::advisor::build_brief(task, messages, 24)
}

/// The parent brief installed on this thread, or empty.
pub fn current_parent_brief() -> String {
    PARENT_BRIEF.with(|slot| slot.borrow().clone().unwrap_or_default())
}

/// Run a forked in-process child: the child inherits the parent conversation
/// brief, the parent provider and the parent working directory.
pub(crate) fn run_fork_child(
    task: &str,
    parent_brief: &str,
    task_id: String,
) -> anyhow::Result<String> {
    let inherited = inherited_provider();
    let parent_ctx = capture_parent_context();
    let prompt = if parent_brief.trim().is_empty() {
        format!(
            "You are a forked child agent continuing the parent conversation. No parent transcript was available.\n\nTASK: {task}"
        )
    } else {
        format!(
            "You are a forked child agent continuing the parent conversation below. Treat the parent transcript as context, then complete the new task.\n\n<parent-context>\n{parent_brief}\n</parent-context>\n\nTASK: {task}"
        )
    };
    let cancel = Arc::new(AtomicBool::new(false));
    run_sub_agent_with_model(
        task,
        None,
        Some(parent_ctx),
        Some(prompt),
        None,
        0,
        inherited,
        cancel,
        task_id,
        None,
    )
}

impl Default for ParentContext {
    fn default() -> Self {
        Self {
            autonomy: crate::config::AutonomyLevel::Balanced,
            read_only: false,
            max_steps: 0,
            intercept: crate::intercept::InterceptMode::Smart,
            judge_enabled: true,
            bg_scope: false,
            session_id: String::new(),
            approval_timeout_secs: crate::approval::DEFAULT_TIMEOUT_SECS as u32,
            judge_timeout_ms: 0,
            has_policy: false,
        }
    }
}

impl ProviderInherit {
    pub fn install(providers: Arc<crate::provider::ProviderRegistry>, provider_id: String) -> Self {
        let old = PARENT_PROVIDER.with(|slot| slot.replace(Some((providers, provider_id))));
        Self { old }
    }
}

impl Drop for ProviderInherit {
    fn drop(&mut self) {
        let old = self.old.take();
        PARENT_PROVIDER.with(|slot| *slot.borrow_mut() = old);
    }
}

/// The provider registry + active id installed on the CURRENT thread.
/// `spawn_agent` captures this value before spawning and passes it explicitly;
/// child threads must not re-read this thread-local (it would be empty).
pub fn inherited_provider() -> Option<(Arc<crate::provider::ProviderRegistry>, String)> {
    PARENT_PROVIDER.with(|slot| slot.borrow().clone())
}

impl Default for SubAgentLive {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            task_id: String::new(),
            task: String::new(),
            status: "running".to_string(),
            step: 0,
            tool_calls: 0,
            log: Vec::new(),
            started: now,
            updated: now,
            report_path: String::new(),
            session_id: String::new(),
        }
    }
}

pub(super) fn live_map() -> &'static RwLock<HashMap<String, SubAgentLive>> {
    LIVE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub(super) fn live_push(task_id: &str, line: String) {
    let mut map = live_map().write();
    let trimmed = line.trim_end();
    if trimmed.is_empty() {
        return;
    }
    if let Some(entry) = map.get_mut(task_id) {
        let last = entry.log.last().cloned();
        // Deduplicate consecutive identical lines (streaming repeats).
        if last.as_deref() == Some(trimmed) {
            return;
        }
        entry.log.push(trimmed.to_string());
        if entry.log.len() > LIVE_LOG_CAP {
            let overflow = entry.log.len() - LIVE_LOG_CAP;
            entry.log.drain(0..overflow);
        }
        entry.updated = Instant::now();
    }
}

pub(super) fn live_set_status(task_id: &str, status: &str) {
    let mut map = live_map().write();
    if let Some(entry) = map.get_mut(task_id) {
        entry.status = status.to_string();
        entry.updated = Instant::now();
    }
}

/// Register a sub-agent that is about to run, in the conversation that
/// dispatched it.
///
/// Public because the session scoping is a contract the GUI tests have to drive
/// end to end: they seed one entry per conversation and then ask the HTTP
/// endpoint for one conversation's list.
pub fn live_register(task_id: &str, task: &str, session_id: &str) {
    let mut map = live_map().write();
    let now = Instant::now();
    map.insert(
        task_id.to_string(),
        SubAgentLive {
            task_id: task_id.to_string(),
            task: task.chars().take(200).collect(),
            status: "running".to_string(),
            step: 0,
            tool_calls: 0,
            log: vec!["sub-agent started".to_string()],
            started: now,
            updated: now,
            report_path: String::new(),
            session_id: session_id.to_string(),
        },
    );
}

/// Snapshot of all visible sub-agents (newest started first). The GUI calls
/// this every ~2s to drive the live viewer.
pub fn live_snapshot() -> Vec<SubAgentLive> {
    let map = live_map().read();
    let now = Instant::now();
    let mut out: Vec<SubAgentLive> = map
        .values()
        .filter(|e| {
            let is_finished = e.status != "running";
            let age = now.duration_since(e.updated).as_secs();
            // Keep running entries forever; prune finished ones after TTL.
            !is_finished || age < LIVE_TTL_SECS
        })
        .cloned()
        .collect();
    drop(map);
    // Opportunistic prune of expired entries.
    if out.len() < live_map().read().len() {
        let mut w = live_map().write();
        let now = Instant::now();
        w.retain(|_, e| {
            e.status == "running" || now.duration_since(e.updated).as_secs() < LIVE_TTL_SECS
        });
    }
    out.sort_by(|a, b| b.started.cmp(&a.started));
    out
}

/// R23-A: the visible sub-agents of ONE conversation, newest started first.
///
/// Same TTL rules as `live_snapshot`; an entry with an empty session belongs to
/// no conversation and is never returned.
pub fn live_snapshot_for(session: &str) -> Vec<SubAgentLive> {
    if session.is_empty() {
        return Vec::new();
    }
    live_snapshot()
        .into_iter()
        .filter(|e| e.session_id == session)
        .collect()
}

/// R23-A: how many sub-agents of THIS conversation are running right now.
///
/// Derived from the same entries the list is built from, so the chip and the
/// list can never disagree about one conversation. (The process-wide
/// `running_subagents()` counter stays as it is: it bounds concurrency, it does
/// not describe a conversation.)
pub fn running_for_session(session: &str) -> u32 {
    live_snapshot_for(session)
        .iter()
        .filter(|e| e.status == "running")
        .count() as u32
}

/// The single sub-agent currently visible in live_snapshot for id, if any.
pub fn live_get(task_id: &str) -> Option<SubAgentLive> {
    live_map().read().get(task_id).cloned()
}

/// Run `f` with the parent context installed on this thread (the sub-agent runs
/// synchronously inside the parent's tool call).
pub fn with_parent_ctx(
    ctx: ParentContext,
    f: impl FnOnce() -> anyhow::Result<crate::tool::ToolResult>,
) -> anyhow::Result<crate::tool::ToolResult> {
    // P2-60 same-family second place: restore by Drop guard so a panic inside
    // `f` cannot leave a stale parent context installed on this thread.
    struct Restore(Option<ParentContext>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            PARENT_CTX.with(|slot| *slot.borrow_mut() = old);
        }
    }
    let old = PARENT_CTX.with(|slot| slot.replace(Some(ctx)));
    let _guard = Restore(old);
    f()
}

impl ParentCtxGuard {
    pub fn install(ctx: ParentContext) -> Self {
        let old = PARENT_CTX.with(|slot| slot.replace(Some(ctx)));
        Self { old }
    }
}

impl Drop for ParentCtxGuard {
    fn drop(&mut self) {
        PARENT_CTX.with(|slot| {
            *slot.borrow_mut() = self.old.take();
        });
    }
}

/// Current sub-agent depth (0 = parent, 1 = first-level sub-agent). Used by the
/// UI to label confirm cards ("sub-agent #n request").
pub fn current_subagent_depth() -> u32 {
    DEPTH.with(|d| d.get())
}

/// Capture the current parent context (autonomy + read_only) for passing to
/// spawned sub-agent threads (which don't share thread-local storage).
pub fn capture_parent_context() -> ParentContext {
    PARENT_CTX.with(|slot| slot.borrow().clone().unwrap_or_default())
}

/// Compute the local-model concurrency cap:
/// clamp(floor(available_mem_gb / 2), 1, 8), also bounded by CPU cores.
pub(super) fn local_cap() -> u32 {
    let mem_gb = sys_mem_gb();
    let cpu = sys_cpu_count();
    let from_mem = (mem_gb / 2).max(1);
    from_mem.min(cpu as u64).clamp(1, 8) as u32
}

/// The effective concurrency cap, or `None` for UNLIMITED (UI shows ∞).
///
/// Sentinel semantics (ADR 0006):
///   - env `CLOSE_CODE_SUBAGENT_CAP`: blank or `0` = unlimited; `n>0` = `n`;
///     unset → fall through to config.
///   - `[model].cap_cloud` / `cap_local`: absent (`None`) = product default
///     (cloud 100 / dynamic local); `Some(0)` = unlimited; `Some(n)` = `n`.
/// Local endpoints default to the dynamic [`local_cap`].
pub(super) fn effective_cap() -> Option<u32> {
    if let Ok(v) = std::env::var("CLOSE_CODE_SUBAGENT_CAP") {
        let t = v.trim();
        if t.is_empty() {
            return None; // blank = unlimited
        }
        if let Ok(n) = t.parse::<u32>() {
            return if n == 0 { None } else { Some(n) };
        }
    }
    let cfg = crate::config::Config::load_auto();
    let m = cfg.model.clone().unwrap_or_default();
    // If an explicit [model] points at a local host, use the local cap.
    let is_local = m.base_url.contains("127.0.0.1") || m.base_url.contains("localhost");
    if is_local {
        match m.cap_local {
            None => Some(local_cap()),
            Some(0) => None,
            Some(n) => Some(n),
        }
    } else {
        match m.cap_cloud {
            None => Some(CLOUD_CAP),
            Some(0) => None,
            Some(n) => Some(n),
        }
    }
}

/// v1.0.57: resolve a sub-agent's step budget. Precedence:
///   per-task `max_steps`  >  per-call `max_steps`  >  `[model].subagent_max_steps`
///   >  DEFAULT_SUBAGENT_MAX_STEPS (40).
/// A value of `0` (and config `Some(0)`) means "follow the parent agent"
/// (`parent_max`, falling back to the default when unknown). See
/// `docs/adr/0005-subagent-max-steps.md`.
pub(super) fn resolve_subagent_max_steps(
    item_steps: Option<u64>,
    call_steps: Option<u64>,
    cfg_subagent: Option<u32>,
    parent_max: usize,
) -> usize {
    let follow = if parent_max > 0 {
        parent_max
    } else {
        DEFAULT_SUBAGENT_MAX_STEPS
    };
    if let Some(n) = item_steps.or(call_steps) {
        return if n == 0 { follow } else { n as usize };
    }
    match cfg_subagent {
        None => DEFAULT_SUBAGENT_MAX_STEPS,
        Some(0) => follow,
        Some(n) => n as usize,
    }
}

/// Resolve the per-call concurrency cap. `base = None` means unlimited.
/// Per-call `max_concurrency`: absent or `0` → follow `base`; `n>0` →
/// `min(n, base)` when `base` is finite, else `n` (never clamped to a hard 20).
pub(super) fn resolve_cap(args: &ToolArgs, base: Option<u32>) -> Option<u32> {
    let n = match args.get("max_concurrency").and_then(|v| v.as_u64()) {
        None | Some(0) => return base,
        Some(n) => n as u32,
    };
    match base {
        Some(b) => Some(n.min(b)),
        None => Some(n),
    }
}

pub(super) fn sys_mem_gb() -> u64 {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    // total_memory() returns kB → convert to GB.
    sys.total_memory() / 1024 / 1024
}

pub(super) fn sys_cpu_count() -> u32 {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_cpu_usage();
    sys.cpus().len().max(1) as u32
}

/// Expose current running count (for UI concurrency indicator).
pub fn running_subagents() -> u32 {
    RUNNING.load(Ordering::Relaxed)
}

/// Expose the effective cap (for UI indicator). `None` = unlimited (∞).
pub fn subagent_cap() -> Option<u32> {
    effective_cap()
}
