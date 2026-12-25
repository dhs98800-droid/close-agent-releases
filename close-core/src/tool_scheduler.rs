//! Tool batch scheduler: bounded rolling concurrency pool, exclusive barriers,
//! and fail-closed concurrency-safety classification.
//!
//! Mirrors reference's `packages/core/tools/src/batch.ts` and the
//! classification half of `pipeline.ts`:
//!
//! * **Classification** — a call is parallel only when its tool declares the
//!   call concurrency-safe (and, for argument-dependent tools such as
//!   `browser`, only for the safe arguments). Unknown, hidden, undeclared or
//!   default tools are **exclusive** (fail-closed).
//! * **Barriers** — exclusive calls form barriers. A parallel group drains
//!   before the exclusive call starts, and calls after it wait until the
//!   barrier finished. Later calls are re-classified before they start, so a
//!   dynamic downgrade creates a barrier without stopping already-started work.
//! * **Rolling pool** — parallel-safe calls run at most `max_parallel` at once.
//!   As soon as one call settles the next call starts (rolling, not wave).
//! * **Model order** — bodies overlap, but start/finish hooks, results and
//!   additional contexts commit in the exact order the model requested.
//! * **Abort** — stops replenishment, drains already-started calls, and
//!   synthesizes `ABORTED_BEFORE_DISPATCH` failures for every skipped call so
//!   replay stays valid (an assistant tool_calls message always gets a result).
//! * **Scheduler failure** — a fatal call outcome drains started calls and
//!   reports the failure with the already-committed partial results.
//!
//! The module is plain std (threads + mpsc): platform-neutral.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use serde_json::Value;

/// Stable failure code for a call that never started because the batch aborted.
pub const TOOL_ABORTED_BEFORE_DISPATCH: &str = "ABORTED_BEFORE_DISPATCH";
/// Stable failure code for a body that panicked.
pub const TOOL_PANICKED: &str = "PANICKED";

/// Concurrency declaration of one call. Only an exact `Parallel` runs in the
/// pool; everything else is `Exclusive` (fail-closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencyClass {
    Parallel,
    Exclusive,
}

/// One call ready to schedule.
#[derive(Debug, Clone)]
pub struct ScheduledCall {
    /// Model-order index of this call in the assistant message.
    pub index: usize,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
}

/// Result of running one call body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOutcome {
    pub ok: bool,
    pub content: String,
    /// Structured failure code (e.g. `ABORTED_BEFORE_DISPATCH`, `PANICKED`).
    pub error_code: Option<String>,
    /// Whether this tool declared the turn concluded.
    pub concludes_turn: bool,
    /// Extra context injected into the next step (model-ordered).
    pub additional_contexts: Vec<String>,
    /// True when the body panicked (handled as a tool crash, not a batch failure).
    pub panicked: bool,
    /// True when this is an internal scheduler failure: stop replenishment,
    /// drain started calls, report `scheduler_failure`.
    pub fatal: bool,
}

impl CallOutcome {
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            ok: true,
            content: content.into(),
            error_code: None,
            concludes_turn: false,
            additional_contexts: Vec::new(),
            panicked: false,
            fatal: false,
        }
    }
    pub fn failure(content: impl Into<String>) -> Self {
        Self {
            ok: false,
            content: content.into(),
            error_code: None,
            concludes_turn: false,
            additional_contexts: Vec::new(),
            panicked: false,
            fatal: false,
        }
    }
    /// The synthetic result recorded for a call skipped by abort.
    pub fn aborted_before_dispatch() -> Self {
        Self {
            ok: false,
            content: "Error: tool call aborted before dispatch".to_string(),
            error_code: Some(TOOL_ABORTED_BEFORE_DISPATCH.to_string()),
            concludes_turn: false,
            additional_contexts: Vec::new(),
            panicked: false,
            fatal: false,
        }
    }
    /// The result recorded for a body that panicked.
    pub fn panicked(tool: &str, detail: &str) -> Self {
        Self {
            ok: false,
            content: format!(
                "Error: the `{tool}` tool crashed (panicked: {detail}). The file system and the \
                 conversation are intact. Retry with different arguments, or use a different tool."
            ),
            error_code: Some(TOOL_PANICKED.to_string()),
            concludes_turn: false,
            additional_contexts: Vec::new(),
            panicked: true,
            fatal: false,
        }
    }
    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.additional_contexts.push(context.into());
        self
    }
    pub fn concluding(mut self) -> Self {
        self.concludes_turn = true;
        self
    }
    pub fn fatal(mut self, content: impl Into<String>) -> Self {
        self.fatal = true;
        self.content = content.into();
        self
    }
}

