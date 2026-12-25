//! Cooperative scheduler with work-stealing

use super::*;
use crossbeam::queue::SegQueue;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::pin::Pin;
use std::future::Future;

/// Task priority
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub enum Priority {
    Background = 0,
    Low = 1,
    Normal = 2,
    High = 3,
    Realtime = 4,
}

/// Scheduler with work-stealing across priority queues
pub struct Scheduler {
    queues: [Arc<SegQueue<TaskHandle>>; 5],
    /// Worker threads, stored behind a mutex so `start_workers`/`join_workers`
    /// can take `&self` (a `Kernel` only ever hands out `Arc<Scheduler>`).
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    shutdown: Arc<AtomicBool>,
    /// Tasks the scheduler still owes work for: queued, or popped and running.
    ///
    /// KRN-009: this set is the single source of truth for `task_count()`.
    /// The old code kept a bare `AtomicUsize` and decremented it on *every*
    /// `deschedule` call, so killing the same task twice wrapped the counter
    /// around to `usize::MAX`. Removing from a set can only succeed once per
    /// task, so the count can no longer underflow.
    live: Arc<Mutex<HashSet<TaskId>>>,
    max_tasks: usize,
}

impl Scheduler {
    pub fn new(max_tasks: usize) -> anyhow::Result<Self> {
        let mut queues = Vec::with_capacity(5);
        for _ in 0..5 {
            queues.push(Arc::new(SegQueue::new()));
        }

        Ok(Self {
            queues: [
                queues[0].clone(),
                queues[1].clone(),
                queues[2].clone(),
                queues[3].clone(),
                queues[4].clone(),
            ],
            workers: Mutex::new(Vec::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
            live: Arc::new(Mutex::new(HashSet::new())),
            max_tasks,
        })
    }

    /// Spawn a task into the normal priority queue
    pub fn spawn(&self, task: Arc<Mutex<Task>>) -> anyhow::Result<()> {
        self.spawn_at(task, Priority::Normal)
    }

    /// Spawn a task at a given priority
    pub fn spawn_at(&self, task: Arc<Mutex<Task>>, priority: Priority) -> anyhow::Result<()> {
        let id = task.lock().id;
        {
            let mut live = self.live.lock();
            if live.len() >= self.max_tasks {
                anyhow::bail!("Max tasks reached");
            }
            live.insert(id);
        }
        self.queues[priority as usize].push(TaskHandle { task, priority });
        Ok(())
    }

    /// Remove a task from the scheduler's bookkeeping.
    ///
    /// Returns `true` only when the task was actually live. KRN-009: this used
    /// to decrement a counter unconditionally, so a repeated call (e.g. a
    /// double `Kernel::kill`) underflowed it. Now a second call is a no-op.
    pub fn deschedule(&self, id: TaskId) -> bool {
        self.live.lock().remove(&id)
    }

    /// Start worker threads
    pub fn start_workers(&self, num_workers: usize) {
        for i in 0..num_workers {
            let queues = self.queues.clone();
            let shutdown = Arc::clone(&self.shutdown);
            let live = Arc::clone(&self.live);
            let handle = std::thread::Builder::new()
                .name(format!("close-sched-{}", i))
                .spawn(move || worker_loop(queues, shutdown, live))
                .expect("Failed to spawn worker");
            self.workers.lock().push(handle);
        }
    }

    /// Signal workers to stop
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Wait for workers to drain remaining tasks and finish
    pub fn join_workers(&self) {
        let mut attempts = 0;
        while self.task_count() > 0 && attempts < 2000 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            attempts += 1;
        }
        self.shutdown();
        let handles: Vec<_> = self.workers.lock().drain(..).collect();
        for handle in handles {
            let _ = handle.join();
        }
    }

    /// Number of tasks currently scheduled or running
    pub fn task_count(&self) -> usize {
        self.live.lock().len()
    }
}

/// Task handle for scheduling
pub struct TaskHandle {
    pub task: Arc<Mutex<Task>>,
    pub priority: Priority,
}

