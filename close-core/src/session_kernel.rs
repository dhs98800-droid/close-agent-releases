//! T1-4 (stage 1): the parallel-session kernel.
//!
//! Tracks which sessions are currently running and gives each an independent
//! cancellation token, so N **different** sessions can run concurrently while
//! messages to the **same** session serialize (steer), which is the existing
//! UX contract.
//!
//! This is the reusable core shared by the CLI and (later) the GUI worker.
//!
//! **Invariant I2 note:** the GUI must not simply flip its global `busy` to
//! per-session concurrency, because `close_core::journal::commit_others` prunes
//! *every* other task's journal/trash whenever a task starts. Running two
//! sessions at once with that call would delete an in-flight session's rollback
//! data. See `docs/adr/0004-parallel-sessions.md` for the gated design; this
//! kernel is deliberately independent of that call so callers can adopt it
//! safely.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// The per-session tokens of ONE kernel.
struct Inner {
    sessions: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

/// Every live kernel, weakly.
///
/// v3.0.6 (P2): `begin` used to write the session into TWO structures (this
/// map and a separate process-global set), so the two could disagree -- and a
/// kernel that was dropped without `end` left its id in the global set FOREVER,
/// which is the "snapshot permanently over-reports" half of the bug.
///
/// There is no second copy any more: the running view is DERIVED from the live
/// kernels, so it cannot drift from them and a dropped kernel stops being
/// counted the moment it goes.
fn kernels() -> &'static Mutex<Vec<Weak<Inner>>> {
    static K: std::sync::OnceLock<Mutex<Vec<Weak<Inner>>>> = std::sync::OnceLock::new();
    K.get_or_init(|| Mutex::new(Vec::new()))
}

/// Per-session running/cancel state. A session is "running" iff a token is
/// present. Cancellation is per-session (never global).
pub struct SessionKernel {
    inner: Arc<Inner>,
}

impl Default for SessionKernel {
    fn default() -> Self {
        Self::new()
    }
}

/// Snapshot of every currently-running session id (sorted).
pub fn running_snapshot() -> Vec<String> {
    let live: Vec<Arc<Inner>> = {
        let mut list = kernels().lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|weak| weak.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    };
    let mut v: Vec<String> = Vec::new();
    for kernel in live {
        let map = kernel.sessions.lock().unwrap_or_else(|e| e.into_inner());
        v.extend(map.keys().cloned());
    }
    v.sort();
    v.dedup();
    v
}

impl SessionKernel {
    pub fn new() -> Self {
        let inner = Arc::new(Inner {
            sessions: Mutex::new(HashMap::new()),
        });
        {
            let mut list = kernels().lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|weak| weak.strong_count() > 0);
            list.push(Arc::downgrade(&inner));
        }
        Self { inner }
    }

    /// Poison-tolerant lock: a panic in another thread must not cascade here.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Start `session`. Returns its cancel token, or `None` if it is already
    /// running (the caller should steer/queue instead).
    ///
    /// ONE critical section updates the token map and the running view together.
    pub fn begin(&self, session: &str) -> Option<Arc<AtomicBool>> {
        let mut sessions = self.lock();
        if sessions.contains_key(session) {
            return None;
        }
        let token = Arc::new(AtomicBool::new(false));
        sessions.insert(session.to_string(), token.clone());
        Some(token)
    }

    /// Mark `session` finished and drop its cancel token (bounded state).
    pub fn end(&self, session: &str) {
        self.lock().remove(session);
    }

    /// Request cancellation of exactly one session. `false` if it was not running.
    pub fn cancel(&self, session: &str) -> bool {
        match self.lock().get(session) {
            Some(t) => {
                t.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    pub fn is_running(&self, session: &str) -> bool {
        self.lock().contains_key(session)
    }

    pub fn running_count(&self) -> usize {
        self.lock().len()
    }

    pub fn running_sessions(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lock().keys().cloned().collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};


    /// v3.0.6 (P2): the running view is DERIVED from the live kernels, so a
    /// kernel that is dropped without `end` stops being counted instead of
    /// leaving its id in a separate copy for the rest of the process.
    #[test]
    fn the_running_view_follows_the_kernels_it_derives_from() {
        let id = format!("snap-{}", std::process::id());
        {
            let k = SessionKernel::new();
            k.begin(&id).expect("begin");
            assert!(
                running_snapshot().contains(&id),
                "a running session must appear in the snapshot"
            );
            k.end(&id);
            assert!(
                !running_snapshot().contains(&id),
                "an ended session must leave the snapshot"
            );
        }
        // And a leak is not permanent: a dropped kernel takes its ids with it.
        let leaked = format!("leak-{}", std::process::id());
        {
            let k = SessionKernel::new();
            k.begin(&leaked).expect("begin");
            assert!(running_snapshot().contains(&leaked));
        }
        assert!(
            !running_snapshot().contains(&leaked),
            "a kernel that was dropped must not keep reporting its sessions"
        );
    }
    #[test]
    fn different_sessions_run_concurrently_same_session_serializes() {
        let k = SessionKernel::new();
        let a = k.begin("A").expect("A starts");
        let b = k.begin("B").expect("B starts concurrently");
        assert_eq!(k.running_count(), 2, "two different sessions run at once");
        assert!(k.begin("A").is_none(), "same session must serialize (steer)");
        assert!(!a.load(Ordering::Relaxed) && !b.load(Ordering::Relaxed));
    }

    #[test]
    fn cancel_is_per_session() {
        let k = SessionKernel::new();
        k.begin("A");
        let b = k.begin("B").unwrap();
        assert!(k.cancel("A"), "A is running");
        assert!(!b.load(Ordering::Relaxed), "cancelling A must not touch B");
        assert!(!k.cancel("Z"), "unknown session is a no-op");
    }

    #[test]
    fn end_releases_state_and_allows_restart() {
        let k = SessionKernel::new();
        k.begin("A");
        k.end("A");
        assert_eq!(k.running_count(), 0, "no leak after end");
        assert!(!k.cancel("A"), "token dropped after end");
        assert!(k.begin("A").is_some(), "can restart a finished session");
    }

    #[test]
    fn concurrent_threads_are_isolated() {
        let k = Arc::new(SessionKernel::new());
        let start = Instant::now();
        let mut handles = Vec::new();
        for name in ["s1", "s2", "s3"] {
            let k = k.clone();
            handles.push(std::thread::spawn(move || {
                let _tok = k.begin(name).expect("starts");
                std::thread::sleep(Duration::from_millis(300));
                k.end(name);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_millis(800), "3 sessions ran concurrently: {elapsed:?}");
        assert_eq!(k.running_count(), 0, "all slots released");
    }
}