/// Ordered batch result for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchResult {
    pub index: usize,
    pub call_id: String,
    pub name: String,
    pub outcome: CallOutcome,
}

/// Batch result: every call in model order (including synthetic abort results).
#[derive(Debug, Clone)]
pub struct BatchOutcome {
    pub results: Vec<BatchResult>,
    pub aborted: bool,
    pub concluded: bool,
    pub additional_contexts: Vec<String>,
    pub scheduler_failure: Option<String>,
}

impl BatchOutcome {
    /// Look up one call's outcome by model-order index.
    pub fn result_for(&self, index: usize) -> Option<&CallOutcome> {
        self.results
            .iter()
            .find(|r| r.index == index)
            .map(|r| &r.outcome)
    }
}

/// Errors returned before scheduling starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchError {
    /// `max_parallel` must be a positive integer.
    InvalidMaxParallel(usize),
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMaxParallel(n) => {
                write!(f, "max_parallel_tool_calls must be a positive integer, got {n}")
            }
        }
    }
}

impl std::error::Error for BatchError {}

/// Ordered lifecycle hooks for batch scheduling. `on_start` fires at dispatch
/// (model order of starts); `on_finish` fires at model-order commit.
pub struct BatchHooks<'a> {
    pub on_start: &'a (dyn Fn(&ScheduledCall) + Sync),
    pub on_finish: &'a (dyn Fn(&ScheduledCall, &CallOutcome) + Sync),
}

/// Default max parallel tool calls (mirrors reference `DEFAULT_MAX_PARALLEL_TOOL_CALLS`).
pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 10;

/// Execute one assistant step's tool calls.
///
/// `classify` is consulted for the group mode and again for every later call
/// before it starts (so registry changes / dynamic downgrades create barriers).
/// `body` runs one call; panics are caught and converted to a `PANICKED`
/// failure. `is_aborted` is polled while filling the pool and after commits.
pub fn execute_tool_batch(
    calls: &[ScheduledCall],
    classify: &(dyn Fn(&ScheduledCall) -> ConcurrencyClass + Sync),
    max_parallel: usize,
    is_aborted: &(dyn Fn() -> bool + Sync),
    body: &(dyn Fn(&ScheduledCall) -> CallOutcome + Sync),
    hooks: Option<&BatchHooks<'_>>,
) -> Result<BatchOutcome, BatchError> {
    if max_parallel == 0 {
        return Err(BatchError::InvalidMaxParallel(max_parallel));
    }
    let mut settlement = Settlement::new();
    let total = calls.len();
    let mut next = 0usize;
    let mut concluded = false;
    let mut scheduler_failure: Option<String> = None;

    while next < total {
        let first = &calls[next];
        let mode = classify(first);
        let group_end = if mode == ConcurrencyClass::Parallel { total } else { next + 1 };
        let group = &calls[next..group_end];
        let outcome = run_group(
            group,
            mode,
            classify,
            max_parallel,
            is_aborted,
            body,
            hooks,
            &mut settlement,
        );
        next += outcome.consumed;
        concluded |= outcome.concluded;
        if outcome.fatal {
            scheduler_failure = outcome.fatal_message.clone();
            break;
        }
        if outcome.aborted {
            for call in &calls[next..] {
                settle_skip(call, hooks, &mut settlement);
            }
            return Ok(BatchOutcome {
                results: settlement.results,
                aborted: true,
                concluded,
                additional_contexts: settlement.contexts,
                scheduler_failure: None,
            });
        }
    }

    Ok(BatchOutcome {
        results: settlement.results,
        aborted: false,
        concluded,
        additional_contexts: settlement.contexts,
        scheduler_failure,
    })
}

struct Settlement {
    results: Vec<BatchResult>,
    contexts: Vec<String>,
}