fn worker_loop(
    queues: [Arc<SegQueue<TaskHandle>>; 5],
    shutdown: Arc<AtomicBool>,
    live: Arc<Mutex<HashSet<TaskId>>>,
) {
    while !shutdown.load(Ordering::Relaxed) {
        let mut found = false;

        // Check queues in priority order (high to low)
        for priority in (0..5).rev() {
            if let Some(handle) = queues[priority].pop() {
                let id = handle.task.lock().id;

                // KRN-010: the task may have been killed while it was still
                // sitting in the queue. `Kernel::kill` deschedules it, which
                // drops it from the live set; the handle is still in the
                // (lock-free) queue, so skip it here instead of running it.
                // Its bookkeeping was already adjusted — do not touch the
                // count a second time.
                let still_live = {
                    let l = live.lock();
                    l.contains(&id)
                };
                if !still_live {
                    found = true;
                    break;
                }

                // Take the entry point OUT of the task under the lock, then
                // drop the lock before invoking it — the closure may block
                // for a long time and we don't want to starve other workers
                // that need to inspect this same task.
                let entry_point: Option<Box<dyn FnOnce() + Send>> = {
                    let mut task = handle.task.lock();
                    task.state = crate::kernel::TaskState::Running;
                    
                    task.entry_point.take()
                };

                // Run the actual work.
                let outcome = match entry_point {
                    // KRN-012: a panic is not a clean exit. It is logged at
                    // ERROR level and left behind a distinguishable state.
                    Some(ep) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(ep)) {
                        Ok(()) => crate::kernel::TaskState::Exited,
                        Err(payload) => {
                            let reason = panic_reason(payload.as_ref());
                            tracing::error!(
                                target: "kernel",
                                task = id.0.0,
                                "task panicked: {reason}"
                            );
                            crate::kernel::TaskState::Panicked
                        }
                    },
                    // Bookkeeping-only tasks (e.g. tests) without an entry point
                    // just transition Ready -> Running -> Exited.
                    None => crate::kernel::TaskState::Exited,
                };

                // Mark final state.
                {
                    let mut task = handle.task.lock();
                    task.state = outcome;
                }

                live.lock().remove(&id);
                found = true;
                break;
            }
        }

        if !found {
            std::thread::sleep(std::time::Duration::from_micros(10));
        }
    }
}

