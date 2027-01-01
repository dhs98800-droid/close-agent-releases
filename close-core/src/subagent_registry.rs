//! Long-lived handles for the sub-agents this process is running.
//!
//! `spawn_agent` used to be fire-and-forget: the parent called it, waited for
//! the whole batch, and read a summary. A sub-agent could not be steered while
//! it ran, nobody could ask it a question, and nobody could stop it except by
//! stopping the whole session.
//!
//! This module is the handle layer. Every dispatched child is registered here
//! with:
//!
//! * a short public id (the caller sees this, not the internal task id),
//! * an INBOX (the durable next-step queue the agent run loop already claims
//!   at every step boundary), so a message sent to a running child is picked
//!   up mid-run instead of after it finished,
//! * a cooperative CANCEL flag, so an interrupt asks the child to stop
//!   instead of killing a thread,
//! * a REPLY queue, so a child can send something back to its parent and the
//!   parent can wait for it,
//! * a RESTART closure, so a message sent to a child that already finished
//!   starts a new round with that instruction.
//!
//! The registry is process-wide and lives in memory only: a handle is a
//! property of the running process, not of a durable session.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::inbox::AgentInbox;
use crate::loop_log::NoopLoopLog;

/// What a registered sub-agent is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    /// The child is running.
    Running,
    /// The child finished and reported a result.
    Done,
    /// The child failed.
    Failed,
    /// The child was cancelled (its own timeout, or the parent stopped).
    Cancelled,
    /// The child was interrupted on request.
    Interrupted,
}

impl AgentStatus {
    /// The status name shown to the model and in the front ends.
    pub fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Running => "running",
            AgentStatus::Done => "done",
            AgentStatus::Failed => "error",
            AgentStatus::Cancelled => "cancelled",
            AgentStatus::Interrupted => "interrupted",
        }
    }

    /// Whether the child can still take work.
    pub fn is_active(self) -> bool {
        matches!(self, AgentStatus::Running)
    }
}

/// Messages a child sent back to its parent.
#[derive(Debug, Default)]
pub struct ReplyQueue {
    inner: Mutex<Vec<String>>,
    signal: Condvar,
}

impl ReplyQueue {
    /// Append a message and wake every waiter.
    pub fn push(&self, message: String) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(message);
        self.signal.notify_all();
    }

    /// Take the oldest message, if there is one.
    pub fn pop(&self) -> Option<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return None;
        }
        Some(guard.remove(0))
    }

    /// How many messages are waiting.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Whether no message is waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Wait for the next message, up to the timeout.
    pub fn wait_for(&self, timeout: Duration) -> Option<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            let (next, _) = self
                .signal
                .wait_timeout(guard, timeout)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        if guard.is_empty() {
            return None;
        }
        Some(guard.remove(0))
    }
}

/// Runs one more round of a child that already finished.
///
/// The closure receives the new instruction and returns the child's result.
pub type RestartFn = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// One registered sub-agent.
#[derive(Clone)]
pub struct SubagentEntry {
    /// Short public id (the first eight characters of the task id).
    pub id: String,
    /// The internal task id of the child.
    pub task_id: String,
    /// The task id of the agent that dispatched this child.
    pub parent_task_id: String,
    /// What the child was asked to do.
    pub task: String,
    /// The conversation the child belongs to.
    pub session_id: String,
    /// The mailbox the parent writes into.
    pub inbox: Arc<AgentInbox>,
    /// The cooperative cancel flag of the child.
    pub cancel: Arc<AtomicBool>,
    /// The messages the child sent back.
    pub replies: Arc<ReplyQueue>,
    /// Runs another round of this child.
    restart: RestartFn,
}

impl std::fmt::Debug for SubagentEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubagentEntry")
            .field("id", &self.id)
            .field("task_id", &self.task_id)
            .field("task", &self.task)
            .field("session_id", &self.session_id)
            .finish()
    }
}

/// A registered child, as the front ends and the model see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentView {
    /// The short public id.
    pub id: String,
    /// What the child was asked to do.
    pub task: String,
    /// The status name.
    pub status: String,
    /// How long the child has been running, in milliseconds.
    pub elapsed_ms: u128,
    /// How many messages the parent sent to this child.
    pub messages_sent: usize,
    /// How many replies are waiting for the parent.
    pub replies_pending: usize,
    /// The child's result, once it has one.
    pub summary: Option<String>,
}

