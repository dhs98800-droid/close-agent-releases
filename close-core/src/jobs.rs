//! Core background-job registry (the reference ctx.jobs seam).
//!
//! Terminal background sends and PTC background work need a kind-agnostic job
//! controller that survives the tool call that started it. The GUI's durable
//! bg_* jobs live in close-gui (SQLite); this module is the process-local
//! registry those hosts can share and the owner of the three model-facing
//! job_* tools, so CLI and GUI expose the same controller.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Status of one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Completed,
    Failed,
    Killed,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
            JobStatus::Killed => "killed",
        }
    }
    pub fn is_running(&self) -> bool {
        matches!(self, JobStatus::Running)
    }
}

/// Live state of one job.
pub struct Job {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub owner: String,
    pub started_at: Instant,
    status: Mutex<JobStatus>,
    detail: Mutex<String>,
    output: Mutex<Vec<u8>>,
    /// Optional cancellation hook (terminal send -> SIGINT).
    cancel: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    cancelled: AtomicBool,
    done_cv: std::sync::Condvar,
    done_mutex: Mutex<bool>,
}

impl Job {
    pub fn status(&self) -> JobStatus {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn detail(&self) -> String {
        self.detail.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn output_len(&self) -> usize {
        self.output.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub fn snapshot_output(&self, offset: usize, max_bytes: usize) -> (String, usize, bool) {
        let buf = self.output.lock().unwrap_or_else(|e| e.into_inner());
        let total = buf.len();
        if offset >= total {
            return (String::new(), total, false);
        }
        let mut end = (offset + max_bytes).min(total);
        while end < total && (buf[end] & 0xC0) == 0x80 {
            end += 1;
        }
        let slice = &buf[offset..end];
        let text = String::from_utf8_lossy(slice).into_owned();
        let truncated = end < total;
        (text, end, truncated)
    }
    pub fn append_output(&self, text: &str) {
        let mut buf = self.output.lock().unwrap_or_else(|e| e.into_inner());
        buf.extend_from_slice(text.as_bytes());
    }
    pub fn finish(&self, status: JobStatus, detail: impl Into<String>) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
        *self.detail.lock().unwrap_or_else(|e| e.into_inner()) = detail.into();
        let mut done = self.done_mutex.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        self.done_cv.notify_all();
    }
    pub fn wait_done(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut done = self.done_mutex.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (g, _) = self
                .done_cv
                .wait_timeout(done, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            done = g;
        }
        true
    }
    pub fn set_cancel(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let hook = self.cancel.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(f) = hook {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f()));
        }
        if self.status().is_running() {
            self.finish(JobStatus::Killed, "cancelled");
        }
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

fn registry() -> &'static Mutex<HashMap<String, Arc<Job>>> {
    static REG: OnceLock<Mutex<HashMap<String, Arc<Job>>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Start one background job. The closure receives the job handle so it can
/// append output and settle its status.
pub fn start_job(
    kind: &str,
    label: &str,
    owner: &str,
    run: impl FnOnce(Arc<Job>) + Send + 'static,
) -> String {
    start_job_with_cancel(kind, label, owner, None, run)
}

/// Like start_job, but installs the cancellation hook BEFORE the job thread is
/// spawned so an immediate job_kill cannot race the hook installation.
pub fn start_job_with_cancel(
    kind: &str,
    label: &str,
    owner: &str,
    cancel_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    run: impl FnOnce(Arc<Job>) + Send + 'static,
) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let id = format!("job-{n}");
    let job = Arc::new(Job {
        id: id.clone(),
        kind: kind.to_string(),
        label: label.to_string(),
        owner: owner.to_string(),
        started_at: Instant::now(),
        status: Mutex::new(JobStatus::Running),
        detail: Mutex::new(String::new()),
        output: Mutex::new(Vec::new()),
        cancel: Mutex::new(cancel_hook),
        cancelled: AtomicBool::new(false),
        done_cv: std::sync::Condvar::new(),
        done_mutex: Mutex::new(false),
    });
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), job.clone());
    let job_for_thread = job.clone();
    let spawn = std::thread::Builder::new()
        .name(format!("close-job-{id}"))
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(job_for_thread.clone());
            }));
            if result.is_err() {
                job_for_thread.finish(JobStatus::Failed, "job panicked");
            } else if job_for_thread.status().is_running() {
                job_for_thread.finish(JobStatus::Completed, "");
            }
        });
    if let Err(e) = spawn {
        tracing::warn!(job = %id, error = %e, "failed to spawn job thread");
        job.finish(JobStatus::Failed, format!("spawn failed: {e}"));
    }
    id
}