/// Best-effort human-readable message from a caught panic payload.
fn panic_reason(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Async task handle
pub struct AsyncTask {
    future: Pin<Box<dyn Future<Output = ()> + Send>>,
    waker: Option<Waker>,
}

impl Future for AsyncTask {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.waker = Some(cx.waker().clone());
        self.future.as_mut().poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Task;
    use crate::KernelConfig;

    #[test]
    fn spawn_counts_tasks() {
        let sched = Scheduler::new(1000).unwrap();
        assert_eq!(sched.task_count(), 0);
        sched.spawn(Arc::new(Mutex::new(Task::new("t".into(), &KernelConfig::default())))).unwrap();
        sched.spawn(Arc::new(Mutex::new(Task::new("t2".into(), &KernelConfig::default())))).unwrap();
        assert_eq!(sched.task_count(), 2);
    }

    #[test]
    fn spawn_respects_max() {
        let sched = Scheduler::new(3).unwrap();
        for _ in 0..3 {
            sched.spawn(Arc::new(Mutex::new(Task::new("t".into(), &KernelConfig::default())))).unwrap();
        }
        assert!(sched.spawn(Arc::new(Mutex::new(Task::new("overflow".into(), &KernelConfig::default())))).is_err());
    }

    #[test]
    fn priority_spawn_places_in_priority_queue() {
        let sched = Scheduler::new(100).unwrap();
        sched.spawn_at(Arc::new(Mutex::new(Task::new("high".into(), &KernelConfig::default()))), Priority::High).unwrap();
        sched.spawn_at(Arc::new(Mutex::new(Task::new("bg".into(), &KernelConfig::default()))), Priority::Background).unwrap();
        assert_eq!(sched.task_count(), 2);
    }

    #[test]
    fn workers_drain_queues() {
        let sched = Scheduler::new(100).unwrap();
        for _ in 0..20 {
            sched.spawn(Arc::new(Mutex::new(Task::new("t".into(), &KernelConfig::default())))).unwrap();
        }
        sched.start_workers(2);
        std::thread::sleep(std::time::Duration::from_millis(100));
        sched.join_workers();
        assert_eq!(sched.task_count(), 0);
    }

    /// P-FIX regression: the scheduler MUST actually invoke each task's
    /// entry-point closure, not just transition its state from Ready to
    /// Exited without running. Previously this test would silently pass
    /// because task_count was decremented; the closure was never called.
    #[test]
    fn workers_invoke_entry_point() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let counter = Arc::new(AtomicUsize::new(0));
        let sched = Scheduler::new(100).unwrap();
        for _ in 0..10 {
            let c = Arc::clone(&counter);
            let task = Arc::new(Mutex::new(Task {
                entry_point: Some(Box::new(move || {
                    c.fetch_add(1, Ordering::Relaxed);
                })),
                ..Task::new("t".into(), &KernelConfig::default())
            }));
            sched.spawn(task).unwrap();
        }
        sched.start_workers(2);
        std::thread::sleep(std::time::Duration::from_millis(200));
        sched.join_workers();
        assert_eq!(counter.load(Ordering::Relaxed), 10, "every entry point must run");
        assert_eq!(sched.task_count(), 0);
    }

    /// KRN-009 regression: `deschedule` used to decrement unconditionally, so
    /// killing the same task twice wrapped `task_count` around to `usize::MAX`.
    #[test]
    fn deschedule_twice_does_not_underflow_task_count() {
        let sched = Scheduler::new(100).unwrap();
        let task = Arc::new(Mutex::new(Task::new("t".into(), &KernelConfig::default())));
        let id = task.lock().id;
        sched.spawn(task).unwrap();
        assert_eq!(sched.task_count(), 1);

        sched.deschedule(id);
        assert_eq!(sched.task_count(), 0);

        // Killing the same task again must be a no-op, not a usize wrap-around.
        sched.deschedule(id);
        sched.deschedule(id);
        assert_eq!(
            sched.task_count(),
            0,
            "repeated deschedule must not underflow the live task count"
        );

        // An id the scheduler never saw must not move the counter either.
        sched.deschedule(TaskId::new());
        assert_eq!(sched.task_count(), 0);
    }

    /// KRN-012 regression: a panicking task used to be collapsed into
    /// `Exited`, making a crash indistinguishable from a clean finish.
    #[test]
    fn panicking_task_is_distinguishable_from_clean_exit() {
        let sched = Scheduler::new(100).unwrap();
        let task = Arc::new(Mutex::new(Task {
            entry_point: Some(Box::new(|| panic!("scheduler test panic"))),
            ..Task::new("panicker".into(), &KernelConfig::default())
        }));
        sched.spawn(Arc::clone(&task)).unwrap();
        sched.start_workers(1);
        sched.join_workers();

        let state = task.lock().state;
        assert_eq!(
            state,
            crate::kernel::TaskState::Panicked,
            "a panicking task must be reported as Panicked, not as a clean exit (got {state:?})"
        );
    }

    // --- KRN-012: capture the panic log -----------------------------------
    //
    // The audit said the panic branch only *promised* a log in a comment. This
    // minimal subscriber (no extra dependency) records ERROR events so the test
    // can assert one is actually emitted.

    static ERROR_EVENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    /// Every ERROR message seen so far. Other tests run in parallel against
    /// the same global subscriber, so this has to be a list, not one slot.
    static ERROR_MESSAGES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    static INSTALL: std::sync::Once = std::sync::Once::new();

    struct ErrorCapture;

    struct MessageField(String);

    impl tracing::field::Visit for MessageField {
        fn record_debug(
            &mut self,
            field: &tracing::field::Field,
            value: &dyn std::fmt::Debug,
        ) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl tracing::Subscriber for ErrorCapture {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(
            &self,
            _span: &tracing::span::Id,
            _follows: &tracing::span::Id,
        ) {
        }

        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::ERROR {
                ERROR_EVENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut visitor = MessageField(String::new());
                event.record(&mut visitor);
                ERROR_MESSAGES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(visitor.0);
            }
        }

        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn install_log_capture() {
        INSTALL.call_once(|| {
            // Only one global subscriber per process; ignore a previous one.
            let _ = tracing::subscriber::set_global_default(ErrorCapture);
        });
    }

    /// KRN-012: a caught panic must produce a real ERROR-level log carrying the
    /// panic reason — not just a comment claiming that it does.
    #[test]
    fn panicking_task_emits_error_log() {
        use std::sync::atomic::Ordering;

        install_log_capture();
        let before = ERROR_EVENTS.load(Ordering::Relaxed);

        let sched = Scheduler::new(10).unwrap();
        let task = Arc::new(Mutex::new(Task {
            entry_point: Some(Box::new(|| panic!("boom-for-log"))),
            ..Task::new("panicker".into(), &KernelConfig::default())
        }));
        sched.spawn(Arc::clone(&task)).unwrap();
        sched.start_workers(1);
        sched.join_workers();

        let after = ERROR_EVENTS.load(Ordering::Relaxed);
        assert!(
            after > before,
            "a panicking task must emit a tracing::error event"
        );
        let messages = ERROR_MESSAGES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert!(
            messages.iter().any(|m| m.contains("boom-for-log")),
            "the ERROR log must carry the panic reason, got {messages:?}"
        );
    }
}

