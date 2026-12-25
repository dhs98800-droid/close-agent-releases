//! Bounded sub-agent execution: concurrency cap, bounded queue, aggregation,
//! failure isolation, per-task timeout and batch cancellation.
//!
//! spawn_agent decides *what* to delegate; this module owns the *policy* of how
//! the batch runs and what the caller gets back. The policy is explicit so it
//! can be tested without a model, a provider or a real agent loop: the work
//! itself is an injected Fn, and only the scheduling threads are ours.
//!
//! # Semantics
//!
//! * Concurrency cap - SubagentPool::new takes max_concurrent. At most that many
//!   tasks execute at once; every further task waits in a queue instead of being
//!   rejected. A cancellation never interrupts work that is already running
//!   (Rust cannot pre-empt a thread); it only stops new work.
//! * Bounded queue - SubagentPool::max_queue (default DEFAULT_MAX_QUEUE = 8)
//!   caps how many tasks may wait. The accepted batch size is therefore
//!   max_concurrent + max_queue; a larger batch is refused up front with
//!   PoolError::QueueFull and no work starts.
//! * Result aggregation - a finished batch is one BatchOutcome with per-bucket
//!   counts and one TaskResult per submitted task, in submission order. Each
//!   result carries the id, ok, its own duration_ms, a summary truncated to
//!   SubagentPool::summary_chars characters, and the failure reason (timeout,
//!   cancelled, or the executor's message).
//! * Failure isolation - an executor that returns Err, panics, or times out
//!   never cancels its siblings. The batch is marked failed only when no task
//!   succeeded (BatchOutcome::all_failed); a partially failed batch is still
//!   BatchOutcome::ok.
//! * Per-task timeout - SubagentTask::with_timeout bounds one task. On expiry
//!   the pool records failed with reason REASON_TIMEOUT, TELLS THAT TASK TO
//!   STOP through a per-task CancelToken, and only then moves on. The token is
//!   the whole point: the pool cannot pre-empt a thread, so a deadline that is
//!   only bookkeeping leaves the worker resident past the deadline it was
//!   supposed to honour. A task that ignores its token still keeps its late
//!   answer discarded, but it no longer keeps the batch alive by itself.
//! * Batch cancellation - SubagentPool::run_batch_with_cancel honours a
//!   CancelToken. No new task starts after the token is set, tasks that never
//!   started are reported cancelled, and work that already finished keeps its
//!   result. A task already running is awaited and keeps its result.
//!
//! max_concurrent == 0 is a documented degenerate cap: nothing may run, so
//! every submitted task is reported cancelled and the executor is never called.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default number of tasks allowed to WAIT for a concurrency slot.
pub const DEFAULT_MAX_QUEUE: usize = 8;

/// Default summary width, in characters (not bytes), kept per task result.
pub const DEFAULT_SUMMARY_CHARS: usize = 200;

/// Failure reason recorded when a task exceeds its own timeout.
pub const REASON_TIMEOUT: &str = "timeout";

/// Failure reason recorded when a task never started because the batch was
/// cancelled.
pub const REASON_CANCELLED: &str = "cancelled";

/// How often the driver wakes up to notice a cancellation while no task has
/// finished yet.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A batch-wide cancellation signal, shareable across threads.
///
/// Cloning yields another handle to the SAME flag, so a supervisor thread can
/// cancel a batch that SubagentPool::run_batch_with_cancel is driving.
/// Cancellation is cooperative and one-way: once set it stays set.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    /// Create a fresh, uncancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Later starts are refused; running tasks are not
    /// interrupted.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

/// One unit of delegated work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentTask {
    /// Stable id used to correlate the task with its TaskResult.
    pub id: String,
    /// The delegated prompt handed to the executor.
    pub prompt: String,
    /// Upper bound for THIS task only. None = the executor decides.
    pub timeout: Option<Duration>,
}

impl SubagentTask {
    /// Build a task without a timeout.
    pub fn new(id: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            prompt: prompt.into(),
            timeout: None,
        }
    }

    /// Give this task its own timeout; siblings are unaffected.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// What happened to ONE task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskResult {
    /// The id of the SubagentTask this result belongs to.
    pub id: String,
    /// True only when the executor returned Ok.
    pub ok: bool,
    /// Wall-clock duration of this task as seen by the pool. 0 for a task that
    /// never started (cancelled).
    pub duration_ms: u64,
    /// First non-empty line of a successful answer, truncated to the pool's
    /// character limit. Empty for a failure.
    pub summary: String,
    /// Failure reason: REASON_TIMEOUT, REASON_CANCELLED, the executor's error
    /// message, or "panic: ...". None on success.
    pub error: Option<String>,
}

