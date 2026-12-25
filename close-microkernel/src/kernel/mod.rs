//! Kernel core: tasks, objects, IPC routing

use super::*;
use parking_lot::{RwLock, Mutex};
use crossbeam::queue::SegQueue;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use crate::ipc::IpcMsg;
pub use crate::ipc::ChanId;
use crate::plugin::ServiceHost;

/// Kernel configuration
#[derive(Debug, Clone)]
pub struct KernelConfig {
    pub max_tasks: usize,
    pub default_mem_limit: usize,
    pub default_cpu_quota: std::time::Duration,
}

impl Default for KernelConfig {
    fn default() -> Self {
        Self {
            max_tasks: 10000,
            default_mem_limit: 64 * 1024 * 1024, // 64 MB
            default_cpu_quota: std::time::Duration::from_millis(10),
        }
    }
}

/// Unique object identifier
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, PartialOrd, Ord)]
pub struct ObjId(pub u64);

impl Default for ObjId {
    fn default() -> Self {
        Self::new()
    }
}

impl ObjId {
    pub fn new() -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// Task identifier
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct TaskId(pub ObjId);

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskId {
    pub fn new() -> Self {
        Self(ObjId::new())
    }
}

/// Task state
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TaskState {
    Ready,
    Running,
    Blocked,
    /// The task's entry point panicked. KRN-012: kept distinct from `Exited`
    /// so a crash is not reported as a clean finish.
    Panicked,
    Exited,
}

/// Kernel task control block
pub struct Task {
    pub id: TaskId,
    pub name: String,
    pub caps: CapTable,
    pub ipc_queue: Arc<SegQueue<IpcMsg>>,
    pub state: TaskState,
    pub mem_limit: usize,
    pub cpu_quota: Duration,
    pub created_at: Instant,
    pub priority: Priority,
    /// The closure the worker thread will run.
    /// None means an empty/no-op task (kept for backwards compatibility with
    /// tests that just exercise bookkeeping without invoking real work).
    pub entry_point: Option<Box<dyn FnOnce() + Send>>,
    /// Address -> length of the regions this task has mapped through the
    /// `MemMap` syscall. KRN-015: `MemMap`/`MemUnmap` used to return success
    /// without recording anything, so `MemUnmap` of a region that was never
    /// mapped also "succeeded". Tracking them makes the calls checkable.
    pub mappings: HashMap<usize, usize>,
}

impl Task {
    pub fn new(name: String, config: &KernelConfig) -> Self {
        Self {
            id: TaskId::new(),
            name,
            caps: CapTable::new(),
            ipc_queue: Arc::new(SegQueue::new()),
            state: TaskState::Ready,
            mem_limit: config.default_mem_limit,
            cpu_quota: config.default_cpu_quota,
            created_at: Instant::now(),
            priority: Priority::Normal,
            entry_point: None,
            mappings: HashMap::new(),
        }
    }
}

/// Task priority
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub enum Priority {
    Background = 0,
    Low = 1,
    Normal = 2,
    High = 3,
    Realtime = 4,
}

/// Microkernel instance
pub struct Kernel {
    tasks: RwLock<HashMap<TaskId, Arc<Mutex<Task>>>>,
    #[allow(dead_code)]
    config: KernelConfig,
    scheduler: Arc<Scheduler>,
    ipc_router: IpcRouter,
    /// Service composition layer hosted by this kernel (reference Cordis parity).
    services: Arc<ServiceHost>,
}

impl Kernel {
    pub fn new(config: KernelConfig) -> anyhow::Result<Self> {
        let scheduler = Arc::new(Scheduler::new(config.max_tasks)?);
        Ok(Self {
            tasks: RwLock::new(HashMap::new()),
            config,
            scheduler,
            ipc_router: IpcRouter::new(),
            services: ServiceHost::new(),
        })
    }

    /// Spawn a new task with an entry-point closure.
/// The closure runs on a worker thread when the scheduler picks it up.
    pub fn spawn<F>(&self, name: String, entry: F) -> anyhow::Result<TaskId>
    where
        F: FnOnce() + Send + 'static,
    {
        let task = Arc::new(Mutex::new(Task {
            entry_point: Some(Box::new(entry)),
            ..Task::new(name, &self.config)
        }));
        let id = task.lock().id;
        self.tasks.write().insert(id, task.clone());
        if let Err(e) = self.scheduler.spawn(task) {
            // KRN-011: the scheduler rejected the task (e.g. max_tasks hit).
            // Roll back the table insert, otherwise a task that can never run
            // stays visible forever and inflates task_count().
            self.tasks.write().remove(&id);
            return Err(e);
        }
        Ok(id)
    }

    /// Get task by ID
    pub fn get_task(&self, id: TaskId) -> Option<Arc<Mutex<Task>>> {
        self.tasks.read().get(&id).cloned()
    }

    /// Kill a task
    ///
    /// KRN-010: this used to only flip the task state, leaving the already
    /// queued handle (and its entry point) intact, so the worker happily ran
    /// the closure after the kill. Now the task is descheduled — workers skip
    /// cancelled handles — and any entry point that has not started yet is
    /// dropped so it can never be invoked.
    pub fn kill(&self, id: TaskId) -> anyhow::Result<()> {
        if let Some(task) = self.tasks.write().remove(&id) {
            {
                let mut task = task.lock();
                task.state = TaskState::Exited;
                task.entry_point.take();
            }
            self.scheduler.deschedule(id);
        }
        Ok(())
    }

