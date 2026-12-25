//! Global sub-process registry for hard cancellation.
//!
//! Long-running tools (e.g. python_exec) register their child processes here
//! under a unique call id. When a cancel is requested the runtime sets a global
//! cancel flag and calls `kill_all_registered()`; every registered process is
//! killed (Windows: `taskkill /F /T` for the process tree; Unix: SIGKILL).
//!
//! Entries are removed when the tool finishes/errors to avoid leaks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Global "please stop" flag. Set by the runtime when a cancel is requested;
/// checked by tools that loop while waiting on a child process.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// v1.0.62 (CA-002): per-task cancellation scopes. A timed-out sub-agent gets
/// its own flag, so it can stop without cancelling every other session.
fn cancel_tasks() -> &'static Mutex<std::collections::HashSet<String>> {
    static SET: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    SET.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

#[derive(Clone)]
struct ProcEntry {
    #[allow(dead_code)]
    call_id: String,
    task_id: String,
    /// Identity of the process at registration (see [`process_start_token`]).
    ///
    /// v3.0.6 (P1): a bare pid is not an identity. A leaked entry -- the tool
    /// panicked, or the process died without the removal running -- kept its
    /// number, and once the OS handed that number to something unrelated, Stop
    /// killed that unrelated process. The start token makes "the same pid" and
    /// "the same process" different questions.
    start_token: Option<String>,
}