impl TaskResult {
    /// A failure with the given reason and elapsed time.
    fn failed(id: &str, elapsed: Duration, reason: &str) -> Self {
        Self {
            id: id.to_string(),
            ok: false,
            duration_ms: elapsed.as_millis() as u64,
            summary: String::new(),
            error: Some(reason.to_string()),
        }
    }

    /// A task the pool never started because the batch was cancelled.
    fn cancelled(id: &str) -> Self {
        Self {
            id: id.to_string(),
            ok: false,
            duration_ms: 0,
            summary: String::new(),
            error: Some(REASON_CANCELLED.to_string()),
        }
    }

    /// Whether this task failed for exactly the given reason.
    pub fn failed_due_to(&self, reason: &str) -> bool {
        !self.ok && self.error.as_deref() == Some(reason)
    }

    /// Whether this task hit its own timeout.
    pub fn timed_out(&self) -> bool {
        self.failed_due_to(REASON_TIMEOUT)
    }

    /// Whether this task never started because the batch was cancelled.
    pub fn was_cancelled(&self) -> bool {
        self.failed_due_to(REASON_CANCELLED)
    }
}

/// Aggregated result of one batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchOutcome {
    /// Tasks whose executor returned Ok.
    pub succeeded: usize,
    /// Tasks that ran and failed (error, panic or timeout).
    pub failed: usize,
    /// Tasks that never started because the batch was cancelled.
    pub cancelled: usize,
    /// One result per submitted task, in submission order.
    pub results: Vec<TaskResult>,
}

impl BatchOutcome {
    /// Number of submitted tasks.
    pub fn total(&self) -> usize {
        self.results.len()
    }

    /// The batch is successful when nothing failed and nothing was cancelled, or
    /// when at least one task succeeded despite partial failure.
    ///
    /// This is the "only an all-failed batch is a failed batch" rule: one
    /// broken sibling must not turn the whole delegation into a failure.
    pub fn ok(&self) -> bool {
        self.succeeded > 0 || (self.failed == 0 && self.cancelled == 0)
    }

    /// True when the batch submitted work and NOTHING succeeded.
    pub fn all_failed(&self) -> bool {
        !self.results.is_empty() && self.succeeded == 0
    }
}

/// A batch refused before any work started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PoolError {
    /// The submitted batch exceeds max_concurrent + max_queue.
    QueueFull {
        /// How many tasks the caller submitted.
        submitted: usize,
        /// How many tasks the pool accepts (max_concurrent + max_queue).
        capacity: usize,
        /// The configured concurrency cap.
        max_concurrent: usize,
        /// The configured queue cap.
        max_queue: usize,
    },
}

impl std::fmt::Display for PoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QueueFull {
                submitted,
                capacity,
                max_concurrent,
                max_queue,
            } => write!(
                f,
                "sub-agent queue is full: {submitted} task(s) submitted, only {capacity} accepted \
                 ({max_concurrent} concurrent + {max_queue} queued); reduce the batch or raise the queue limit"
            ),
        }
    }
}

impl std::error::Error for PoolError {}

/// Scheduling policy for a batch of sub-agent tasks.
///
/// The pool is a plain value: cheap to construct, safe to reuse, and free of
/// process-global state, so two batches can run side by side in tests.
#[derive(Clone, Debug)]
pub struct SubagentPool {
    max_concurrent: usize,
    max_queue: usize,
    summary_chars: usize,
}

