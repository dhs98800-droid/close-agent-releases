//! v3.0.3 (F2/F5.2) — the turn wall clock, enforced from OUTSIDE the step loop.
//!
//! ## The hole this closes
//!
//! R9-H3-3 put a ceiling on the turn, but the ceiling was only READ between
//! steps ("may I start the next one?"). One run_shell asking for `sleep 600`
//! therefore ran for ten minutes inside a single step and the turn never
//! stopped — the switch was real, the effect was not. F1 makes that switch
//! user-visible, so the ceiling has to actually reach the running call.
//!
//! ## The contract
//!
//! * A clock thread starts with the turn and dies with it (Drop).
//! * At the deadline it does THREE things, in this order:
//!     1. marks itself expired, so the loop's next checkpoint reports
//!        `failed / timeout` (NOT `cancelled`: the user did not press Stop);
//!     2. requests cancellation for THIS task only
//!        (`process_registry::request_cancel_task`), which is what every
//!        long-running tool polls;
//!     3. kills the child processes registered under this task, so a tool that
//!        ignores the flag still cannot outlive the turn.
//!   A turn with an empty task id falls back to the process-global flag: there
//!   is no session to scope to, and the loop resets the flag at its next start.
//! * `max_turn_secs = 0` means "no deadline" — the clock keeps running for the
//!   heartbeat only, which is then the only evidence that the turn is alive.
//! * Every `heartbeat_secs` (10 minutes in the app) while the turn runs, one
//!   `turn_heartbeat` event is published with the elapsed seconds, the step
//!   count and the tool currently running. It is emitted from THIS thread, so
//!   it also arrives while a tool is blocked — a heartbeat that only fires
//!   between steps cannot tell a busy turn from a hung one.
//!
//! The thread samples every TICK and never touches the loop's state directly:
//! steps and the current tool are atomics the loop writes.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the clock thread looks at the wall clock.
pub const TICK: Duration = Duration::from_millis(200);
/// The app's heartbeat interval (F5.2).
pub const DEFAULT_HEARTBEAT_SECS: u64 = 10 * 60;

