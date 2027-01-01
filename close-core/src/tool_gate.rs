//! v3.0 R9-H3-4: ONE ceiling on how many tools run at the same time.
//!
//! ## The defect this closes
//!
//! The loop already runs read-only tools in a scoped thread block, and a model
//! that asks for twenty of them got twenty OS threads and twenty child shells
//! at once. Nothing in the process counted them: `tool_concurrency` appeared
//! zero times in the code. On a laptop that is a fan at full speed and a UI
//! that cannot answer; on a spinning disk it is a timeout storm.
//!
//! ## The contract
//!
//! * At most `limit` tools RUN at once. A tool that arrives while the ceiling
//!   is reached WAITS — waiting is not failing.
//! * How many may wait is bounded too (`queue_limit`). Past that the call is
//!   refused immediately with a reason, because an unbounded wait queue is just
//!   a slower way to be out of memory.
//! * A wait that outlives `wait` is refused with "[queue timeout]". The reason travels
//!   back as the tool's own result, so the model and the transcript both see it.
//!
//! ## Why a permit, not a semaphore crate
//!
//! `std` is enough: one mutex, one condvar, two counters. The gate is a value
//! (`ToolGate`) so a test can build its own instead of fighting the process-wide
//! one — a global ceiling that cannot be replaced is a global ceiling that
//! cannot be tested.
//!
//! ## What this deliberately does NOT do
//!
//! It does not kill a tool that is already running when the ceiling drops, and
//! it does not pre-empt: a permit is held for the whole call. The point is to
//! stop the pile-up at the door, not to abort work in flight.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Tools allowed to run at once when nothing says otherwise.
///
/// Eight is above any legitimate parallel read a model asks for in one round
/// and far below the twenty-plus a runaway turn used to start.
pub const DEFAULT_LIMIT: usize = 8;

/// How many calls may wait for a permit before the gate refuses new ones.
pub const DEFAULT_QUEUE_LIMIT: usize = 64;

/// How long one call may wait for a permit before it is refused.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(120);

/// The three numbers that describe the ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateLimits {
    /// Tools running at once. `0` disables the gate entirely.
    pub limit: usize,
    /// Calls allowed to wait. `0` means "no waiting": a call that cannot run
    /// immediately is refused (useful to prove the refusal path).
    pub queue_limit: usize,
    /// Longest a call may wait for a permit.
    pub wait: Duration,
}

impl Default for GateLimits {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LIMIT,
            queue_limit: DEFAULT_QUEUE_LIMIT,
            wait: DEFAULT_WAIT,
        }
    }
}

impl GateLimits {
    /// Build limits from the three configured numbers, clamping the dangerous
    /// ends: a queue of zero is legal (refuse instead of wait), a wait of zero
    /// is legal (poll once), but nothing may be unbounded.
    pub fn new(limit: usize, queue_limit: usize, wait: Duration) -> Self {
        Self {
            limit,
            queue_limit,
            wait: Duration::from_millis(wait.as_millis().min(3_600_000) as u64),
        }
    }
}

/// Why a call could not be admitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The wait queue itself is full.
    QueueFull { waiting: usize, queue_limit: usize },
    /// The call waited out its budget.
    Timeout { waited_ms: u64, limit: usize },
}

impl Refusal {
    /// The sentence the model and the transcript see.
    ///
    /// It starts with the bracketed reason so a reader (and a test) can tell a
    /// queue refusal from a tool's own failure without parsing prose.
    pub fn message(&self) -> String {
        match self {
            Refusal::QueueFull {
                waiting,
                queue_limit,
            } => format!(
                "[queue full] The tool concurrency limit is full and so is the wait queue \
                 (waiting {waiting}, limit {queue_limit}). This call was not executed; send fewer \
                 concurrent tool calls, or retry later."
            ),
            Refusal::Timeout { waited_ms, limit } => format!(
                "[queue timeout] The tool concurrency limit is {limit}; this call waited {} ms \
                 without a slot and gave up. Completed steps are kept; send fewer concurrent \
                 tool calls and retry.",
                waited_ms
            ),
        }
    }