impl SubagentPool {
    /// Create a pool that runs at most max_concurrent tasks at once.
    ///
    /// The queue bound defaults to DEFAULT_MAX_QUEUE and can be changed with
    /// SubagentPool::with_max_queue. max_concurrent == 0 means nothing may run:
    /// every submitted task is reported cancelled without executing.
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent,
            max_queue: DEFAULT_MAX_QUEUE,
            summary_chars: DEFAULT_SUMMARY_CHARS,
        }
    }

    /// Set how many tasks may WAIT for a slot (default DEFAULT_MAX_QUEUE).
    ///
    /// The accepted batch size is max_concurrent + max_queue; a larger batch is
    /// refused with PoolError::QueueFull before any task starts.
    pub fn with_max_queue(mut self, max_queue: usize) -> Self {
        self.max_queue = max_queue;
        self
    }

    /// Set the per-result summary width in characters (default
    /// DEFAULT_SUMMARY_CHARS).
    pub fn with_summary_chars(mut self, summary_chars: usize) -> Self {
        self.summary_chars = summary_chars;
        self
    }

    /// The concurrency cap.
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    /// How many tasks may wait for a slot.
    pub fn max_queue(&self) -> usize {
        self.max_queue
    }

    /// Total batch size this pool accepts (max_concurrent + max_queue).
    pub fn capacity(&self) -> usize {
        self.max_concurrent.saturating_add(self.max_queue)
    }

    /// Run tasks with exec and aggregate the outcome.
    ///
    /// exec receives the task and a CancelToken for THAT task: it is set when
    /// the *batch* is cancelled and, separately, when this task's own deadline
    /// expires. A long executor should therefore poll it and return early —
    /// that is how "timed out" becomes "stopped" instead of "still running
    /// somewhere". At most SubagentPool::max_concurrent executors run at a
    /// time; the rest wait. A batch larger than SubagentPool::capacity is
    /// refused with PoolError::QueueFull.
    ///
    /// One task failing, panicking or timing out never affects its siblings.
    pub fn run_batch<E>(&self, tasks: Vec<SubagentTask>, exec: E) -> Result<BatchOutcome, PoolError>
    where
        E: Fn(&SubagentTask, &CancelToken) -> Result<String, String> + Sync,
    {
        let cancel = CancelToken::new();
        self.run_batch_with_cancel(tasks, &cancel, exec)
    }

    /// Like SubagentPool::run_batch, but the batch can be cancelled by another
    /// thread through cancel.
    ///
    /// Semantics on cancellation: no further task starts, tasks that never
    /// started are reported cancelled, and a task that was already running is
    /// awaited and keeps its real result. Cancellation is checked before each
    /// scheduling decision and at least every POLL_INTERVAL while waiting.
    ///
    /// The token handed to an executor is per TASK, not the batch handle: the
    /// batch cancellation is propagated into it, and its own deadline sets it
    /// too (see the module docs).
    pub fn run_batch_with_cancel<E>(
        &self,
        tasks: Vec<SubagentTask>,
        cancel: &CancelToken,
        exec: E,
    ) -> Result<BatchOutcome, PoolError>
    where
        E: Fn(&SubagentTask, &CancelToken) -> Result<String, String> + Sync,
    {
        let total = tasks.len();
        let capacity = self.capacity();
        if total > capacity {
            return Err(PoolError::QueueFull {
                submitted: total,
                capacity,
                max_concurrent: self.max_concurrent,
                max_queue: self.max_queue,
            });
        }
        if total == 0 {
            return Ok(BatchOutcome::default());
        }

        // Degenerate cap: no task may run. Report every task as cancelled
        // instead of silently running them serially.
        if self.max_concurrent == 0 {
            let results = tasks.iter().map(|t| TaskResult::cancelled(&t.id)).collect();
            return Ok(BatchOutcome {
                succeeded: 0,
                failed: 0,
                cancelled: total,
                results,
            });
        }

        let mut slots: Vec<Option<TaskResult>> = (0..total).map(|_| None).collect();
        let mut started = 0usize;
        // One token per STARTED task. Before this, the executor was handed the
        // batch token itself, which meant a deadline could only be OBSERVED by
        // the driver: it dropped the slot and recorded REASON_TIMEOUT while the
        // worker kept running with no idea it had expired. A per-task token is
        // what turns the deadline into an instruction the worker can act on.
        let mut task_tokens: Vec<Option<CancelToken>> = (0..total).map(|_| None).collect();
        let (tx, rx) = mpsc::channel::<(usize, Result<String, String>)>();

        std::thread::scope(|scope| {
            let mut active: Vec<(usize, Instant, Option<Instant>)> = Vec::new();
            let mut stop_starting = false;

            loop {
                if !stop_starting && cancel.is_cancelled() {
                    stop_starting = true;
                    // Running tasks must learn about the batch cancellation
                    // too: they used to receive the batch token itself, so this
                    // propagation is what keeps their contract unchanged now
                    // that each task owns a token.
                    for token in task_tokens.iter().flatten() {
                        token.cancel();
                    }
                }

                // Fill free slots, in submission order. Nothing starts once the
                // batch is cancelled, which is what leaves the tail cancelled.
                while !stop_starting && started < total && active.len() < self.max_concurrent {
                    let idx = started;
                    started += 1;
                    let task = &tasks[idx];
                    let began = Instant::now();
                    // P2-38: `began + t` panics on overflow for an absurdly
                    // large timeout_secs (a model-supplied number, unbounded in
                    // spawn_agent). checked_add turns an unreachable deadline
                    // into None ("no deadline"), never a driver-thread panic.
                    active.push((idx, began, task.timeout.and_then(|t| began.checked_add(t))));

                    // The token this task's executor sees. It starts cancelled
                    // if the batch was already cancelled (the fill loop above
                    // runs before this, so that cannot happen, but a token is
                    // never handed out in the "wrong" state by accident).
                    let token = CancelToken::new();
                    if stop_starting || cancel.is_cancelled() {
                        token.cancel();
                    }
                    task_tokens[idx] = Some(token.clone());

                    let tx = tx.clone();
                    let exec_ref = &exec;
                    scope.spawn(move || {
                        // A panicking executor is a failure of THIS task only.
                        let outcome = catch_unwind(AssertUnwindSafe(|| exec_ref(task, &token)))
                            .unwrap_or_else(|payload| Err(panic_reason(payload)));
                        let _ = tx.send((idx, outcome));
                    });
                }

                if active.is_empty() {
                    if stop_starting || started >= total {
                        break;
                    }
                    // Unreachable in practice: a free slot with pending work was
                    // filled above. Loop again rather than spin forever.
                    continue;
                }

                // Enforce each task's own deadline.
                let now = Instant::now();
                let expired: Vec<(usize, Instant)> = active
                    .iter()
                    .filter_map(|(idx, began, deadline)| match deadline {
                        Some(dl) if *dl <= now => Some((*idx, *began)),
                        _ => None,
                    })
                    .collect();
                for (idx, began) in expired {
                    // Tell the worker BEFORE dropping its slot. Recording the
                    // timeout and leaving the worker uninformed is what made a
                    // deadline a lie: the batch said "that task timed out"
                    // while the task kept computing (and kept its sub-processes
                    // alive) for as long as it liked.
                    if let Some(token) = task_tokens[idx].as_ref() {
                        token.cancel();
                    }
                    active.retain(|(i, _, _)| *i != idx);
                    // A worker that ignores its token may still wind down; its
                    // late answer is dropped because this slot is already filled.
                    slots[idx] =
                        Some(TaskResult::failed(&tasks[idx].id, began.elapsed(), REASON_TIMEOUT));
                }
                if active.is_empty() {
                    continue;
                }

                let now = Instant::now();
                let wait = active
                    .iter()
                    .filter_map(|(_, _, deadline)| deadline.map(|dl| dl.saturating_duration_since(now)))
                    .min()
                    .map(|d| d.min(POLL_INTERVAL))
                    .unwrap_or(POLL_INTERVAL);

                match rx.recv_timeout(wait) {
                    Ok((idx, outcome)) => {
                        if slots[idx].is_none() {
                            let began = active
                                .iter()
                                .find(|(i, _, _)| *i == idx)
                                .map(|(_, began, _)| *began);
                            active.retain(|(i, _, _)| *i != idx);
                            if let Some(began) = began {
                                slots[idx] = Some(match outcome {
                                    Ok(text) => TaskResult {
                                        id: tasks[idx].id.clone(),
                                        ok: true,
                                        duration_ms: began.elapsed().as_millis() as u64,
                                        summary: summarize(&text, self.summary_chars),
                                        error: None,
                                    },
                                    Err(reason) => TaskResult::failed(
                                        &tasks[idx].id,
                                        began.elapsed(),
                                        &reason,
                                    ),
                                });
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Ok(self.finalize(&tasks, slots))
    }

    /// Count the buckets, materialise never-started tasks as cancelled, and keep
    /// submission order.
    fn finalize(&self, tasks: &[SubagentTask], slots: Vec<Option<TaskResult>>) -> BatchOutcome {
        let mut succeeded = 0;
        let mut failed = 0;
        let mut cancelled = 0;
        let mut results = Vec::with_capacity(tasks.len());
        for (idx, slot) in slots.into_iter().enumerate() {
            match slot {
                Some(result) => {
                    if result.ok {
                        succeeded += 1;
                    } else {
                        failed += 1;
                    }
                    results.push(result);
                }
                None => {
                    cancelled += 1;
                    results.push(TaskResult::cancelled(&tasks[idx].id));
                }
            }
        }
        BatchOutcome {
            succeeded,
            failed,
            cancelled,
            results,
        }
    }
}

/// First non-empty line of text, truncated to max_chars characters.
///
/// Truncation is character-based, so a multi-byte (e.g. CJK or emoji) summary is
/// never cut mid-codepoint. max_chars == 0 yields an empty string.
pub fn summarize(text: &str, max_chars: usize) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(max_chars)
        .collect()
}

/// Human-readable reason for an executor that panicked.
fn panic_reason(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    };
    format!("panic: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    /// Tracks how many executors run at the same time, and how often each ran.
    struct Concurrency {
        current: AtomicUsize,
        peak: AtomicUsize,
        calls: AtomicUsize,
    }

    impl Concurrency {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                current: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                calls: AtomicUsize::new(0),
            })
        }

        fn enter(self: &Arc<Self>) -> Entered {
            let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            Entered(self.clone())
        }

        fn peak(&self) -> usize {
            self.peak.load(Ordering::SeqCst)
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    struct Entered(Arc<Concurrency>);

    impl Drop for Entered {
        fn drop(&mut self) {
            self.0.current.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn tasks(ids: &[&str]) -> Vec<SubagentTask> {
        ids.iter().map(|id| SubagentTask::new(*id, "prompt")).collect()
    }

    #[test]
    fn default_queue_limit_is_eight_waiting_tasks() {
        let pool = SubagentPool::new(2);
        assert_eq!(pool.max_concurrent(), 2);
        assert_eq!(pool.max_queue(), DEFAULT_MAX_QUEUE);
        assert_eq!(pool.max_queue(), 8);
        assert_eq!(pool.capacity(), 10);
    }

    #[test]
    fn empty_batch_succeeds_without_running_anything() {
        let pool = SubagentPool::new(2);
        let out = pool
            .run_batch(Vec::new(), |_, _| -> Result<String, String> {
                panic!("an empty batch must never call the executor")
            })
            .expect("an empty batch is valid");
        assert_eq!(out.total(), 0);
        assert_eq!(out.succeeded, 0);
        assert_eq!(out.failed, 0);
        assert_eq!(out.cancelled, 0);
        assert!(out.ok());
        assert!(!out.all_failed());
    }

    #[test]
    fn within_cap_runs_up_to_the_cap_concurrently() {
        let pool = SubagentPool::new(2);
        let meter = Concurrency::new();
        let out = pool
            .run_batch(tasks(&["a", "b", "c", "d"]), {
                let meter = meter.clone();
                move |_task, _cancel| {
                    let _guard = meter.enter();
                    std::thread::sleep(Duration::from_millis(80));
                    Ok("done".to_string())
                }
            })
            .expect("batch");
        assert_eq!(out.succeeded, 4);
        assert_eq!(out.failed, 0);
        assert_eq!(meter.calls(), 4);
        assert_eq!(meter.peak(), 2, "the cap must be reached but never exceeded");
        assert!(out.ok());
    }

    #[test]
    fn cap_of_one_runs_tasks_one_at_a_time() {
        let pool = SubagentPool::new(1);
        let meter = Concurrency::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let out = pool
            .run_batch(tasks(&["a", "b", "c"]), {
                let meter = meter.clone();
                let order = order.clone();
                move |task, _cancel| {
                    let _guard = meter.enter();
                    std::thread::sleep(Duration::from_millis(20));
                    order.lock().expect("order lock").push(task.id.clone());
                    Ok(task.id.clone())
                }
            })
            .expect("batch");
        assert_eq!(out.succeeded, 3);
        assert_eq!(meter.peak(), 1, "a cap of one must serialise every task");
        let order = order.lock().expect("order lock").clone();
        assert_eq!(order, vec!["a", "b", "c"], "submission order must be kept");
    }

    #[test]
    fn over_cap_is_queued_not_rejected() {
        let pool = SubagentPool::new(1);
        let meter = Concurrency::new();
        let out = pool
            .run_batch(tasks(&["a", "b", "c", "d", "e"]), {
                let meter = meter.clone();
                move |_task, _cancel| {
                    let _guard = meter.enter();
                    std::thread::sleep(Duration::from_millis(10));
                    Ok("ok".to_string())
                }
            })
            .expect("a batch inside the queue bound must be accepted");
        assert_eq!(out.succeeded, 5);
        assert_eq!(out.cancelled, 0);
        assert_eq!(meter.peak(), 1);
    }

    #[test]
    fn queue_overflow_returns_a_clear_error_before_any_work() {
        let pool = SubagentPool::new(1).with_max_queue(1);
        let meter = Concurrency::new();
        let err = pool
            .run_batch(tasks(&["a", "b", "c"]), {
                let meter = meter.clone();
                move |_task, _cancel| {
                    let _guard = meter.enter();
                    Ok("ok".to_string())
                }
            })
            .expect_err("3 tasks exceed 1 running + 1 queued");
        assert_eq!(
            err,
            PoolError::QueueFull {
                submitted: 3,
                capacity: 2,
                max_concurrent: 1,
                max_queue: 1,
            }
        );
        assert!(err.to_string().contains("queue"), "{err}");
        assert_eq!(meter.calls(), 0, "a refused batch must not start any task");
    }

    #[test]
    fn one_failure_does_not_affect_its_siblings() {
        let pool = SubagentPool::new(2);
        let out = pool
            .run_batch(tasks(&["a", "boom", "c"]), |task, _cancel| {
                if task.id == "boom" {
                    Err("model exploded".to_string())
                } else {
                    Ok(format!("{}-done / second line", task.id))
                }
            })
            .expect("batch");
        assert_eq!(out.succeeded, 2);
        assert_eq!(out.failed, 1);
        assert_eq!(out.cancelled, 0);
        assert!(out.ok(), "one broken sibling must not fail the batch");
        assert!(!out.all_failed());
        let boom = out.results.iter().find(|r| r.id == "boom").expect("boom result");
        assert_eq!(boom.error.as_deref(), Some("model exploded"));
        assert_eq!(boom.summary, "");
        let a = out.results.iter().find(|r| r.id == "a").expect("a result");
        assert_eq!(a.summary, "a-done / second line");
    }

    #[test]
    fn all_failures_mark_the_batch_failed() {
        let pool = SubagentPool::new(3);
        let out = pool
            .run_batch(tasks(&["a", "b", "c"]), |_task, _cancel| Err("nope".to_string()))
            .expect("batch");
        assert_eq!(out.succeeded, 0);
        assert_eq!(out.failed, 3);
        assert_eq!(out.cancelled, 0);
        assert!(!out.ok());
        assert!(out.all_failed());
    }

    #[test]
    fn a_task_timeout_is_isolated_and_reported_as_timeout() {
        let pool = SubagentPool::new(2);
        let batch = vec![
            SubagentTask::new("slow", "p").with_timeout(Duration::from_millis(40)),
            SubagentTask::new("fast", "p"),
        ];
        let out = pool
            .run_batch(batch, |task, _cancel| {
                if task.id == "slow" {
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(format!("finished {}", task.id))
            })
            .expect("batch");
        assert_eq!(out.succeeded, 1);
        assert_eq!(out.failed, 1);
        assert!(out.ok(), "one timeout must not fail the batch");
        let slow = out.results.iter().find(|r| r.id == "slow").expect("slow result");
        assert!(slow.timed_out(), "{slow:?}");
        assert_eq!(slow.error.as_deref(), Some(REASON_TIMEOUT));
        assert!(
            slow.duration_ms < 250,
            "the pool must give up at the deadline, not when the worker ends: {} ms",
            slow.duration_ms
        );
        assert!(out.results.iter().find(|r| r.id == "fast").expect("fast").ok);
    }

    /// A deadline must STOP the task it expires on, not just change what the
    /// pool writes down about it.
    ///
    /// The executor here behaves like a real child: it runs until something
    /// tells it to stop, and it can only be told through the token it was
    /// handed. On a pool that only records the timeout, that token is never set
    /// — so the child runs to its own 5 s limit, the result comes back Ok, and
    /// `timed_out()` is false. This test therefore separates "the deadline was
    /// wired to the worker" from "the deadline was bookkeeping".
    #[test]
    fn a_deadline_stops_the_running_task_instead_of_leaving_it_resident() {
        let pool = SubagentPool::new(2);
        let batch = vec![SubagentTask::new("hung", "p").with_timeout(Duration::from_millis(120))];
        let told_to_stop = Arc::new(AtomicBool::new(false));
        let flag = told_to_stop.clone();

        let began = Instant::now();
        let out = pool
            .run_batch(batch, move |_task, token| {
                let give_up = Instant::now() + Duration::from_secs(5);
                while Instant::now() < give_up {
                    if token.is_cancelled() {
                        flag.store(true, Ordering::SeqCst);
                        return Err("told to stop".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok("ran to its own end".to_string())
            })
            .expect("batch");
        let elapsed = began.elapsed();

        let only = out.results.first().expect("one result");
        assert!(only.timed_out(), "the deadline must be reported: {only:?}");
        assert!(
            told_to_stop.load(Ordering::SeqCst),
            "the deadline must reach the worker: a pool that only records it leaves the task running"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the batch must come back at the deadline, not when the worker ends: {elapsed:?}"
        );
    }

    #[test]
    fn batch_cancel_keeps_finished_work_and_cancels_unstarted() {
        let pool = SubagentPool::new(1);
        let cancel = CancelToken::new();
        let second_started = Arc::new(AtomicBool::new(false));
        let third_calls = Arc::new(AtomicUsize::new(0));

        let canceller = {
            let cancel = cancel.clone();
            let second_started = second_started.clone();
            std::thread::spawn(move || {
                let mut waited = 0;
                while !second_started.load(Ordering::SeqCst) && waited < 400 {
                    std::thread::sleep(Duration::from_millis(5));
                    waited += 1;
                }
                std::thread::sleep(Duration::from_millis(30));
                cancel.cancel();
            })
        };

        let out = pool
            .run_batch_with_cancel(tasks(&["a", "b", "c"]), &cancel, {
                let second_started = second_started.clone();
                let third_calls = third_calls.clone();
                move |task, cancel| match task.id.as_str() {
                    "a" => Ok("a done".to_string()),
                    "b" => {
                        second_started.store(true, Ordering::SeqCst);
                        // Cooperative: the real executor would check the token
                        // too. Bounded so a broken test cannot hang.
                        let mut waited = 0;
                        while !cancel.is_cancelled() && waited < 400 {
                            std::thread::sleep(Duration::from_millis(5));
                            waited += 1;
                        }
                        Ok("b finished anyway".to_string())
                    }
                    _ => {
                        third_calls.fetch_add(1, Ordering::SeqCst);
                        Ok("must not run".to_string())
                    }
                }
            })
            .expect("batch");
        canceller.join().expect("canceller thread");

        assert_eq!(out.cancelled, 1);
        assert_eq!(out.succeeded, 2, "work that already finished keeps its result");
        assert_eq!(third_calls.load(Ordering::SeqCst), 0, "unstarted work must not run");
        let third = out.results.iter().find(|r| r.id == "c").expect("c result");
        assert!(third.was_cancelled(), "{third:?}");
        assert_eq!(third.duration_ms, 0);
        assert_eq!(third.error.as_deref(), Some(REASON_CANCELLED));
        assert_eq!(out.results.last().map(|r| r.id.as_str()), Some("c"));
    }

    #[test]
    fn a_pre_cancelled_batch_never_calls_the_executor() {
        let pool = SubagentPool::new(2);
        let cancel = CancelToken::new();
        cancel.cancel();
        let meter = Concurrency::new();
        let out = pool
            .run_batch_with_cancel(tasks(&["a", "b", "c"]), &cancel, {
                let meter = meter.clone();
                move |_task, _cancel| {
                    let _guard = meter.enter();
                    Ok("ok".to_string())
                }
            })
            .expect("batch");
        assert_eq!(out.succeeded, 0);
        assert_eq!(out.cancelled, 3);
        assert_eq!(out.failed, 0);
        assert_eq!(meter.calls(), 0);
        assert!(!out.ok());
        assert!(out.all_failed());
    }

    #[test]
    fn summaries_are_truncated_to_the_char_limit() {
        let pool = SubagentPool::new(1).with_summary_chars(10);
        let out = pool
            .run_batch(tasks(&["long"]), |_task, _cancel| {
                Ok(format!("  {} and more text", "x".repeat(500)))
            })
            .expect("batch");
        let result = &out.results[0];
        assert_eq!(result.summary.chars().count(), 10, "{}", result.summary);
        assert_eq!(result.summary, "xxxxxxxxxx");
    }

    #[test]
    fn unicode_summaries_are_truncated_on_char_boundaries() {
        let pool = SubagentPool::new(1).with_summary_chars(5);
        let text = "🎉✅中文测试😀".repeat(20);
        let out = pool
            .run_batch(tasks(&["cjk"]), move |_task, _cancel| Ok(text.clone()))
            .expect("batch");
        let summary = &out.results[0].summary;
        assert_eq!(summary.chars().count(), 5);
        assert_eq!(summary, "🎉✅中文测");
    }

    #[test]
    fn summarize_uses_the_first_non_empty_line() {
        assert_eq!(summarize("\n\n  hello world  \nrest", 100), "hello world");
        assert_eq!(summarize("", 100), "");
        assert_eq!(summarize("abcdef", 0), "");
        assert_eq!(summarize("abcdef", 3), "abc");
    }

    #[test]
    fn zero_cap_cancels_every_task_without_running_them() {
        let pool = SubagentPool::new(0);
        let meter = Concurrency::new();
        let out = pool
            .run_batch(tasks(&["a", "b"]), {
                let meter = meter.clone();
                move |_task, _cancel| {
                    let _guard = meter.enter();
                    Ok("ok".to_string())
                }
            })
            .expect("batch");
        assert_eq!(out.succeeded, 0);
        assert_eq!(out.cancelled, 2);
        assert_eq!(out.results.len(), 2);
        assert_eq!(meter.calls(), 0, "a zero cap cannot run anything");
        assert!(!out.ok());
        assert!(out.all_failed());
    }

    #[test]
    fn each_result_reports_its_own_duration() {
        // v3.0: "per task" means each result carries ITS OWN number, which is
        // what a shared batch duration would not do.
        //
        // v4.4.0: comparing the two wall-clock numbers WITH EACH OTHER is a race
        // in its own right — on a loaded runner the 20ms task measured the same
        // millisecond count as the 80ms one (95 vs 95) and the test failed for
        // the machine's sake. The executor now times itself, so each result is
        // compared with the task that produced it: a shared batch number would
        // be off by the sibling's whole sleep.
        const SLOW_MS: u64 = 800;
        const SLACK_MS: u64 = SLOW_MS / 2;
        let pool = SubagentPool::new(2);
        let own: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
        let out = pool
            .run_batch(tasks(&["quick", "slow"]), |task, _cancel| {
                let began = Instant::now();
                let ms = if task.id == "quick" { 20 } else { SLOW_MS };
                std::thread::sleep(Duration::from_millis(ms));
                let elapsed = began.elapsed().as_millis() as u64;
                own.lock()
                    .expect("own durations")
                    .push((task.id.clone(), elapsed));
                Ok(task.id.clone())
            })
            .expect("batch");
        let own = own.into_inner().expect("own durations");
        assert_eq!(own.len(), 2, "every task times itself");
        for result in &out.results {
            let mine = own
                .iter()
                .find(|(id, _)| *id == result.id)
                .map(|(_, ms)| *ms)
                .expect("timed task");
            assert!(
                result.duration_ms >= mine,
                "{} reported {}ms but its own task took {}ms",
                result.id, result.duration_ms, mine
            );
            assert!(
                result.duration_ms - mine < SLACK_MS,
                "{} reported {}ms for a task that took {}ms — that is a shared batch number",
                result.id, result.duration_ms, mine
            );
        }
    }

    #[test]
    fn results_follow_submission_order_even_when_work_finishes_out_of_order() {
        let pool = SubagentPool::new(3);
        let out = pool
            .run_batch(tasks(&["t0", "t1", "t2"]), |task, _cancel| {
                let ms = match task.id.as_str() {
                    "t0" => 60,
                    "t1" => 10,
                    _ => 30,
                };
                std::thread::sleep(Duration::from_millis(ms));
                Ok(task.id.clone())
            })
            .expect("batch");
        let ids: Vec<&str> = out.results.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["t0", "t1", "t2"]);
    }

    #[test]
    fn a_panicking_executor_fails_only_its_own_task() {
        let pool = SubagentPool::new(2);
        let out = pool
            .run_batch(tasks(&["a", "boom", "c"]), |task, _cancel| {
                if task.id == "boom" {
                    panic!("executor blew up");
                }
                Ok("fine".to_string())
            })
            .expect("a panic must be aggregated, not propagated");
        assert_eq!(out.succeeded, 2);
        assert_eq!(out.failed, 1);
        assert!(out.ok());
        let boom = out.results.iter().find(|r| r.id == "boom").expect("boom");
        let reason = boom.error.as_deref().unwrap_or("");
        assert!(reason.starts_with("panic: "), "{reason}");
        assert!(reason.contains("executor blew up"), "{reason}");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-38: began + t panicked on overflow for a huge model-supplied
    /// timeout_secs, killing the driver thread. An unreachable deadline must
    /// mean "no deadline", not a panic.
    #[test]
    fn p2_38_absurd_task_timeout_does_not_panic_the_driver() {
        let pool = SubagentPool::new(1);
        let task = SubagentTask {
            id: "huge".to_string(),
            prompt: "p".to_string(),
            timeout: Some(Duration::MAX),
        };
        let out = pool
            .run_batch(vec![task], |_task, _cancel| -> Result<String, String> { Ok("ok".to_string()) })
            .expect("a Duration::MAX timeout must not panic the pool");
        assert_eq!(out.succeeded, 1, "the task still runs to completion: {out:?}");
    }
}