/// What the clock needs from the turn it watches.
pub struct ClockInput {
    /// The task this turn runs as. Empty = no per-task scope (tests, some CLI).
    pub task_id: String,
    /// `[tools] max_turn_secs`; 0 = no deadline.
    pub max_secs: u64,
    /// Heartbeat period; 0 = no heartbeat events.
    pub heartbeat_secs: u64,
    /// Where the `turn_heartbeat` JSON goes (the loop's event sink).
    pub sink: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

impl Default for ClockInput {
    fn default() -> Self {
        Self {
            task_id: String::new(),
            max_secs: 0,
            heartbeat_secs: DEFAULT_HEARTBEAT_SECS,
            sink: None,
        }
    }
}

struct Shared {
    stop: AtomicBool,
    expired: AtomicBool,
    steps: AtomicUsize,
    elapsed_secs: AtomicU64,
    tool: Mutex<String>,
    max_secs: u64,
    heartbeat_secs: u64,
    started: Instant,
    sink: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    task_id: String,
}

/// One turn's clock. Dropping it stops the thread.
pub struct TurnClock {
    shared: Arc<Shared>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Drop for TurnClock {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Do not join: a tick is at most TICK long, and blocking a turn's exit
        // on it would add latency to every single turn. The thread holds only
        // the Arc and exits on its own within one tick.
        self.join.take();
    }
}

impl TurnClock {
    /// Start the clock. Always starts a thread: with `max_secs = 0` it still
    /// carries the heartbeat, which is the point of that mode.
    pub fn start(input: ClockInput) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            steps: AtomicUsize::new(0),
            elapsed_secs: AtomicU64::new(0),
            tool: Mutex::new(String::new()),
            max_secs: input.max_secs,
            heartbeat_secs: input.heartbeat_secs,
            started: Instant::now(),
            sink: input.sink,
            task_id: input.task_id,
        });
        let thread_shared = shared.clone();
        // v3.0.6 (P2): a failed spawn was swallowed by `.ok()`, so the turn ran
        // with no wall clock and no heartbeat and nothing said so. The deadline
        // itself no longer depends on the thread (see `expired`), but the
        // heartbeat does, and an error here is the only way anyone learns.
        let join = match std::thread::Builder::new()
            .name("turn-clock".to_string())
            .spawn(move || run_clock(thread_shared))
        {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "turn clock thread could not start: no heartbeat for this turn (the deadline is still enforced when it is read)"
                );
                None
            }
        };
        Self { shared, join }
    }

    /// Has the deadline passed? Once true it stays true for the turn.
    ///
    /// v3.0.6 (P2): the flag is set by the watchdog thread, so a spawn failure
    /// used to mean the turn NEVER expired. The deadline is derived from the
    /// clock, so it is evaluated here as well; the thread only makes it visible
    /// without anyone asking.
    pub fn expired(&self) -> bool {
        if self.shared.expired.load(Ordering::Relaxed) {
            return true;
        }
        let max = self.shared.max_secs;
        max > 0 && self.shared.started.elapsed().as_secs() >= max
    }

    /// Seconds since the turn started (the value the heartbeat reports).
    pub fn elapsed_secs(&self) -> u64 {
        self.shared.started.elapsed().as_secs()
    }

    /// The loop's step counter, published for the heartbeat.
    pub fn set_steps(&self, steps: usize) {
        self.shared.steps.store(steps, Ordering::Relaxed);
    }

    /// The tool currently running (empty when the model is thinking).
    pub fn set_tool(&self, name: &str) {
        if let Ok(mut t) = self.shared.tool.lock() {
            t.clear();
            t.push_str(name);
        }
    }

    pub fn clear_tool(&self) {
        if let Ok(mut t) = self.shared.tool.lock() {
            t.clear();
        }
    }

    /// The readable cause the loop reports as `failed / timeout`.
    ///
    /// Written in the same voice as the pre-3.0.3 message (tests and the UI key
    /// on "wall clock"), but it names the limit in the unit the settings page uses.
    pub fn timeout_cause(&self, steps: usize) -> String {
        let secs = self.shared.max_secs;
        format!(
            "This turn reached its wall-clock limit {limit} (max_turn_secs = {secs} s); stopped, and the cancel signal was delivered to running tools. \
             The {steps} completed step(s) stay in history; send \"continue\" to keep going.",
            limit = human_duration(secs),
        )
    }
}

/// `30 minutes` / `90 seconds` - the settings page speaks minutes, the log speaks seconds.
pub fn human_duration(secs: u64) -> String {
    if secs >= 60 && secs % 60 == 0 {
        format!("{} min", secs / 60)
    } else if secs >= 60 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{secs} s")
    }
}