    /// Whether this is the "waited too long" case (as opposed to a full queue).
    pub fn is_timeout(&self) -> bool {
        matches!(self, Refusal::Timeout { .. })
    }
}

#[derive(Debug, Default)]
struct Inner {
    active: usize,
    waiting: usize,
    peak: usize,
}

/// The gate itself: a ceiling plus a bounded, timed wait queue.
#[derive(Debug)]
pub struct ToolGate {
    limits: Mutex<GateLimits>,
    inner: Mutex<Inner>,
    cv: Condvar,
    /// Set once so a second `configure` call cannot silently move the ceiling
    /// under a running turn; the first configuration of the process wins.
    frozen: AtomicBool,
}

impl Default for ToolGate {
    fn default() -> Self {
        Self::new(GateLimits::default())
    }
}

impl ToolGate {
    pub fn new(limits: GateLimits) -> Self {
        Self {
            limits: Mutex::new(limits),
            inner: Mutex::new(Inner::default()),
            cv: Condvar::new(),
            frozen: AtomicBool::new(false),
        }
    }

    /// Replace the limits — once. A later call is ignored (returns false) and
    /// the caller can say so in a log line; two turns disagreeing about the
    /// ceiling must not produce two different ceilings.
    pub fn configure(&self, limits: GateLimits) -> bool {
        if self.frozen.swap(true, Ordering::SeqCst) {
            return false;
        }
        *self.limits.lock().unwrap_or_else(|e| e.into_inner()) = limits;
        true
    }

    pub fn limits(&self) -> GateLimits {
        *self.limits.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tools running right now. Read by tests and by the peak accounting.
    pub fn active(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).active
    }

    /// The largest number of tools seen running at once since this gate was
    /// built. The number a concurrency test asserts on.
    pub fn peak(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).peak
    }

    /// Wait for a permit.
    ///
    /// `wait` overrides the configured budget for this call (the loop passes
    /// the configured one; a test passes a short one to prove the timeout path).
    pub fn acquire(&self, wait: Option<Duration>) -> Result<Permit<'_>, Refusal> {
        let limits = self.limits();
        if limits.limit == 0 {
            // Disabled: one permit that charges nothing, so the call site needs
            // no branch of its own.
            return Ok(Permit {
                gate: None,
                held: false,
            });
        }
        let wait = wait.unwrap_or(limits.wait);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.active < limits.limit {
            inner.active += 1;
            inner.peak = inner.peak.max(inner.active);
            return Ok(Permit {
                gate: Some(self),
                held: true,
            });
        }
        if inner.waiting >= limits.queue_limit {
            return Err(Refusal::QueueFull {
                waiting: inner.waiting,
                queue_limit: limits.queue_limit,
            });
        }
        inner.waiting += 1;
        let started = Instant::now();
        loop {
            if inner.active < limits.limit {
                inner.active += 1;
                inner.waiting -= 1;
                inner.peak = inner.peak.max(inner.active);
                return Ok(Permit {
                    gate: Some(self),
                    held: true,
                });
            }
            let elapsed = started.elapsed();
            if elapsed >= wait {
                inner.waiting -= 1;
                return Err(Refusal::Timeout {
                    waited_ms: elapsed.as_millis() as u64,
                    limit: limits.limit,
                });
            }
            let (guard, timeout) = self
                .cv
                .wait_timeout(inner, wait - elapsed)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
            if timeout.timed_out() && inner.active >= limits.limit {
                // Report the budget we were asked for, not the fragmented
                // remainder of the last wait: the caller configured this.
                inner.waiting -= 1;
                let waited_ms = started.elapsed().as_millis() as u64;
                return Err(Refusal::Timeout {
                    waited_ms,
                    limit: limits.limit,
                });
            }
        }
    }
}

/// Held for the duration of one tool call; dropping it lets the next waiter in.
#[derive(Debug)]
pub struct Permit<'a> {
    gate: Option<&'a ToolGate>,
    held: bool,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.held {
            return;
        }
        let Some(gate) = self.gate else {
            return;
        };
        {
            let mut inner = gate.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.active = inner.active.saturating_sub(1);
        }
        gate.cv.notify_one();
    }
}

