//! Per-tool-call execution context.
//!
//! Most tools in Close only receive ToolArgs. A handful of v3.2 tools need
//! the identity and workspace of the call that is running — present records
//! deliveries for the calling session, terminal_* isolates sessions per
//! agent, run_code bridges nested calls back through the guarded pipeline,
//! and session_* authorizes reads against the caller's workspace.
//!
//! The context rides a thread-local stack, exactly like use_skill::ToolCwdGuard
//! and context_window::with_window_state: the agent installs it around every
//! tool call (including calls made from the scoped threads that run
//! concurrency-safe tools), and a direct unit-test call simply sees the
//! defaults.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

/// A nested-tool bridge installed by the Agent for run_code.
///
/// Arguments: tool name, JSON arguments, synthetic call id. The result is the
/// same (success, output) pair Agent::run_tool returns, so a program sees
/// exactly the error surface a model-direct call would have seen.
pub type NestedToolCaller =
    Arc<dyn Fn(&str, serde_json::Value, &str) -> anyhow::Result<(bool, String)> + Send + Sync>;

/// Identity and workspace of the call currently executing on this thread.
#[derive(Clone)]
pub struct ToolExecCtx {
    /// Owning agent/session identity for owner-isolated resources.
    pub owner_id: String,
    /// Durable session id (AgentConfig::session_id).
    pub session_id: String,
    /// Per-run task id (AgentConfig::task_id).
    pub task_id: String,
    /// Turn/step ordinal when the host knows it (0 otherwise).
    pub turn: u64,
    /// Workspace directory of this call.
    pub cwd: PathBuf,
    /// True when the run is in Plan (read-only) mode.
    pub read_only: bool,
    /// Call id of the outer tool invocation.
    pub call_id: String,
    /// Nested-call bridge for run_code; None outside an Agent.
    pub nested: Option<NestedToolCaller>,
    /// Shared registry handle, for tools (PTC parallel scheduling) that need
    /// registry metadata such as execution_mode.
    pub registry: Option<Arc<parking_lot::RwLock<crate::tool::ToolRegistry>>>,
}

impl Default for ToolExecCtx {
    fn default() -> Self {
        Self {
            owner_id: "default".to_string(),
            session_id: String::new(),
            task_id: String::new(),
            turn: 0,
            cwd: crate::tools::use_skill::current_workspace(),
            read_only: false,
            call_id: String::new(),
            nested: None,
            registry: None,
        }
    }
}

impl ToolExecCtx {
    /// Owner key used by owner-isolated registries. Falls back to the session,
    /// then the task, then "default".
    pub fn owner_key(&self) -> String {
        for candidate in [self.owner_id.trim(), self.session_id.trim(), self.task_id.trim()] {
            if !candidate.is_empty() && candidate != "default" {
                return candidate.to_string();
            }
        }
        if !self.session_id.trim().is_empty() {
            return self.session_id.trim().to_string();
        }
        "default".to_string()
    }
}

thread_local! {
    static STACK: RefCell<Vec<ToolExecCtx>> = const { RefCell::new(Vec::new()) };
}

/// Guard returned by enter: pops the context when the call leaves scope.
pub struct CtxGuard;

impl Drop for CtxGuard {
    fn drop(&mut self) {
        STACK.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

fn snapshot_for_off_runtime() -> Option<crate::util::ThreadSnapshot> {
    let ctx = current()?;
    Some(Box::new(move || {
        // The scoped worker thread in util::off_runtime ends right after the
        // tool body returns, so leaving the context on its stack is safe.
        let guard = enter(ctx);
        std::mem::forget(guard);
    }))
}

fn ensure_bridge() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| crate::util::register_thread_bridge(snapshot_for_off_runtime));
}

/// Install ctx for the current thread; restores the previous context on drop.
pub fn enter(ctx: ToolExecCtx) -> CtxGuard {
    ensure_bridge();
    STACK.with(|s| s.borrow_mut().push(ctx));
    CtxGuard
}

/// Run f with ctx installed.
pub fn with_ctx<T>(ctx: ToolExecCtx, f: impl FnOnce() -> T) -> T {
    let _g = enter(ctx);
    f()
}

/// The innermost context, if any.
pub fn current() -> Option<ToolExecCtx> {
    STACK.with(|s| s.borrow().last().cloned())
}

/// The innermost context, or defaults derived from the process workspace.
pub fn current_or_default() -> ToolExecCtx {
    current().unwrap_or_default()
}

/// The owning identity of this call (for owner-isolated terminal sessions).
pub fn current_owner() -> String {
    current_or_default().owner_key()
}

/// The workspace directory of this call.
pub fn current_cwd() -> PathBuf {
    current_or_default().cwd
}