    /// Service registry / plugin host owned by this kernel.
    pub fn services(&self) -> &Arc<ServiceHost> {
        &self.services
    }

    /// Get scheduler reference
    pub fn scheduler(&self) -> Arc<Scheduler> {
        self.scheduler.clone()
    }

    /// Get IPC router
    pub fn ipc_router(&self) -> &IpcRouter {
        &self.ipc_router
    }

    /// Number of tasks that are queued or running right now.
    ///
    /// It used to be `tasks.len()` - the registry of every task ever spawned
    /// minus the killed ones - so a runtime whose demo tasks had long finished
    /// still reported "kernel tasks 2" (KRN-006). The scheduler's live set is
    /// the authoritative answer: a task leaves it when it finishes, panics or is
    /// killed.
    pub fn task_count(&self) -> usize {
        self.scheduler.task_count()
    }

    /// Get current task (thread-local)
    pub fn current_task() -> Option<TaskId> {
        CURRENT_TASK.with(|t| *t.borrow())
    }

    /// Set current task (for syscall context)
    pub fn set_current_task(id: TaskId) {
        CURRENT_TASK.with(|t| *t.borrow_mut() = Some(id));
    }
}

thread_local! {
    static CURRENT_TASK: std::cell::RefCell<Option<TaskId>> = const { std::cell::RefCell::new(None) };
}

/// IPC message router
pub struct IpcRouter {
    channels: RwLock<HashMap<ChanId, Arc<Chan>>>,
}

impl Default for IpcRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl IpcRouter {
    pub fn new() -> Self {
        Self {
            channels: RwLock::new(HashMap::new()),
        }
    }

    pub fn create_channel(&self, capacity: usize) -> (ChanId, Arc<Chan>) {
        let id = ChanId(ObjId::new());
        let chan = Arc::new(Chan::new(capacity));
        self.channels.write().insert(id, chan.clone());
        (id, chan)
    }

    pub fn get_channel(&self, id: ChanId) -> Option<Arc<Chan>> {
        self.channels.read().get(&id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_kernel() -> Kernel {
        Kernel::new(KernelConfig::default()).unwrap()
    }

    #[test]
    fn kernel_initializes() {
        let kernel = test_kernel();
        assert!(kernel.get_task(TaskId::new()).is_none());
    }

    #[test]
    fn spawn_and_get_task() {
        let kernel = test_kernel();
        let id = kernel.spawn("worker".to_string(), || {}).unwrap();
        let task = kernel.get_task(id).unwrap();
        assert_eq!(task.lock().name, "worker");
        assert_eq!(task.lock().id, id);
    }

    #[test]
    fn kill_task_marks_exited() {
        let kernel = test_kernel();
        let id = kernel.spawn("doomed".to_string(), || {}).unwrap();
        kernel.kill(id).unwrap();
        assert!(kernel.get_task(id).is_none());
    }

    #[test]
    fn task_ids_are_unique() {
        let kernel = test_kernel();
        let a = kernel.spawn("a".to_string(), || {}).unwrap();
        let _b = kernel.spawn("b".to_string(), || {}).unwrap();
        assert_ne!(a, TaskId::new());
    }

    /// KRN-010 regression: `kill` only flipped the task state, leaving the
    /// already-queued handle intact, so the worker still ran the closure.
    #[test]
    fn kill_cancels_a_queued_task_before_it_runs() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let kernel = test_kernel();
        let ran = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&ran);
        let id = kernel
            .spawn("doomed".to_string(), move || {
                flag.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();

        // Kill while the task is still sitting in the scheduler queue.
        kernel.kill(id).unwrap();
        kernel.scheduler().start_workers(2);
        std::thread::sleep(Duration::from_millis(200));
        kernel.scheduler().join_workers();

        assert_eq!(
            ran.load(Ordering::Relaxed),
            0,
            "a task killed before it started must never run"
        );
        assert_eq!(kernel.scheduler().task_count(), 0);
        assert!(kernel.get_task(id).is_none());
    }

    /// KRN-011 regression: `spawn` published the task into the table *before*
    /// the scheduler accepted it, so a rejected spawn left a task that could
    /// never run (and inflated `task_count`).
    #[test]
    fn rejected_spawn_does_not_leave_a_task_behind() {
        let kernel = Kernel::new(KernelConfig {
            max_tasks: 1,
            ..KernelConfig::default()
        })
        .unwrap();
        let first = kernel.spawn("first".to_string(), || {}).unwrap();
        assert_eq!(kernel.task_count(), 1);

        let second = kernel.spawn("second".to_string(), || {});
        assert!(second.is_err(), "second spawn must be rejected by the scheduler");
        assert_eq!(
            kernel.task_count(),
            1,
            "a rejected task must not linger in the task table"
        );
        assert!(kernel.get_task(first).is_some());
    }

    #[test]
    fn channel_create_and_get() {
        let kernel = test_kernel();
        let (id, chan) = kernel.ipc_router().create_channel(8);
        let retrieved = kernel.ipc_router().get_channel(id).unwrap();
        assert_eq!(chan.len(), retrieved.len());
    }

    #[test]
    fn current_task_thread_local() {
        let id = TaskId::new();
        Kernel::set_current_task(id);
        assert_eq!(Kernel::current_task(), Some(id));
    }
}