fn registry() -> &'static Mutex<HashMap<String, SubagentEntry>> {
    static REGISTRY: std::sync::OnceLock<Mutex<HashMap<String, SubagentEntry>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn state() -> &'static Mutex<HashMap<String, (AgentStatus, Instant, Option<String>, usize)>> {
    static STATE: std::sync::OnceLock<
        Mutex<HashMap<String, (AgentStatus, Instant, Option<String>, usize)>>,
    > = std::sync::OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The short public id of a task id.
pub fn short_id(task_id: &str) -> String {
    task_id.chars().take(8).collect()
}

/// Register a child and return its handle.
pub fn register(
    task_id: &str,
    parent_task_id: &str,
    task: &str,
    session_id: &str,
    inbox: Arc<AgentInbox>,
    cancel: Arc<AtomicBool>,
    restart: RestartFn,
) -> SubagentEntry {
    let entry = SubagentEntry {
        id: short_id(task_id),
        task_id: task_id.to_string(),
        parent_task_id: parent_task_id.to_string(),
        task: task.to_string(),
        session_id: session_id.to_string(),
        inbox,
        cancel,
        replies: Arc::new(ReplyQueue::default()),
        restart,
    };
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(entry.id.clone(), entry.clone());
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(entry.id.clone(), (AgentStatus::Running, Instant::now(), None, 0));
    entry
}

/// The registered child with this id (the short id or the full task id).
pub fn get(id: &str) -> Option<SubagentEntry> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let guard = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.get(id) {
        return Some(entry.clone());
    }
    guard.values().find(|entry| entry.task_id == id).cloned()
}

/// The registered child whose internal task id is this one.
pub fn find_by_task_id(task_id: &str) -> Option<SubagentEntry> {
    let guard = registry().lock().unwrap_or_else(|e| e.into_inner());
    guard.values().find(|entry| entry.task_id == task_id).cloned()
}

/// The status of a child.
pub fn status_of(id: &str) -> AgentStatus {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .map(|(status, _, _, _)| *status)
        .unwrap_or(AgentStatus::Failed)
}

/// Mark a child as finished.
pub fn finish(id: &str, result: &Result<String, String>) {
    let status = match result {
        Ok(_) => AgentStatus::Done,
        Err(_) => AgentStatus::Failed,
    };
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard
        .entry(id.to_string())
        .or_insert((AgentStatus::Running, Instant::now(), None, 0));
    entry.0 = status;
    entry.2 = Some(match result {
        Ok(text) => text.clone(),
        Err(err) => format!("failed: {err}"),
    });
}

/// Mark a child as running again (a new round started by a message).
///
/// The previous result is dropped at the same time: a caller that waits on
/// the child after sending it a message must wait for the NEW round, not
/// read back the old summary as if the new one had already finished.
pub fn mark_running(id: &str) {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard
        .entry(id.to_string())
        .or_insert((AgentStatus::Running, Instant::now(), None, 0));
    entry.0 = AgentStatus::Running;
    entry.1 = Instant::now();
    entry.2 = None;
}

/// Mark a child as interrupted.
pub fn mark_interrupted(id: &str) {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard
        .entry(id.to_string())
        .or_insert((AgentStatus::Running, Instant::now(), None, 0));
    entry.0 = AgentStatus::Interrupted;
}

/// Count one message the parent sent to a child.
pub fn count_message(id: &str) {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard
        .entry(id.to_string())
        .or_insert((AgentStatus::Running, Instant::now(), None, 0));
    entry.3 += 1;
}

/// Every registered child, oldest first.
pub fn list() -> Vec<AgentView> {
    let entries: Vec<SubagentEntry> = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    let states = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut views: Vec<AgentView> = entries
        .into_iter()
        .map(|entry| {
            let (status, started, summary, sent) = states
                .get(&entry.id)
                .cloned()
                .unwrap_or((AgentStatus::Running, Instant::now(), None, 0));
            AgentView {
                id: entry.id.clone(),
                task: entry.task.clone(),
                status: status.as_str().to_string(),
                elapsed_ms: started.elapsed().as_millis(),
                messages_sent: sent,
                replies_pending: entry.replies.len(),
                summary,
            }
        })
        .collect();
    views.sort_by(|a, b| a.id.cmp(&b.id));
    views
}