impl Settlement {
    fn new() -> Self {
        Self {
            results: Vec::new(),
            contexts: Vec::new(),
        }
    }
    fn commit(&mut self, call: &ScheduledCall, outcome: CallOutcome) {
        self.contexts.extend(outcome.additional_contexts.iter().cloned());
        self.results.push(BatchResult {
            index: call.index,
            call_id: call.call_id.clone(),
            name: call.name.clone(),
            outcome,
        });
    }
}

fn settle_skip(call: &ScheduledCall, hooks: Option<&BatchHooks<'_>>, settlement: &mut Settlement) {
    if let Some(h) = hooks {
        (h.on_start)(call);
    }
    let outcome = CallOutcome::aborted_before_dispatch();
    if let Some(h) = hooks {
        (h.on_finish)(call, &outcome);
    }
    settlement.commit(call, outcome);
}

struct GroupOutcome {
    consumed: usize,
    aborted: bool,
    concluded: bool,
    fatal: bool,
    fatal_message: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn run_group(
    group: &[ScheduledCall],
    mode: ConcurrencyClass,
    classify: &(dyn Fn(&ScheduledCall) -> ConcurrencyClass + Sync),
    max_parallel: usize,
    is_aborted: &(dyn Fn() -> bool + Sync),
    body: &(dyn Fn(&ScheduledCall) -> CallOutcome + Sync),
    hooks: Option<&BatchHooks<'_>>,
    settlement: &mut Settlement,
) -> GroupOutcome {
    let mut slots: Vec<Option<CallOutcome>> = (0..group.len()).map(|_| None).collect();
    let mut started_slots: Vec<bool> = vec![false; group.len()];
    let mut next_to_start = 0usize;
    let mut started = 0usize;
    let mut committed = 0usize;
    let mut in_flight = 0usize;
    let mut aborted = is_aborted();
    let mut concluded = false;
    let mut fatal = false;
    let mut fatal_message: Option<String> = None;
    let in_flight_counter = AtomicUsize::new(0);

    let commit_ready = |slots: &Vec<Option<CallOutcome>>,
                            committed: &mut usize,
                            concluded: &mut bool,
                            settlement: &mut Settlement| {
        while *committed < group.len() {
            let Some(outcome) = slots[*committed].clone() else {
                break;
            };
            let call = &group[*committed];
            if let Some(h) = hooks {
                (h.on_finish)(call, &outcome);
            }
            *concluded |= outcome.concludes_turn;
            settlement.commit(call, outcome);
            *committed += 1;
        }
    };

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(usize, CallOutcome)>();
        loop {
            // ---- fill pool ----
            while !aborted
                && !fatal
                && next_to_start < group.len()
                && in_flight < max_parallel
            {
                if next_to_start > 0
                    && mode == ConcurrencyClass::Parallel
                    && classify(&group[next_to_start]) != ConcurrencyClass::Parallel
                {
                    // Reclassified exclusive before start: this call becomes
                    // the next barrier, so stop filling the current pool.
                    break;
                }
                let pos = next_to_start;
                next_to_start += 1;
                started += 1;
                started_slots[pos] = true;
                let call = &group[pos];
                if let Some(h) = hooks {
                    (h.on_start)(call);
                }
                in_flight += 1;
                in_flight_counter.fetch_add(1, Ordering::Relaxed);
                let tx = tx.clone();
                let hooks_finish_guard = ();
                let _ = hooks_finish_guard;
                scope.spawn(move || {
                    let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        body(call)
                    })) {
                        Ok(o) => o,
                        Err(payload) => {
                            let detail = panic_detail(&payload);
                            CallOutcome::panicked(&call.name, &detail)
                        }
                    };
                    let _ = tx.send((pos, outcome));
                });
                if is_aborted() {
                    aborted = true;
                }
            }

            if in_flight == 0 {
                break;
            }
            // ---- wait for one settle ----
            match rx.recv() {
                Ok((pos, outcome)) => {
                    in_flight -= 1;
                    in_flight_counter.fetch_sub(1, Ordering::Relaxed);
                    if outcome.fatal && !fatal {
                        fatal = true;
                        fatal_message = Some(outcome.content.clone());
                    }
                    slots[pos] = Some(outcome);
                    commit_ready(&mut slots, &mut committed, &mut concluded, settlement);
                    if is_aborted() {
                        aborted = true;
                    }
                }
                Err(_) => {
                    // All senders dropped: in_flight accounting must not spin.
                    break;
                }
            }
        }
        // Every started dispatch has settled before scope returns; commit any
        // remaining contiguous slots (fatal path still commits started work).
        commit_ready(&mut slots, &mut committed, &mut concluded, settlement);
    });

    if fatal {
        // Fatal stops replenishment; trailing unstarted calls are not skipped
        // synthetically (the owning step records conservative recovery results).
        return GroupOutcome {
            consumed: started,
            aborted: false,
            concluded,
            fatal: true,
            fatal_message,
        };
    }
    if aborted {
        for pos in started..group.len() {
            if !started_slots[pos] {
                settle_skip(&group[pos], hooks, settlement);
            }
        }
        return GroupOutcome {
            consumed: group.len(),
            aborted: true,
            concluded,
            fatal: false,
            fatal_message: None,
        };
    }
    GroupOutcome {
        consumed: started,
        aborted: false,
        concluded,
        fatal: false,
        fatal_message: None,
    }
}