fn run_clock(shared: Arc<Shared>) {
    // The first heartbeat is one full period after the start, not at t=0.
    let mut next_heartbeat = if shared.heartbeat_secs == 0 {
        u64::MAX
    } else {
        shared.heartbeat_secs
    };
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let elapsed = shared.started.elapsed();
        let secs = elapsed.as_secs();
        shared.elapsed_secs.store(secs, Ordering::Relaxed);

        // 1/2/3: deadline → expire, cancel THIS task, kill its children.
        if shared.max_secs > 0
            && !shared.expired.load(Ordering::Relaxed)
            && secs >= shared.max_secs
        {
            shared.expired.store(true, Ordering::Relaxed);
            if shared.task_id.is_empty() {
                // No task identity to scope to (tests, an anonymous CLI turn).
                // The loop's timeout checkpoint outranks this cancellation, and
                // a top-level turn resets the global flag when it starts.
                crate::process_registry::request_cancel();
            } else {
                crate::process_registry::request_cancel_task(&shared.task_id);
            }
            crate::process_registry::kill_processes_for_task(&shared.task_id);
            tracing::warn!(
                max_turn_secs = shared.max_secs,
                elapsed_secs = secs,
                task = %shared.task_id,
                "turn deadline reached: cancellation delivered to the running tool"
            );
            return;
        }

        if secs >= next_heartbeat {
            next_heartbeat = secs.saturating_add(shared.heartbeat_secs.max(1));
            let steps = shared.steps.load(Ordering::Relaxed);
            let tool = shared
                .tool
                .lock()
                .map(|t| t.clone())
                .unwrap_or_default();
            // Log first: a sink that is gone (closed SSE) must not silence the
            // file that a post-mortem reads.
            tracing::info!(
                target: "turn_heartbeat",
                elapsed_secs = secs,
                steps,
                tool = %tool,
                max_turn_secs = shared.max_secs,
                "turn_heartbeat"
            );
            if let Some(sink) = &shared.sink {
                let tool_json = serde_json::to_string(&tool).unwrap_or_else(|_| "\"\"".to_string());
                sink(&format!(
                    "{{\"type\":\"turn_heartbeat\",\"elapsed_secs\":{secs},\"steps\":{steps},\"tool\":{tool_json}}}"
                ));
            }
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// v3.0.3 F2: the deadline fires from the clock thread and delivers a
    /// cancellation the tools can see — the whole point of the watchdog.
    #[test]
    fn the_deadline_expires_and_cancels_the_task() {
        let _guard = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        crate::process_registry::clear_cancel_task("clock-task");
        let clock = TurnClock::start(ClockInput {
            task_id: "clock-task".to_string(),
            max_secs: 1,
            heartbeat_secs: 0,
            sink: None,
        });
        std::thread::sleep(Duration::from_millis(1_400));
        assert!(clock.expired(), "the clock must report expiry");
        assert!(
            !crate::process_registry::is_cancel_requested(),
            "a per-task turn timeout must not flip the process-global Stop flag"
        );
        crate::journal::set_current_task("clock-task");
        assert!(
            crate::process_registry::is_cancel_requested_here(),
            "the running tool must observe the timeout"
        );
        crate::journal::set_current_task("");
        crate::process_registry::clear_cancel_task("clock-task");
        let cause = clock.timeout_cause(2);
        assert!(cause.contains("wall-clock"), "cause must name the clock: {cause}");
        assert!(cause.contains("1 s"), "cause must carry the limit: {cause}");
    }


    /// v3.0.6 (P2): the deadline used to exist ONLY in the watchdog thread's
    /// flag, so a thread that could not start meant a turn that never expired.
    /// The deadline is derived from the clock, so it holds with no thread.
    #[test]
    fn the_deadline_holds_even_with_no_watchdog_thread() {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            steps: AtomicUsize::new(0),
            elapsed_secs: AtomicU64::new(0),
            tool: Mutex::new(String::new()),
            max_secs: 1,
            heartbeat_secs: 3600,
            started: Instant::now(),
            sink: None,
            task_id: "no-thread".to_string(),
        });
        let clock = TurnClock { shared, join: None };
        assert!(!clock.expired(), "not yet");
        std::thread::sleep(std::time::Duration::from_millis(1_100));
        assert!(
            clock.expired(),
            "the deadline must be enforced on read when no thread is running"
        );
    }
    /// v3.0.3 F5.2: the heartbeat carries elapsed seconds, steps and the tool.
    #[test]
    fn the_heartbeat_carries_elapsed_steps_and_tool() {
        let (tx, rx) = mpsc::channel::<String>();
        let clock = TurnClock::start(ClockInput {
            task_id: "hb-task".to_string(),
            max_secs: 0, // no deadline: the heartbeat is the only liveness signal
            heartbeat_secs: 1,
            sink: Some(Arc::new(move |json: &str| {
                let _ = tx.send(json.to_string());
            })),
        });
        clock.set_steps(7);
        clock.set_tool("run_shell");
        let json = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("one heartbeat within two periods");
        assert!(json.contains(r#""type":"turn_heartbeat""#), "got: {json}");
        assert!(json.contains(r#""steps":7"#), "got: {json}");
        assert!(json.contains(r#""tool":"run_shell""#), "got: {json}");
        assert!(json.contains(r#""elapsed_secs""#), "got: {json}");
        assert!(!clock.expired(), "max_turn_secs = 0 has no deadline");
    }

    #[test]
    fn zero_max_secs_never_expires_and_human_duration_reads_like_the_ui() {
        let clock = TurnClock::start(ClockInput {
            task_id: "no-deadline".into(),
            max_secs: 0,
            heartbeat_secs: 0,
            sink: None,
        });
        std::thread::sleep(Duration::from_millis(250));
        assert!(!clock.expired());
        assert_eq!(human_duration(1800), "30 min");
        assert_eq!(human_duration(5), "5 s");
        assert_eq!(human_duration(90), "1 min 30 s");
    }
}