/// What happened to a message that was sent to a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// The child is running and took the message at its next step.
    Steered,
    /// The child had finished; a new round was started with the message.
    Restarted,
}

/// Send a message to a child.
///
/// A running child takes the message at its next step boundary (the agent run
/// loop claims the inbox there). A child that already finished starts a new
/// round with the message appended to its task.
pub fn send(id: &str, message: &str) -> Result<SendOutcome, String> {
    let entry = get(id).ok_or_else(|| {
        let known: Vec<String> = list().into_iter().map(|v| v.id).collect();
        if known.is_empty() {
            "no sub-agent is registered".to_string()
        } else {
            format!("unknown sub-agent '{id}'; known ids: {}", known.join(", "))
        }
    })?;
    let message = message.trim();
    if message.is_empty() {
        return Err("the message is empty".to_string());
    }
    count_message(&entry.id);
    if status_of(&entry.id).is_active() {
        entry.inbox.steer(message);
        return Ok(SendOutcome::Steered);
    }
    let restart = entry.restart.clone();
    let task_id = entry.id.clone();
    let instruction = message.to_string();
    // The new round is active from this point on: a wait issued right after
    // the send must wait for the new result, not return the old summary.
    mark_running(&entry.id);
    std::thread::spawn(move || {
        let result = restart(&instruction);
        finish(&task_id, &result);
    });
    Ok(SendOutcome::Restarted)
}

/// What a wait returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitOutcome {
    /// A message from the child.
    Message(String),
    /// The child finished while the parent was waiting.
    Finished(String),
    /// Nothing arrived in time.
    Timeout,
}

/// Wait for the next message from a child.
///
/// The wait ends early when the child finishes, so a caller never blocks on a
/// child that already reported its result.
pub fn wait(id: &str, timeout: Duration) -> Result<WaitOutcome, String> {
    let entry = get(id).ok_or_else(|| format!("unknown sub-agent '{id}'"))?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(message) = entry.replies.pop() {
            return Ok(WaitOutcome::Message(message));
        }
        let status = status_of(&entry.id);
        if !status.is_active() {
            let summary = state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&entry.id)
                .and_then(|(_, _, summary, _)| summary.clone())
                .unwrap_or_default();
            return Ok(WaitOutcome::Finished(summary));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(WaitOutcome::Timeout);
        }
        let remaining = deadline - now;
        let step = remaining.min(Duration::from_millis(100));
        if entry.replies.wait_for(step).is_some() {
            // The wait woke up on a message; the next loop takes it.
            continue;
        }
    }
}

/// Ask a child to stop.
///
/// The stop is COOPERATIVE: the cancel flag is set and the child's own
/// processes are killed, but a Rust thread cannot be force-killed, so the
/// child winds down on its own. The status becomes "interrupted" right away,
/// because the parent asked for it.
pub fn interrupt(id: &str) -> Result<String, String> {
    let entry = get(id).ok_or_else(|| format!("unknown sub-agent '{id}'"))?;
    entry.cancel.store(true, Ordering::SeqCst);
    crate::process_registry::request_cancel_task(&entry.task_id);
    let killed = crate::process_registry::kill_processes_for_task(&entry.task_id);
    mark_interrupted(&entry.id);
    Ok(format!(
        "interrupted sub-agent {} ({} child process(es) killed); it is winding down",
        entry.id, killed
    ))
}

/// A fresh inbox for a child, wired to a no-op loop log.
///
/// The inbox is the durable next-step queue the agent run loop claims at
/// every step boundary; a child that is given one can be steered mid-run.
pub fn new_inbox() -> Arc<AgentInbox> {
    Arc::new(AgentInbox::new(Arc::new(NoopLoopLog)))
}