/// Look up a job by id.
pub fn get(id: &str) -> Option<Arc<Job>> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .cloned()
}

/// Read one page of job output starting at byte offset.
pub struct JobOutput {
    pub job_id: String,
    pub kind: String,
    pub status: String,
    pub detail: String,
    pub output: String,
    pub next_offset: usize,
    pub total_bytes: usize,
    pub running: bool,
}

pub fn job_output(id: &str, offset: usize, max_bytes: usize, wait: bool, timeout_ms: u64) -> Result<JobOutput, String> {
    let job = get(id).ok_or_else(|| format!("unknown job id \"{id}\""))?;
    if wait {
        let timeout = Duration::from_millis(timeout_ms.clamp(1, 30_000));
        job.wait_done(timeout);
    }
    let (output, next, _truncated) = job.snapshot_output(offset, max_bytes.max(1024));
    let status = job.status();
    Ok(JobOutput {
        job_id: job.id.clone(),
        kind: job.kind.clone(),
        status: status.as_str().to_string(),
        detail: job.detail(),
        output,
        next_offset: next,
        total_bytes: job.output_len(),
        running: status.is_running(),
    })
}

/// Cancel one job.
pub fn job_kill(id: &str, _reason: Option<&str>) -> Result<Arc<Job>, String> {
    let job = get(id).ok_or_else(|| format!("unknown job id \"{id}\""))?;
    job.cancel();
    Ok(job)
}

/// List jobs owned by one owner (or all when owner is None), newest first.
pub fn job_list(owner: Option<&str>) -> Vec<Arc<Job>> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let mut jobs: Vec<Arc<Job>> = reg
        .values()
        .filter(|j| owner.map(|o| j.owner == o).unwrap_or(true))
        .cloned()
        .collect();
    jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    jobs
}

/// Clear all jobs (test isolation).
pub fn clear_for_tests() {
    registry().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_streams_output_and_settles() {
        clear_for_tests();
        let id = start_job("test", "demo", "owner-a", |job| {
            job.append_output("hello ");
            job.append_output("world");
            job.finish(JobStatus::Completed, "done");
        });
        let out = job_output(&id, 0, 4096, true, 2000).expect("job output");
        assert_eq!(out.status, "completed");
        assert_eq!(out.detail, "done");
        assert_eq!(out.output, "hello world");
        assert_eq!(out.next_offset, 11);
        assert!(!out.running);
        let empty = job_output(&id, 11, 4096, false, 0).expect("tail");
        assert_eq!(empty.output, "");
        // Owner scoping.
        assert_eq!(job_list(Some("owner-a")).len(), 1);
        assert_eq!(job_list(Some("owner-b")).len(), 0);
    }

    #[test]
    fn cancel_invokes_hook_and_marks_killed() {
        clear_for_tests();
        let hit = Arc::new(AtomicBool::new(false));
        let hit2 = hit.clone();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let id = start_job("test", "cancel", "owner-a", move |job| {
            job.set_cancel(Arc::new(move || {
                hit2.store(true, Ordering::SeqCst);
            }));
            let _ = rx.recv_timeout(Duration::from_secs(2));
        });
        // Give the thread a moment to install its hook.
        for _ in 0..50 {
            if get(&id).map(|j| j.output_len()).unwrap_or(0) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        job_kill(&id, Some("test")).expect("kill");
        assert!(hit.load(Ordering::SeqCst), "cancel hook must run");
        let out = job_output(&id, 0, 1024, false, 0).expect("status");
        assert_eq!(out.status, "killed");
        let _ = tx.send(());
    }
}