fn panic_detail(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn call(index: usize, name: &str) -> ScheduledCall {
        ScheduledCall {
            index,
            call_id: format!("c{index}"),
            name: name.to_string(),
            arguments: serde_json::json!({}),
        }
    }

    fn by_name(name: &str) -> impl Fn(&ScheduledCall) -> ConcurrencyClass + Sync + '_ {
        let _ = name;
        move |c: &ScheduledCall| {
            if c.name == "read" || c.name == "dyn" {
                ConcurrencyClass::Parallel
            } else {
                ConcurrencyClass::Exclusive
            }
        }
    }

    #[test]
    fn zero_max_parallel_is_rejected_before_work() {
        let calls = vec![call(0, "read")];
        let ran = AtomicUsize::new(0);
        let body = |_c: &ScheduledCall| {
            ran.fetch_add(1, Ordering::Relaxed);
            CallOutcome::success("x")
        };
        let r = execute_tool_batch(&calls, &by_name("read"), 0, &|| false, &body, None);
        assert_eq!(r.unwrap_err(), BatchError::InvalidMaxParallel(0));
        assert_eq!(ran.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn empty_batch_returns_empty_result() {
        let body = |_c: &ScheduledCall| CallOutcome::success("x");
        let out = execute_tool_batch(&[], &by_name("read"), 4, &|| false, &body, None).unwrap();
        assert!(out.results.is_empty());
        assert!(!out.aborted && !out.concluded && out.scheduler_failure.is_none());
    }

    #[test]
    fn rolling_pool_respects_the_cap_and_keeps_model_order_results_and_hooks() {
        let calls: Vec<ScheduledCall> = (0..8).map(|i| call(i, "read")).collect();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let finishes = Arc::new(Mutex::new(Vec::new()));
        let a2 = active.clone();
        let p2 = peak.clone();
        let f2 = finishes.clone();
        let body = move |c: &ScheduledCall| {
            let now = a2.fetch_add(1, Ordering::SeqCst) + 1;
            p2.fetch_max(now, Ordering::SeqCst);
            // Later calls finish sooner, shuffling completion order.
            std::thread::sleep(Duration::from_millis(15 + (7 - c.index) as u64 * 5));
            a2.fetch_sub(1, Ordering::SeqCst);
            f2.lock().unwrap().push(c.index);
            CallOutcome::success(format!("r{}", c.index))
        };
        let starts = Arc::new(Mutex::new(Vec::new()));
        let finishes_order = Arc::new(Mutex::new(Vec::new()));
        let s2 = starts.clone();
        let fo2 = finishes_order.clone();
        let hooks = BatchHooks {
            on_start: &move |c: &ScheduledCall| s2.lock().unwrap().push(c.index),
            on_finish: &move |c: &ScheduledCall, _o: &CallOutcome| {
                fo2.lock().unwrap().push(c.index)
            },
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 3, &|| false, &body, Some(&hooks)).unwrap();
        assert!(peak.load(Ordering::SeqCst) <= 3, "pool cap exceeded: {}", peak.load(Ordering::SeqCst));
        assert_eq!(peak.load(Ordering::SeqCst), 3, "the pool should actually reach its cap");
        let indices: Vec<usize> = out.results.iter().map(|r| r.index).collect();
        assert_eq!(indices, (0..8).collect::<Vec<_>>(), "results are model-ordered");
        let contents: Vec<&str> = out.results.iter().map(|r| r.outcome.content.as_str()).collect();
        assert_eq!(contents, (0..8).map(|i| format!("r{i}")).collect::<Vec<_>>());
        // Completion order is genuinely shuffled, proving commit reorders it.
        let raw_finish = finishes.lock().unwrap().clone();
        assert_ne!(raw_finish, (0..8).collect::<Vec<_>>(), "test should exercise out-of-order completion");
        assert_eq!(*starts.lock().unwrap(), (0..8).collect::<Vec<_>>());
        assert_eq!(*finishes_order.lock().unwrap(), (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn rolling_pool_refills_as_soon_as_a_slot_frees_not_in_waves() {
        // max 2; call 0 is slow, call 1 fast, call 2 medium, call 3 fast.
        // In a wave scheduler call 2 starts only after call 0 finishes.
        // Rolling starts call 2 as soon as call 1 finishes.
        let calls: Vec<ScheduledCall> = (0..4).map(|i| call(i, "read")).collect();
        let start_times: Arc<Mutex<Vec<(usize, Instant)>>> = Arc::new(Mutex::new(Vec::new()));
        let end0: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let st = start_times.clone();
        let e0 = end0.clone();
        let body = move |c: &ScheduledCall| {
            st.lock().unwrap().push((c.index, Instant::now()));
            let sleep_ms = match c.index {
                0 => 180,
                1 => 30,
                _ => 30,
            };
            std::thread::sleep(Duration::from_millis(sleep_ms));
            if c.index == 0 {
                *e0.lock().unwrap() = Some(Instant::now());
            }
            CallOutcome::success("ok")
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 2, &|| false, &body, None).unwrap();
        assert_eq!(out.results.len(), 4);
        let times = start_times.lock().unwrap().clone();
        let start2 = times.iter().find(|(i, _)| *i == 2).unwrap().1;
        let end0 = end0.lock().unwrap().unwrap();
        assert!(start2 < end0, "call 2 must start before slow call 0 finishes (rolling, not wave)");
    }

    #[test]
    fn exclusive_calls_form_barriers_and_parallel_calls_after_them_wait() {
        // [read, read, exclusive, read, read] max 3:
        // group 1: reads 0,1; group 2: exclusive 2; group 3: reads 3,4 (overlap).
        let calls = vec![
            call(0, "read"),
            call(1, "read"),
            call(2, "exclusive"),
            call(3, "read"),
            call(4, "read"),
        ];
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let ev = events.clone();
        let ac = active.clone();
        let pk = peak.clone();
        let body = move |c: &ScheduledCall| {
            let now = ac.fetch_add(1, Ordering::SeqCst) + 1;
            pk.fetch_max(now, Ordering::SeqCst);
            ev.lock().unwrap().push(format!("start:{}", c.name));
            std::thread::sleep(Duration::from_millis(if c.name == "exclusive" { 60 } else { 30 }));
            ev.lock().unwrap().push(format!("end:{}", c.name));
            ac.fetch_sub(1, Ordering::SeqCst);
            CallOutcome::success(c.name.clone())
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 3, &|| false, &body, None).unwrap();
        assert_eq!(out.results.len(), 5);
        let log = events.lock().unwrap().clone();
        let pos = |s: &str| log.iter().position(|e| e == s).unwrap();
        // Both initial reads end before the exclusive starts.
        assert!(pos("end:read") < pos("start:exclusive"), "log: {log:?}");
        // Exclusive ends before reads 3/4 start: index of last end:read before exclusive
        // is the last read in group 1.
        let last_read_end_before_excl = log[..pos("start:exclusive")]
            .iter()
            .rposition(|e| e == "end:read")
            .unwrap();
        assert!(last_read_end_before_excl < pos("start:exclusive"));
        // Reads after the barrier only start after exclusive ends.
        let after = &log[pos("end:exclusive") + 1..];
        assert_eq!(after.iter().filter(|e| *e == "start:read").count(), 2, "log: {log:?}");
        // The trailing reads ran in parallel (peak 2 after the barrier); peak over
        // the whole batch is 2 (group1 two reads, exclusive 1, group3 two reads).
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        let idxs: Vec<usize> = out.results.iter().map(|r| r.index).collect();
        assert_eq!(idxs, vec![0, 1, 2, 3, 4]);
        let _ = ev;
    }

    #[test]
    fn dynamic_reclassification_creates_a_barrier_for_unstarted_calls() {
        // Call 0 runs, sets a flag; call 1's classifier now says exclusive.
        // max_parallel = 1 so call 1 is classified only after call 0 finished.
        let calls = vec![call(0, "dyn"), call(1, "dyn"), call(2, "dyn")];
        let flipped = Arc::new(AtomicBool::new(false));
        let f2 = flipped.clone();
        let classify = move |c: &ScheduledCall| {
            if c.index == 0 {
                ConcurrencyClass::Parallel
            } else if f2.load(Ordering::SeqCst) {
                ConcurrencyClass::Exclusive
            } else {
                ConcurrencyClass::Parallel
            }
        };
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let f3 = flipped.clone();
        let ev = events.clone();
        let body = move |c: &ScheduledCall| {
            ev.lock().unwrap().push(format!("start:{}", c.index));
            std::thread::sleep(Duration::from_millis(10));
            if c.index == 0 {
                f3.store(true, Ordering::SeqCst);
            }
            ev.lock().unwrap().push(format!("end:{}", c.index));
            CallOutcome::success("ok")
        };
        let out = execute_tool_batch(&calls, &classify, 1, &|| false, &body, None).unwrap();
        let log = events.lock().unwrap().clone();
        assert_eq!(
            log,
            vec!["start:0", "end:0", "start:1", "end:1", "start:2", "end:2"],
            "reclassified call 1 must run alone as a barrier"
        );
        assert_eq!(out.results.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    #[test]
    fn abort_drains_started_calls_and_records_synthetic_results_in_model_order() {
        let calls: Vec<ScheduledCall> = (0..4).map(|i| call(i, "read")).collect();
        let aborted = Arc::new(AtomicBool::new(false));
        let a2 = aborted.clone();
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        let body = move |c: &ScheduledCall| {
            ev.lock().unwrap().push(format!("body:{}", c.index));
            std::thread::sleep(Duration::from_millis(20));
            CallOutcome::success(format!("real{}", c.index))
        };
        let started = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(Mutex::new(Vec::new()));
        let s2 = started.clone();
        let f2 = finished.clone();
        let a3 = aborted.clone();
        let hooks = BatchHooks {
            on_start: &move |c: &ScheduledCall| {
                s2.lock().unwrap().push(c.index);
                if c.index == 1 {
                    // Abort while filling: calls 2 and 3 must never start.
                    a3.store(true, Ordering::SeqCst);
                }
            },
            on_finish: &move |c: &ScheduledCall, _o: &CallOutcome| {
                f2.lock().unwrap().push(c.index)
            },
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 2, &|| a2.load(Ordering::SeqCst), &body, Some(&hooks)).unwrap();
        assert!(out.aborted);
        assert_eq!(out.results.len(), 4, "every call must get a result");
        assert_eq!(out.results.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert_eq!(out.results[0].outcome.content, "real0");
        assert_eq!(out.results[1].outcome.content, "real1");
        for i in 2..4 {
            assert_eq!(out.results[i].outcome.error_code.as_deref(), Some(TOOL_ABORTED_BEFORE_DISPATCH));
            assert!(!out.results[i].outcome.ok);
        }
        assert!(!events.lock().unwrap().iter().any(|e| e == "body:2" || e == "body:3"), "skipped calls never ran");
        assert_eq!(*started.lock().unwrap(), vec![0, 1, 2, 3], "every call emitted a start hook");
        assert_eq!(*finished.lock().unwrap(), vec![0, 1, 2, 3], "results committed in model order");
    }

    #[test]
    fn already_aborted_batch_records_synthetic_results_for_every_call() {
        let calls: Vec<ScheduledCall> = (0..3).map(|i| call(i, "read")).collect();
        let ran = AtomicUsize::new(0);
        let body = |_c: &ScheduledCall| {
            ran.fetch_add(1, Ordering::Relaxed);
            CallOutcome::success("x")
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 4, &|| true, &body, None).unwrap();
        assert!(out.aborted);
        assert_eq!(ran.load(Ordering::Relaxed), 0);
        assert_eq!(out.results.len(), 3);
        assert!(out.results.iter().all(|r| r.outcome.error_code.as_deref() == Some(TOOL_ABORTED_BEFORE_DISPATCH)));
    }

    #[test]
    fn panic_in_one_body_becomes_a_crash_outcome_without_failing_siblings() {
        let calls: Vec<ScheduledCall> = (0..3).map(|i| call(i, "read")).collect();
        let body = |c: &ScheduledCall| {
            if c.index == 1 {
                panic!("boom in tool");
            }
            CallOutcome::success(format!("ok{}", c.index))
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 3, &|| false, &body, None).unwrap();
        assert_eq!(out.results.len(), 3);
        assert!(out.results[0].outcome.ok);
        assert!(!out.results[1].outcome.ok);
        assert!(out.results[1].outcome.panicked);
        assert!(out.results[1].outcome.content.contains("panicked: boom in tool"));
        assert!(out.results[2].outcome.ok);
        assert!(out.scheduler_failure.is_none());
    }

    #[test]
    fn fatal_outcome_drains_started_calls_and_reports_partial_results() {
        let calls: Vec<ScheduledCall> = (0..4).map(|i| call(i, "read")).collect();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let r2 = ran.clone();
        let body = move |c: &ScheduledCall| {
            r2.lock().unwrap().push(c.index);
            if c.index == 1 {
                return CallOutcome {
                    fatal: true,
                    ..CallOutcome::failure("scheduler failure: hook panicked")
                };
            }
            std::thread::sleep(Duration::from_millis(20));
            CallOutcome::success(format!("ok{}", c.index))
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 2, &|| false, &body, None).unwrap();
        assert_eq!(out.scheduler_failure.as_deref(), Some("scheduler failure: hook panicked"));
        // Started calls 0 and 1 both have committed results, in model order.
        let idxs: Vec<usize> = out.results.iter().map(|r| r.index).collect();
        assert_eq!(idxs, vec![0, 1]);
        // Trailing calls were never started after the fatal outcome. The two
        // started calls run concurrently, so only the SET is deterministic.
        let mut started = ran.lock().unwrap().clone();
        started.sort_unstable();
        assert_eq!(started, vec![0, 1]);
    }

    #[test]
    fn additional_contexts_and_concludes_turn_are_committed_in_model_order() {
        let calls: Vec<ScheduledCall> = (0..3).map(|i| call(i, "read")).collect();
        let body = |c: &ScheduledCall| {
            // Call 0 slowest so completion order is reversed.
            std::thread::sleep(Duration::from_millis((3 - c.index) as u64 * 20));
            let outcome = CallOutcome::success("ok").with_context(format!("ctx{}", c.index));
            if c.index == 1 {
                outcome.concluding()
            } else {
                outcome
            }
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 3, &|| false, &body, None).unwrap();
        assert_eq!(out.additional_contexts, vec!["ctx0", "ctx1", "ctx2"]);
        assert!(out.concluded);
        assert_eq!(out.result_for(1).unwrap().content, "ok");
    }

    #[test]
    fn single_exclusive_call_is_its_own_barrier_group() {
        let calls = vec![call(0, "write"), call(1, "write")];
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let a2 = active.clone();
        let p2 = peak.clone();
        let body = move |_c: &ScheduledCall| {
            let now = a2.fetch_add(1, Ordering::SeqCst) + 1;
            p2.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            a2.fetch_sub(1, Ordering::SeqCst);
            CallOutcome::success("ok")
        };
        let out = execute_tool_batch(&calls, &by_name("read"), 4, &|| false, &body, None).unwrap();
        assert_eq!(peak.load(Ordering::SeqCst), 1, "exclusive calls never overlap");
        assert_eq!(out.results.len(), 2);
    }
}