/// Remove every finished child from the registry.
///
/// Handles are process state, not history: a finished child that nobody looks
/// at any more must not keep its entry (and its task text) alive forever.
pub fn prune_finished() {
    let ids: Vec<String> = {
        let guard = registry().lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .filter(|entry| !status_of(&entry.id).is_active())
            .map(|entry| entry.id.clone())
            .collect()
    };
    let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        guard.remove(&id);
    }
    let mut states = state().lock().unwrap_or_else(|e| e.into_inner());
    for id in states.keys().cloned().collect::<Vec<String>>() {
        let active = states
            .get(&id)
            .map(|(status, _, _, _)| status.is_active())
            .unwrap_or(false);
        if !active {
            states.remove(&id);
        }
    }
}

/// Serialise the tests that share the process-wide registry.
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(task_id: &str) -> SubagentEntry {
        register(
            task_id,
            "parent-task",
            "do the thing",
            "session-1",
            new_inbox(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(|message: &str| Ok(format!("restarted with: {message}"))),
        )
    }

    #[test]
    fn a_registered_child_is_listed_with_its_status() {
        let _guard = test_lock();
        let e = entry("task-abc-1234");
        let views = list();
        let view = views
            .iter()
            .find(|v| v.id == e.id)
            .expect("the child must be listed");
        assert_eq!(view.status, "running");
        assert_eq!(view.task, "do the thing");
        assert_eq!(view.messages_sent, 0);
    }

    #[test]
    fn a_message_to_a_running_child_is_steered() {
        let _guard = test_lock();
        let e = entry("task-steer-1");
        let outcome = send(&e.id, "look at the other file").expect("must deliver");
        assert_eq!(outcome, SendOutcome::Steered);
        assert_eq!(e.inbox.next_step().len(), 1);
        assert_eq!(
            list().iter().find(|v| v.id == e.id).unwrap().messages_sent,
            1
        );
    }

    #[test]
    fn a_message_to_a_finished_child_starts_a_new_round() {
        let _guard = test_lock();
        let e = entry("task-finish-1");
        finish(&e.id, &Ok("all done".to_string()));
        let outcome = send(&e.id, "one more thing").expect("must deliver");
        assert_eq!(outcome, SendOutcome::Restarted);
    }

    #[test]
    fn waiting_returns_a_reply_when_one_arrives() {
        let _guard = test_lock();
        let e = entry("task-wait-1");
        e.replies.push("here is the answer".to_string());
        let outcome = wait(&e.id, Duration::from_millis(50)).expect("must wait");
        assert_eq!(
            outcome,
            WaitOutcome::Message("here is the answer".to_string())
        );
    }

    #[test]
    fn waiting_on_a_finished_child_returns_its_result() {
        let _guard = test_lock();
        let e = entry("task-wait-2");
        finish(&e.id, &Ok("the summary".to_string()));
        let outcome = wait(&e.id, Duration::from_millis(50)).expect("must wait");
        assert_eq!(outcome, WaitOutcome::Finished("the summary".to_string()));
    }

    #[test]
    fn waiting_times_out_when_nothing_arrives() {
        let _guard = test_lock();
        let e = entry("task-wait-3");
        let outcome = wait(&e.id, Duration::from_millis(20)).expect("must wait");
        assert_eq!(outcome, WaitOutcome::Timeout);
    }

    #[test]
    fn interrupting_sets_the_cancel_flag() {
        let _guard = test_lock();
        let e = entry("task-stop-1");
        let message = interrupt(&e.id).expect("must interrupt");
        assert!(message.contains("interrupted"), "{message}");
        assert!(e.cancel.load(Ordering::SeqCst));
        assert_eq!(status_of(&e.id), AgentStatus::Interrupted);
    }

    #[test]
    fn an_unknown_id_is_refused_with_the_known_ids() {
        let _guard = test_lock();
        let err = send("nope", "hello").expect_err("must refuse");
        assert!(err.contains("unknown sub-agent"), "{err}");
    }

    #[test]
    fn the_full_task_id_also_resolves() {
        let _guard = test_lock();
        let e = entry("task-long-identifier");
        assert!(get("task-long-identifier").is_some());
        assert_eq!(get(&e.id).unwrap().task_id, "task-long-identifier");
    }
}