/// A cheap identity for a running process, or None when this platform cannot
/// tell us.
///
/// The start time is the smallest fact that separates "the same process" from
/// "the same number". All platform work lives here: every platform compiles, and
/// a platform without a source returns None, which the caller treats as "cannot
/// verify" (the old behaviour) rather than "different process".
fn process_start_token(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Field 22 (1-based) is starttime. The command name is parenthesised
        // and may itself contain spaces, so split after the LAST ')'.
        let tail = raw.rsplit_once(')')?.1;
        let field = tail.split_whitespace().nth(19)?;
        return Some(format!("linux:{field}")); 
    }
    #[cfg(target_os = "macos")]
    {
        // `ps` ships with the base system; lstart has one-second resolution,
        // which separates two processes that ever shared a pid in practice.
        let out = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return if text.is_empty() {
            None
        } else {
            Some(format!("macos:{text}"))
        };
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Kill `pid` only when it is still the process that was recorded.
///
/// Returns true when the signal was sent (or when the platform cannot verify
/// and the entry is treated as live, which is the old behaviour).
fn kill_if_same_process(pid: u32, recorded: Option<&str>) -> bool {
    let same = match recorded {
        Some(token) => process_start_token(pid).as_deref() == Some(token),
        None => true,
    };
    if same {
        kill_process_tree(pid);
    } else {
        tracing::warn!(
            pid,
            "process registry: pid now belongs to a different process, not killing it"
        );
    }
    same
}

/// Registry of live child processes (pid → call id + owning task).
fn registry() -> &'static Mutex<HashMap<u32, ProcEntry>> {
    static REGISTRY: std::sync::OnceLock<Mutex<HashMap<u32, ProcEntry>>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// P12 task 4: a process that timed out but was NOT killed ("hanging"). It keeps
/// running in the background until the model escalates (extend/kill/pivot), the
/// user hits Stop, or the 30-minute backboard fires.
#[derive(Debug, Clone)]
pub struct HangingProcess {
    pub pid: u32,
    pub call_id: String,
    pub tool: String,
    pub started_at: std::time::Instant,
    pub extensions: u32,
    /// Identity of the process at registration; see [`process_start_token`].
    /// A hanging process can sit here for 30 minutes, which is exactly long
    /// enough for its pid to be reused.
    start_token: Option<String>,
}

/// Registry of hanging processes, keyed by call id.
fn hanging() -> &'static Mutex<HashMap<String, HangingProcess>> {
    static HANGING: std::sync::OnceLock<Mutex<HashMap<String, HangingProcess>>> = std::sync::OnceLock::new();
    HANGING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Reset the global cancel flag (called at the start of each agent task).
///
/// P2-44: this resets the process-global Stop flag ONLY. The per-task cancel
/// scopes in `cancel_tasks()` belong to tasks in flight in other sessions and
/// sub-agents; clearing the whole set here meant a new top-level task starting
/// in one window silently un-cancelled a Stop that had been issued for another
/// task. A scope is removed by `clear_cancel_task` when its own task ends.
pub fn reset_cancel() {
    CANCEL.store(false, Ordering::Relaxed);
}

/// Set the global cancel flag (called when the user hits Stop).
pub fn request_cancel() {
    CANCEL.store(true, Ordering::Relaxed);
}

/// Whether a cancel has been requested (polled by long-running tools).
pub fn is_cancel_requested() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

/// v1.0.62: cancel one task/sub-agent without touching other sessions.
pub fn request_cancel_task(task_id: &str) {
    if task_id.is_empty() {
        return;
    }
    if let Ok(mut s) = cancel_tasks().lock() {
        s.insert(task_id.to_string());
    }
}

pub fn clear_cancel_task(task_id: &str) {
    if let Ok(mut s) = cancel_tasks().lock() {
        s.remove(task_id);
    }
}

pub fn is_task_cancelled(task_id: &str) -> bool {
    !task_id.is_empty()
        && cancel_tasks()
            .lock()
            .map(|s| s.contains(task_id))
            .unwrap_or(false)
}

/// v1.0.123: thread-local "this thread belongs to a background job" scope.
///
/// A background job must survive the PARENT turn's Stop (the user pressed Stop
/// on the conversation, not on the job). The parent Stop tears down everything
/// the process registry knows about and flips the process-GLOBAL cancel flag —
/// both would kill a job that is supposed to keep running until `bg_stop`.
///
/// Inside this scope `is_cancel_requested_here()` ignores the global flag and
/// only honours the job's OWN per-task cancel token (`bgjob:<id>`), which is
/// exactly what `bg_stop` sets.
///
/// PREMISE: the scope is a thread-local, so the runner must stay on ONE thread.
/// `crate::util::off_runtime` (util.rs:358) moves the closure to a fresh thread
/// when called from inside a Tokio runtime — that new thread would NOT be in
/// the bg scope. Today every runner is a bare `std::thread`, so the premise
/// holds; do not start a runner from a Tokio worker without re-entering the
/// scope on the thread that actually runs the work.
thread_local! {
    static IN_BG_SCOPE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark the current thread as belonging to a background job.
pub fn enter_bg_scope() {
    IN_BG_SCOPE.with(|c| c.set(true));
}

/// Leave the background-job scope (no-op when it was never entered).
pub fn exit_bg_scope() {
    IN_BG_SCOPE.with(|c| c.set(false));
}

/// Whether the current thread is running inside a background job.
pub fn in_bg_scope() -> bool {
    IN_BG_SCOPE.with(|c| c.get())
}

/// Combined check used by tools running on an agent thread: global Stop OR the
/// current task's own cancellation scope.
///
/// v1.0.123: inside a bg scope the process-global flag is deliberately NOT
/// consulted — a Stop issued for the parent conversation must not abort a
/// background job. Only `bg_stop` (a per-task cancel) reaches it.
pub fn is_cancel_requested_here() -> bool {
    let task = crate::journal::current_task();
    if in_bg_scope() {
        return is_task_cancelled(&task) || flag_cancelled(&task);
    }
    is_cancel_requested() || is_task_cancelled(&task) || flag_cancelled(&task)
}

/// v1.0.68: per-task cancel tokens.
///
/// Before this, a Stop issued for ONE session was invisible to every layer
/// that polls for cancellation (the SSE stream reader, the long-running
/// tools): they only saw the process-GLOBAL flag (set by the global Stop) or
/// the sub-agent scope set. A per-session Stop therefore only took effect
/// once the agent loop reached its next checkpoint — the model could stream
/// its whole answer first ("Stop does nothing").
///
/// Each agent registers its own cancel token under its task id, so any layer
/// running on that task's thread observes the Stop, and — crucially — the
/// signal stays scoped to that task: stopping session A never tears down
/// session B.
fn cancel_flags() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static FLAGS: std::sync::OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = std::sync::OnceLock::new();
    FLAGS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register `flag` as the cancel token of `scope` (normally a task id).
pub fn register_cancel_flag(scope: &str, flag: Arc<AtomicBool>) {
    if scope.is_empty() {
        return;
    }
    cancel_flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(scope.to_string(), flag);
}

/// Forget the cancel token of `scope` (called when the task ends).
pub fn unregister_cancel_flag(scope: &str) {
    if scope.is_empty() {
        return;
    }
    cancel_flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(scope);
}

/// Whether the token registered for `scope` has been set.
fn flag_cancelled(scope: &str) -> bool {
    if scope.is_empty() {
        return false;
    }
    cancel_flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(scope)
        .map(|f| f.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// v1.0.68: cancellation scoped to the CURRENT task only.
///
/// Never consults the process-global flag, so a Stop issued for one session
/// cannot abort another session's model stream. The global Stop path sets
/// every running session's own token, which this function does observe.
///
/// v1.0.123: inside a bg scope this is already the whole answer — bg jobs are
/// not sessions, so the global Stop never sets their token.
pub fn is_task_cancel_requested() -> bool {
    let task = crate::journal::current_task();
    is_task_cancelled(&task) || flag_cancelled(&task)
}

/// Register a child process pid under a call id, recording the current task.
pub fn register_process(pid: u32, call_id: &str) {
    let task_id = crate::journal::current_task();
    let start_token = process_start_token(pid);
    crate::util::lock_recover(registry()).insert(
        pid,
        ProcEntry {
            call_id: call_id.to_string(),
            task_id,
            start_token,
        },
    );
}

/// Kill only the processes owned by `task_id` (used when a sub-agent times out).
pub fn kill_processes_for_task(task_id: &str) -> usize {
    // v1.0.82: same poisoning class fixed elsewhere in 1.0.81 — a panic while
    // this lock was held must not disable Stop for the rest of the session.
    let pids: Vec<u32> = crate::util::lock_recover(registry())
        .iter()
        .filter(|(_, e)| e.task_id == task_id)
        .map(|(pid, _)| *pid)
        .collect();
    let mut killed = 0usize;
    for pid in &pids {
        // v3.0.6 (P1): verified kill -- a leaked entry whose pid was recycled
        // must not take an unrelated process down. The entry is dropped either
        // way.
        let token = crate::util::lock_recover(registry())
            .remove(pid)
            .and_then(|entry| entry.start_token);
        // P2-43: count only the processes actually signalled. The old return
        // value was pids.len(), including entries the identity check refused to
        // kill (a recycled pid belongs to an unrelated process), so "killed N"
        // over-reported.
        if kill_if_same_process(*pid, token.as_deref()) {
            killed += 1;
        }
    }
    killed
}

/// Remove a process from the registry (after it exits or on error).
pub fn unregister_process(pid: u32) {
    crate::util::lock_recover(registry()).remove(&pid);
}

/// Number of currently registered processes (for tests/debug).
pub fn registered_count() -> usize {
    crate::util::lock_recover(registry()).len()
}

/// Kill all registered processes (and their process trees on Windows).
pub fn kill_all_registered() {
    let pids: Vec<u32> = crate::util::lock_recover(registry()).keys().copied().collect();
    for pid in pids {
        let token = crate::util::lock_recover(registry())
            .remove(&pid)
            .and_then(|entry| entry.start_token);
        kill_if_same_process(pid, token.as_deref());
    }
}

/// v1.0.123: the Stop path for a USER turn.
///
/// Identical to [`kill_all_registered`] except that processes owned by a
/// background job (task ids starting with `bgjob:`) are left alive: a user
/// pressing Stop on a conversation stops THAT conversation, not jobs the model
/// explicitly started in the background. `bg_stop` is the only thing that ends
/// a job (see requirement 3 of the bg-job spec).
///
/// The original `kill_all_registered()` keeps its exact old semantics, so the
/// registry's own unit tests and any non-Stop caller are unaffected.
pub fn kill_all_registered_for_stop() {
    let pids: Vec<u32> = crate::util::lock_recover(registry())
        .iter()
        .filter(|(_, e)| !e.task_id.starts_with("bgjob:"))
        .map(|(pid, _)| *pid)
        .collect();
    for pid in pids {
        let token = crate::util::lock_recover(registry())
            .remove(&pid)
            .and_then(|entry| entry.start_token);
        kill_if_same_process(pid, token.as_deref());
    }
}

/// v1.0.123: the agent loop's cancel bridge — set the process-global flag and
/// kill every non-background child.
///
/// It is a NO-OP inside a bg scope on purpose. A bg job's own cancellation is
/// delivered by `bg_stop` (`request_cancel_task("bgjob:<id>")` +
/// `kill_processes_for_task`), so touching the global flag here would make one
/// `bg_stop` on an agent job also kill the user's foreground `run_shell` /
/// `python_exec`. Non-bg callers keep the exact old semantics.
pub fn cancel_and_kill_for_stop() {
    if in_bg_scope() {
        return;
    }
    request_cancel();
    kill_all_registered_for_stop();
}

/// v1.0.123: the pids currently registered under one task (used by `bg_stop`
/// to report exactly which processes it terminated).
pub fn pids_for_task(task_id: &str) -> Vec<u32> {
    let mut pids: Vec<u32> = crate::util::lock_recover(registry())
        .iter()
        .filter(|(_, e)| e.task_id == task_id)
        .map(|(pid, _)| *pid)
        .collect();
    pids.sort_unstable();
    pids
}

/// v1.0.123: stdin pipes of interactive background processes, keyed by task id.
///
/// `bg_append` on a `proc` job writes here. A tool that wants an interactive
/// pipe registers its child's stdin via [`register_stdin`]; once the pipe is
/// dropped (process exited) the write fails, which `bg_append` reports as
/// "stdin closed".
/// A pipe handle that can be cloned OUT of the map, so a write never holds the
/// registry lock.
type StdinHandle = Arc<Mutex<std::process::ChildStdin>>;

fn stdins() -> &'static Mutex<HashMap<String, StdinHandle>> {
    static STDINS: std::sync::OnceLock<Mutex<HashMap<String, StdinHandle>>> =
        std::sync::OnceLock::new();
    STDINS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register a child's stdin pipe under the current task.
pub fn register_stdin(stdin: std::process::ChildStdin) {
    let task = crate::journal::current_task();
    register_stdin_for_task(&task, stdin);
}

/// Register a child's stdin pipe under an explicit task id.
///
/// The current-task form is what tools use; this one exists for callers (and
/// tests) that know the id directly, and it is the only place the map is
/// written.
pub fn register_stdin_for_task(task_id: &str, stdin: std::process::ChildStdin) {
    if task_id.is_empty() {
        return;
    }
    crate::util::lock_recover(stdins())
        .insert(task_id.to_string(), Arc::new(Mutex::new(stdin)));
}

/// Whether a task still owns a writable stdin pipe.
pub fn has_stdin_for_task(task_id: &str) -> bool {
    crate::util::lock_recover(stdins()).contains_key(task_id)
}

/// Write `content` to the stdin pipe of `task_id`, flushing it. Errors when the
/// pipe is gone (process exited / never opened with piped stdin).
pub fn write_stdin_for_task(task_id: &str, content: &str) -> anyhow::Result<()> {
    use std::io::Write;
    // v3.0.6 (P1): the handle is CLONED out and the map lock is dropped BEFORE
    // writing. Holding the global stdins lock across write_all meant a child
    // that is not reading (a full pipe buffer) blocked the writer with the lock
    // held -- and `bg_stop` calls close_stdin_for_task, which needs that same
    // lock. The stop hung until the process it was trying to stop finished.
    let handle = {
        let map = crate::util::lock_recover(stdins());
        match map.get(task_id) {
            Some(handle) => handle.clone(),
            None => anyhow::bail!("stdin closed for {task_id}"),
        }
    };
    // The per-task lock is only about this one pipe; a Stop can still remove the
    // map entry (and drop the pipe) while a write is in flight.
    let mut pipe = crate::util::lock_recover(&handle);
    pipe.write_all(content.as_bytes())?;
    pipe.flush()?;
    Ok(())
}

/// Drop the stdin pipe of `task_id` (the process can see EOF).
pub fn close_stdin_for_task(task_id: &str) {
    crate::util::lock_recover(stdins()).remove(task_id);
}

/// Kill a single process (and its children). Best-effort.
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        crate::util::hide_console(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(not(windows))]
    {
        // Kill the process group (negative pid) so children die too, then the
        // process itself. kill(2) rather than the `kill` command: on Linux the
        // procps command parses the leading "-<pid>" through getopt as an
        // option and exits without signalling anything, which is why the old
        // two-argument form never killed on the ubuntu runner.
        let target = pid as i32;
        if target > 0 {
            // SAFETY: kill(2) with a pid of a process we spawned (or its group).
            unsafe {
                libc::kill(-target, libc::SIGKILL);
                libc::kill(target, libc::SIGKILL);
            }
        }
    }
}

/// P12 task 4: register a process that timed out but was NOT killed.
pub fn register_hanging(pid: u32, call_id: &str, tool: &str) {
    crate::util::lock_recover(hanging()).insert(
        call_id.to_string(),
        HangingProcess {
            pid,
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            started_at: std::time::Instant::now(),
            extensions: 0,
            start_token: process_start_token(pid),
        },
    );
}

/// Number of currently hanging processes.
pub fn hanging_count() -> usize {
    crate::util::lock_recover(hanging()).len()
}

/// Snapshot of currently hanging processes (for the UI / watchdog).
pub fn list_hanging() -> Vec<HangingProcess> {
    crate::util::lock_recover(hanging()).values().cloned().collect()
}

/// Whether a call id is currently hanging.
pub fn is_hanging(call_id: &str) -> bool {
    crate::util::lock_recover(hanging()).contains_key(call_id)
}

/// Kill a single hanging process (and its tree), removing it from the registry.
pub fn kill_hanging(call_id: &str) {
    let entry = crate::util::lock_recover(hanging()).remove(call_id);
    if let Some(e) = entry {
        // v3.0.6 (P1): same rule as the registry -- a hanging entry waits here
        // for up to 30 minutes, so verify the pid still belongs to the process
        // that was registered before killing it.
        kill_if_same_process(e.pid, e.start_token.as_deref());
    }
}

/// Kill ALL hanging processes (user Stop, backboard, or pivot).
pub fn kill_all_hanging() {
    let ids: Vec<String> = crate::util::lock_recover(hanging()).keys().cloned().collect();
    for id in ids {
        kill_hanging(&id);
    }
}

/// P12 task 4: extend a hanging process (give it more time). Returns true if the
/// extension was applied, false if already at the cap (≤2).
pub fn extend_hanging(call_id: &str) -> bool {
    let mut map = crate::util::lock_recover(hanging());
    if let Some(e) = map.get_mut(call_id) {
        if e.extensions >= 2 {
            return false;
        }
        e.extensions += 1;
        true
    } else {
        false
    }
}

/// P12 task 4: apply an escalation decision from the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalateDecision {
    /// Give all hanging processes more time (≤2 extensions each).
    Extend,
    /// Kill all hanging processes.
    Kill,
    /// Kill all hanging processes (model intends to change approach).
    Pivot,
}

/// Apply an escalation decision to all currently hanging processes.
pub fn apply_escalate(decision: EscalateDecision) {
    match decision {
        EscalateDecision::Extend => {
            let ids: Vec<String> = crate::util::lock_recover(hanging()).keys().cloned().collect();
            for id in ids {
                let _ = extend_hanging(&id);
            }
        }
        EscalateDecision::Kill | EscalateDecision::Pivot => kill_all_hanging(),
    }
}

/// P12 task 4: kill hanging processes older than `max_age`, returning how many
/// were reaped (30-minute backboard).
pub fn reap_hanging_older_than(max_age: std::time::Duration) -> usize {
    let stale: Vec<String> = crate::util::lock_recover(hanging())
        .iter()
        .filter(|(_, e)| e.started_at.elapsed() >= max_age)
        .map(|(id, _)| id.clone())
        .collect();
    let n = stale.len();
    for id in stale {
        kill_hanging(&id);
    }
    n
}

/// Shared test lock: serializes tests that mutate global registry/cancel/hanging
/// state so they don't interfere when run in parallel.
#[cfg(test)]
pub fn tests_guard() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    crate::util::lock_recover(TEST_LOCK.get_or_init(|| std::sync::Mutex::new(())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_guard() -> std::sync::MutexGuard<'static, ()> {
        tests_guard()
    }

    #[test]
    fn register_unregister_roundtrip() {
        let _g = test_guard();
        reset_cancel();
        let pid = 424242;
        assert!(!crate::util::lock_recover(registry()).contains_key(&pid));
        register_process(pid, "call-1");
        assert!(crate::util::lock_recover(registry()).contains_key(&pid));
        unregister_process(pid);
        assert!(!crate::util::lock_recover(registry()).contains_key(&pid));
    }

    #[test]
    fn task_scoped_cancel_does_not_leak_to_other_tasks() {
        let _g = test_guard();
        reset_cancel();
        request_cancel_task("task-a");
        assert!(is_task_cancelled("task-a"));
        assert!(!is_task_cancelled("task-b"));
        assert!(!is_cancel_requested(), "global stop must stay false");
        clear_cancel_task("task-a");
        assert!(!is_task_cancelled("task-a"));
    }

    /// v1.0.68: the per-task cancel token is what makes "Stop" visible to the
    /// model-stream reader and the long-running tools.
    #[test]
    fn registered_flag_makes_stop_visible_on_the_task_thread() {
        let _g = test_guard();
        reset_cancel();
        let flag = Arc::new(AtomicBool::new(false));
        register_cancel_flag("task-stream", flag.clone());
        crate::journal::set_current_task("task-stream");
        assert!(
            !is_task_cancel_requested(),
            "a fresh task must not start out cancelled"
        );
        assert!(!is_cancel_requested_here());
        // The GUI Stop flips the agent's own token.
        flag.store(true, Ordering::Relaxed);
        assert!(
            is_task_cancel_requested(),
            "Stop must be visible to the layer that polls for it"
        );
        assert!(is_cancel_requested_here());
        assert!(
            !is_cancel_requested(),
            "the global flag must stay untouched (per-session scope)"
        );
        crate::journal::set_current_task("");
        unregister_cancel_flag("task-stream");
        assert!(!is_task_cancel_requested());
    }

    /// v1.0.68: stopping session A must never tear down session B.
    #[test]
    fn one_tasks_stop_does_not_cancel_another_task() {
        let _g = test_guard();
        reset_cancel();
        let a = Arc::new(AtomicBool::new(false));
        let b = Arc::new(AtomicBool::new(false));
        register_cancel_flag("task-a", a.clone());
        register_cancel_flag("task-b", b.clone());
        a.store(true, Ordering::Relaxed);
        crate::journal::set_current_task("task-b");
        assert!(
            !is_task_cancel_requested(),
            "session B must not observe session A's Stop"
        );
        crate::journal::set_current_task("task-a");
        assert!(is_task_cancel_requested());
        crate::journal::set_current_task("");
        unregister_cancel_flag("task-a");
        unregister_cancel_flag("task-b");
    }

    /// v1.0.68: the SSE reader must poll the Stop flag at a short interval —
    /// a 60s blocking read made the Stop button look broken.
    #[test]
    fn cancel_poll_interval_is_short() {
        assert!(
            crate::openai_provider::CANCEL_POLL_MS <= 1000,
            "the stream reader must re-check Stop at least every second"
        );
    }

    #[test]
    fn kill_processes_for_task_only_kills_that_task() {
        let _g = test_guard();
        reset_cancel();
        #[cfg(windows)]
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn powershell");
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        crate::journal::set_current_task("scope-kill");
        register_process(pid, "call-scope");
        crate::journal::set_current_task("");
        assert_eq!(kill_processes_for_task("other-task"), 0);
        assert_eq!(kill_processes_for_task("scope-kill"), 1);
        let _ = child.wait();
    }

    #[test]
    fn cancel_flag_resets_and_sets() {
        let _g = test_guard();
        reset_cancel();
        assert!(!is_cancel_requested());
        request_cancel();
        assert!(is_cancel_requested());
        reset_cancel();
        assert!(!is_cancel_requested());
    }
    // ---- v3.0.6 P1: identity, and a pipe is not a lock ---------------------

    /// A leaked entry keeps a NUMBER, and the OS hands that number to something
    /// else. This forges the recorded identity -- exactly what a recycled pid
    /// looks like -- and requires the kill to be skipped.
    #[test]
    fn a_recycled_pid_is_not_killed() {
        let _g = test_guard();
        reset_cancel();
        let mut child = spawn_sleeper(false);
        let pid = child.id();
        crate::journal::set_current_task("scope-recycled");
        register_process(pid, "call-recycled");
        crate::journal::set_current_task("");
        // The registration we ACTUALLY hold belongs to a different process.
        {
            let mut map = crate::util::lock_recover(registry());
            if let Some(entry) = map.get_mut(&pid) {
                entry.start_token = Some("forged:some-other-process".to_string());
            }
        }
        kill_processes_for_task("scope-recycled");
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "an unrelated process that inherited the pid must survive"
        );
        assert!(
            !crate::util::lock_recover(registry()).contains_key(&pid),
            "the stale entry is dropped either way"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    /// The same child, registered honestly, is still killed: verification must
    /// not turn Stop into a no-op.
    #[test]
    fn a_registered_process_is_still_killed() {
        let _g = test_guard();
        reset_cancel();
        let mut child = spawn_sleeper(false);
        let pid = child.id();
        crate::journal::set_current_task("scope-honest");
        register_process(pid, "call-honest");
        crate::journal::set_current_task("");
        assert_eq!(kill_processes_for_task("scope-honest"), 1);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                exited = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(exited, "a genuinely registered process must be killed");
    }

    /// A write to a child that never reads its stdin blocks on a full pipe. It
    /// must not hold the stdins lock while it does, or close/Stop waits for the
    /// very process it is trying to stop.
    #[test]
    fn a_blocked_stdin_write_does_not_hold_the_registry() {
        let _g = test_guard();
        reset_cancel();
        let mut child = spawn_sleeper(true);
        let stdin = child.stdin.take().expect("piped stdin");
        register_stdin_for_task("stdin-task", stdin);
        assert!(has_stdin_for_task("stdin-task"));
        let payload = "x".repeat(4 * 1024 * 1024);
        let writer = std::thread::spawn(move || {
            let _ = write_stdin_for_task("stdin-task", &payload);
        });
        // Give the writer time to fill the pipe and block inside write_all.
        std::thread::sleep(std::time::Duration::from_millis(400));
        let started = std::time::Instant::now();
        close_stdin_for_task("stdin-task");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "closing stdin must not wait for a blocked writer: {:?}",
            started.elapsed()
        );
        assert!(!has_stdin_for_task("stdin-task"));
        let _ = child.kill();
        let _ = child.wait();
        let _ = writer.join();
    }

    /// A long-running child, piped stdin optional.
    fn spawn_sleeper(piped_stdin: bool) -> std::process::Child {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("powershell");
            c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        if piped_stdin {
            cmd.stdin(std::process::Stdio::piped());
        }
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleeper")
    }

    #[test]
    fn kill_all_registered_terminates_process() {
        let _g = test_guard();
        reset_cancel();
        // Spawn a long-running process (platform-appropriate).
        #[cfg(windows)]
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn powershell");
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep");

        let pid = child.id();
        register_process(pid, "test-call");

        // Hard cancel: kill everything registered (including our child).
        kill_all_registered();

        // The child must be gone within a couple seconds.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                exited = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(exited, "registered process should be killed within 3s");
        // Our pid must no longer be in the registry.
        assert!(!crate::util::lock_recover(registry()).contains_key(&pid), "pid should be removed after kill");
        reset_cancel();
    }

    #[test]
    fn python_infinite_loop_killed_on_cancel() {
        let _g = test_guard();
        reset_cancel();
        // Spawn a real python infinite loop. Resolve the interpreter the same
        // way the app does (configured path / bundled / python|py|python3) so
        // the test works on machines where only the `py` launcher is on PATH.
        let python = crate::ast_scan::find_python()
            .unwrap_or_else(|| std::path::PathBuf::from("python"));
        let mut child = std::process::Command::new(&python)
            .args(["-c", "import time; exec('while True:\\n    time.sleep(1)')"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn python");

        let pid = child.id();
        register_process(pid, "py-loop");

        // Confirm the child is alive before cancel.
        assert_eq!(child.try_wait().unwrap(), None, "child should be running");

        // Hard cancel: signal + kill all.
        request_cancel();
        kill_all_registered();

        // Child must be gone within 2 seconds (per acceptance).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                exited = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(exited, "python infinite loop must be killed within 2s of cancel");
        assert!(!crate::util::lock_recover(registry()).contains_key(&pid), "pid should be removed after kill");
        reset_cancel();
    }

    #[test]
    fn hanging_register_extend_kill_lifecycle() {
        let _g = test_guard();
        reset_cancel();
        // Spawn a real long-running child.
        #[cfg(windows)]
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn powershell");
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();

        register_hanging(pid, "hang-1", "python_exec");
        assert_eq!(hanging_count(), 1);
        assert!(is_hanging("hang-1"));

        // Extend twice then hit the cap.
        assert!(extend_hanging("hang-1"));
        assert!(extend_hanging("hang-1"));
        assert!(!extend_hanging("hang-1"), "extension cap is 2");

        // Kill reaps the process and removes the registry entry.
        kill_hanging("hang-1");
        assert_eq!(hanging_count(), 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(child.try_wait().is_ok(), "hanging process should be killed");
        reset_cancel();
    }

    #[test]
    fn reap_hanging_older_than_backboard() {
        let _g = test_guard();
        reset_cancel();
        register_hanging(999999, "stale-1", "python_exec");
        // Force it to appear stale by reaping with a zero age.
        let n = reap_hanging_older_than(std::time::Duration::from_secs(0));
        assert_eq!(n, 1, "stale hanging process must be reaped");
        assert_eq!(hanging_count(), 0);
        reset_cancel();
    }
}


#[cfg(test)]
mod p2b_p2_tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// P2-43: kill_processes_for_task returned pids.len(), counting entries
    /// whose pid was refused by the identity check and never signalled.
    #[cfg(unix)]
    #[test]
    fn p2_43_kill_count_excludes_identity_rejected_pids() {
        let _g = tests_guard();
        let mut child = Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        let task = format!("p2-43-task-{}", std::process::id());
        crate::util::lock_recover(registry()).insert(
            pid,
            ProcEntry {
                call_id: "call-p2-43".to_string(),
                task_id: task.clone(),
                start_token: Some("forged:not-this-process".to_string()),
            },
        );
        let killed = kill_processes_for_task(&task);
        let alive = child.try_wait().expect("try_wait").is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(killed, 0, "a pid refused by the identity check must not be counted as killed");
        assert!(alive, "the unrelated process must survive");
    }

    /// P2-44: reset_cancel cleared EVERY task's cancel scope, so a new task
    /// starting in one session un-cancelled another session's / sub-agent's
    /// pending Stop.
    #[test]
    fn p2_44_reset_cancel_keeps_other_task_cancel_scopes() {
        let _g = tests_guard();
        let task = format!("p2-44-other-{}", std::process::id());
        request_cancel_task(&task);
        reset_cancel();
        let still_cancelled = is_task_cancelled(&task);
        clear_cancel_task(&task);
        assert!(
            still_cancelled,
            "reset_cancel must reset only the global flag, not another task's cancel scope"
        );
    }
}