static GLOBAL: OnceLock<ToolGate> = OnceLock::new();

/// The process-wide gate. Configured once from `config.toml`; a caller that
/// never configures it gets the documented defaults.
pub fn global() -> &'static ToolGate {
    GLOBAL.get_or_init(ToolGate::default)
}

/// Configure the process-wide gate from the user's settings. First call wins.
pub fn configure_global(limits: GateLimits) -> bool {
    global().configure(limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn gate(limit: usize, queue: usize, wait_ms: u64) -> Arc<ToolGate> {
        Arc::new(ToolGate::new(GateLimits::new(
            limit,
            queue,
            Duration::from_millis(wait_ms),
        )))
    }

    #[test]
    fn twenty_callers_never_exceed_the_ceiling() {
        let gate = gate(4, 64, 5_000);
        let peak_seen = Arc::new(AtomicUsize::new(0));
        let running = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..20 {
            let gate = gate.clone();
            let peak_seen = peak_seen.clone();
            let running = running.clone();
            handles.push(std::thread::spawn(move || {
                let _permit = gate.acquire(None).expect("admitted");
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak_seen.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(40));
                running.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        println!(
            "[R9-H3-4] 20 callers, ceiling 4: peak={} gate.peak={}",
            peak_seen.load(Ordering::SeqCst),
            gate.peak()
        );
        assert!(
            peak_seen.load(Ordering::SeqCst) <= 4,
            "20 callers, ceiling 4: peak was {}",
            peak_seen.load(Ordering::SeqCst)
        );
        assert_eq!(gate.active(), 0, "every permit must be returned");
    }

    #[test]
    fn a_caller_that_waits_out_its_budget_is_refused_with_a_reason() {
        let gate = gate(1, 8, 50);
        let _held = gate.acquire(None).expect("first caller runs");
        let err = gate.acquire(Some(Duration::from_millis(60))).unwrap_err();
        assert!(err.is_timeout(), "expected a timeout, got {err:?}");
        let msg = err.message();
        assert!(msg.starts_with("[queue timeout]"), "{msg}");
        drop(_held);
        // The ceiling is free again: the next caller is admitted.
        let _again = gate.acquire(Some(Duration::from_millis(10))).expect("admitted");
    }

    #[test]
    fn a_full_queue_is_refused_immediately_instead_of_growing() {
        let gate = gate(1, 0, 10_000);
        let _held = gate.acquire(None).expect("first caller runs");
        let err = gate.acquire(None).unwrap_err();
        assert_eq!(
            err,
            Refusal::QueueFull {
                waiting: 0,
                queue_limit: 0
            }
        );
        assert!(err.message().starts_with("[queue full]"), "{}", err.message());
    }

    #[test]
    fn a_zero_ceiling_disables_the_gate() {
        let gate = gate(0, 0, 0);
        let mut permits = Vec::new();
        for _ in 0..50 {
            permits.push(gate.acquire(Some(Duration::from_millis(1))).expect("disabled"));
        }
        assert_eq!(gate.active(), 0, "a disabled gate charges nothing");
    }

    #[test]
    fn the_ceiling_is_configured_once() {
        let gate = ToolGate::default();
        assert!(gate.configure(GateLimits::new(3, 4, Duration::from_secs(1))));
        assert!(
            !gate.configure(GateLimits::new(99, 99, Duration::from_secs(1))),
            "a second configure must be ignored"
        );
        assert_eq!(gate.limits().limit, 3);
    }

    #[test]
    fn the_peak_records_the_ceiling_it_reached() {
        let gate = gate(2, 8, 2_000);
        let mut handles = Vec::new();
        for _ in 0..6 {
            let gate = gate.clone();
            handles.push(std::thread::spawn(move || {
                let _p = gate.acquire(None).unwrap();
                std::thread::sleep(Duration::from_millis(30));
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(gate.peak() <= 2, "peak was {}", gate.peak());
        assert!(gate.peak() >= 2, "a ceiling of 2 must be reached: {}", gate.peak());
    }
}
