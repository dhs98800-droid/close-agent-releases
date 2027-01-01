//! Lifecycle hooks as a testable runtime: *when* a hook fires, *in what
//! order*, and *what a failure means*.
//!
//! [`crate::hooks`] executes user-authored shell commands and knows nothing
//! about ordering guarantees. This module is the semantic layer above it:
//!
//! - **Order** — hooks of the same [`HookPoint`] run in registration order;
//!   registering a hook is an exclusive (`&mut self`) startup action, while
//!   [`HookRuntime::run`] takes `&self`, so a runtime can be wrapped in an
//!   [`std::sync::Arc`] and called concurrently.
//! - **Block** — [`HookOutcome::Block`] short-circuits the point: no later
//!   hook of that point runs, the reason lands in
//!   [`HookReport::block_reason`], and the caller must abandon the step.
//! - **Failed** — [`HookOutcome::Failed`] is *not* fatal: it is recorded in
//!   [`HookReport::failures`] and the chain keeps going, so one broken hook
//!   cannot stall a session.
//! - **Rewrite** — [`HookOutcome::Rewrite`] replaces `args_json` for every
//!   later hook of the same point (chained), and the final value is exposed as
//!   [`HookReport::final_args`].
//! - **Inject** — [`HookOutcome::Inject`] appends text to
//!   [`HookReport::injected`] in hook order; it never touches the arguments.
//! - **Time** — a run has a total budget and a per-hook budget
//!   ([`HookBudget`]). Hooks are synchronous and therefore cannot be
//!   preempted: the runtime measures each hook after it returns and checks the
//!   budget before starting the next one. An overrun is recorded as a
//!   [`HookFailure`] with `timed_out: true` and the rest of the point is
//!   skipped. The clock is injected ([`ClockFn`]) so tests can drive it
//!   deterministically; the runtime never reads a system clock itself, and
//!   [`HookContext::now_ms`] always comes from the caller.
//!
//! No new dependencies: the module is plain `std`.

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

/// The lifecycle moment a hook observes.
///
/// A hook declares exactly one point via [`Hook::point`]; the runtime groups
/// hooks by point and only runs the ones registered for the requested point.
///
/// Order of a session: `SessionStart` → (`TurnStart` → `PreTool` →
/// `PostTool`)* → (`PreCompact` → `PostCompact`)* → `TurnEnd`* →
/// `SessionEnd`. The enum carries no such ordering itself; callers drive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookPoint {
    /// The session is created, before the first turn.
    SessionStart,
    /// A turn begins, before the model is called.
    TurnStart,
    /// A tool call is about to execute; this is the point that may block.
    PreTool,
    /// A tool call returned, before its result is shown to the model.
    PostTool,
    /// Context compaction is about to run.
    PreCompact,
    /// Context compaction finished.
    PostCompact,
    /// The turn is finishing, after the last tool of the turn.
    TurnEnd,
    /// The session is being torn down; hooks here cannot block anything.
    SessionEnd,
}

impl HookPoint {
    /// Stable wire/config spelling (`snake_case`), used in logs and reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::TurnStart => "turn_start",
            Self::PreTool => "pre_tool",
            Self::PostTool => "post_tool",
            Self::PreCompact => "pre_compact",
            Self::PostCompact => "post_compact",
            Self::TurnEnd => "turn_end",
            Self::SessionEnd => "session_end",
        }
    }

    /// Every point, in lifecycle order. Useful for registering or auditing
    /// the whole set without a hand-maintained list drifting from the enum.
    pub fn all() -> [HookPoint; 8] {
        [
            Self::SessionStart,
            Self::TurnStart,
            Self::PreTool,
            Self::PostTool,
            Self::PreCompact,
            Self::PostCompact,
            Self::TurnEnd,
            Self::SessionEnd,
        ]
    }
}

impl fmt::Display for HookPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a hook decided.
///
/// The variant order is not significant; the meaning of each is documented on
/// the variant, and the runtime semantics (short-circuit versus continue) are
/// on [`HookRuntime::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// The hook has nothing to say; continue with the next hook.
    Allow,
    /// Veto the step. The reason is surfaced verbatim to the caller and to the
    /// user; later hooks of the same point do not run.
    Block {
        /// Human-readable explanation, preserved byte-for-byte (Unicode OK).
        reason: String,
    },
    /// Replace the tool arguments. The new value is handed to every later
    /// hook of the same point and reported as [`HookReport::final_args`].
    Rewrite {
        /// New `args_json` payload (opaque to this module: it is a string).
        new_args: String,
    },
    /// Add text to the caller's context. Collected in order; arguments are
    /// untouched.
    Inject {
        /// Text to append to the prompt/context by the caller.
        text: String,
    },
    /// The hook itself broke. Recorded, but never blocks the step.
    Failed {
        /// Why the hook failed, for logs and diagnostics.
        error: String,
    },
}

impl HookOutcome {
    /// Convenience constructor for [`HookOutcome::Block`].
    pub fn block(reason: impl Into<String>) -> Self {
        Self::Block { reason: reason.into() }
    }

    /// Convenience constructor for [`HookOutcome::Rewrite`].
    pub fn rewrite(new_args: impl Into<String>) -> Self {
        Self::Rewrite { new_args: new_args.into() }
    }

    /// Convenience constructor for [`HookOutcome::Inject`].
    pub fn inject(text: impl Into<String>) -> Self {
        Self::Inject { text: text.into() }
    }

    /// Convenience constructor for [`HookOutcome::Failed`].
    pub fn failed(error: impl Into<String>) -> Self {
        Self::Failed { error: error.into() }
    }

    /// `true` only for [`HookOutcome::Block`] — the one outcome that stops the
    /// chain and must stop the caller's step.
    pub fn is_block(&self) -> bool {
        matches!(self, Self::Block { .. })
    }

    /// Stable label for logs (`allow`, `block`, `rewrite`, `inject`, `failed`).
    pub fn label(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Block { .. } => "block",
            Self::Rewrite { .. } => "rewrite",
            Self::Inject { .. } => "inject",
            Self::Failed { .. } => "failed",
        }
    }
}

/// Everything a hook may look at. Plain owned data so it can cross threads
/// and be cloned per hook when a [`HookOutcome::Rewrite`] changes the
/// arguments.
///
/// The runtime never fills these in on its own: the caller owns the session
/// and turn identity, and supplies [`HookContext::now_ms`] (this module has no
/// clock of its own for context time).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookContext {
    /// Session identifier, stable for the whole session.
    pub session_id: String,
    /// Turn identifier, stable for one model/tool turn.
    pub turn_id: String,
    /// Tool name for `PreTool`/`PostTool`; empty when the point has no tool.
    pub tool_name: String,
    /// Tool arguments as JSON text. Opaque to the runtime; only
    /// [`HookOutcome::Rewrite`] changes it, and the change is chained.
    pub args_json: String,
    /// Working directory the step runs in (absolute in practice).
    pub cwd: String,
    /// Caller-supplied wall-clock timestamp in milliseconds since the epoch.
    pub now_ms: u64,
}

impl HookContext {
    /// Build a fully populated context. Empty strings are legal: a point
    /// without a tool simply passes `""` for `tool_name`.
    pub fn new(
        session_id: impl Into<String>,
        turn_id: impl Into<String>,
        tool_name: impl Into<String>,
        args_json: impl Into<String>,
        cwd: impl Into<String>,
        now_ms: u64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            turn_id: turn_id.into(),
            tool_name: tool_name.into(),
            args_json: args_json.into(),
            cwd: cwd.into(),
            now_ms,
        }
    }

    /// Replace the arguments, keeping every other field. Handy in tests and
    /// when a caller reuses one context across points.
    pub fn with_args_json(mut self, args_json: impl Into<String>) -> Self {
        self.args_json = args_json.into();
        self
    }
}

/// One lifecycle hook.
///
/// Implementors must be `Send + Sync` because a [`HookRuntime`] is shared via
/// [`std::sync::Arc`] and hooks run on whatever thread drives the step.
///
/// Contract: [`Hook::run`] is synchronous, must not panic (a panic aborts the
/// caller, the runtime cannot catch it), and should be fast — see
/// [`HookBudget`]. It sees the arguments as rewritten by earlier hooks.
pub trait Hook: Send + Sync {
    /// The single point this hook is attached to.
    fn point(&self) -> HookPoint;

    /// Stable name for reports, logs and error messages.
    fn name(&self) -> &str;

    /// Decide what happens at this point. Must not panic.
    fn run(&self, ctx: &HookContext) -> HookOutcome;
}

/// Time limits for one [`HookRuntime::run`] call, in milliseconds.
///
/// Two independent gates:
/// - `total_ms` — measured from the start of the run; once the next hook
///   would start past it, that hook and the rest are skipped.
/// - `per_hook_ms` — measured around a single hook; an overrun is recorded as
///   a timed-out failure and also stops the rest of the chain.
///
/// Because hooks are synchronous, an overrun is detected *after* the hook
/// returns; the budget bounds the chain, it cannot kill a hook mid-flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookBudget {
    /// Whole-run budget in milliseconds.
    pub total_ms: u64,
    /// Per-hook budget in milliseconds.
    pub per_hook_ms: u64,
}

impl HookBudget {
    /// Explicit budget. `0` means "no work may start at all" for `total_ms`
    /// and "any elapsed millisecond is an overrun" for `per_hook_ms`;
    /// use [`HookBudget::unbounded`] when timing is not wanted.
    pub fn new(total_ms: u64, per_hook_ms: u64) -> Self {
        Self { total_ms, per_hook_ms }
    }

    /// Effectively no limits (still saturating, never panics).
    pub fn unbounded() -> Self {
        Self { total_ms: u64::MAX, per_hook_ms: u64::MAX }
    }
}

impl Default for HookBudget {
    /// 5 s per point, 1 s per hook: generous for in-process hooks, short
    /// enough that a broken one cannot stall a turn for long.
    fn default() -> Self {
        Self { total_ms: 5_000, per_hook_ms: 1_000 }
    }
}

/// A time source for budget accounting, in milliseconds.
///
/// Production code uses [`monotonic_clock`]; tests inject a counter to make
/// timeout behaviour deterministic. The value must be monotonic: the runtime
/// uses saturating subtraction, so a clock that goes backwards is treated as
/// "no time passed" rather than panicking.
pub type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

/// A real monotonic clock, anchored when this function is called.
///
/// This is the only place in the module that reads the system clock; the
/// runtime itself only calls the [`ClockFn`] it was given.
pub fn monotonic_clock() -> ClockFn {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64)
}

/// A hook that broke, or that overran its budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFailure {
    /// Name of the offending hook.
    pub hook: String,
    /// Error text: the hook's own message or the timeout description.
    pub error: String,
    /// `true` when the failure came from the time budget rather than from the
    /// hook returning [`HookOutcome::Failed`].
    pub timed_out: bool,
}

/// What one point produced. Callers read this instead of threading a
/// `&mut` accumulator through every hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReport {
    /// The point that was run.
    pub point: HookPoint,
    /// `args_json` after every [`HookOutcome::Rewrite`] in the chain.
    pub final_args: String,
    /// Text from [`HookOutcome::Inject`], in hook order.
    pub injected: Vec<String>,
    /// Every non-fatal problem, in hook order. Empty means "clean run".
    pub failures: Vec<HookFailure>,
    /// How many hooks actually executed (a timed-out hook counts; a skipped
    /// one does not).
    pub ran: usize,
    /// Hooks that did not run because a block or a deadline stopped the chain.
    pub skipped: Vec<String>,
    /// `true` when a total or per-hook budget stopped the chain.
    pub deadline_exceeded: bool,
    /// `Some(reason)` when a hook vetoed the step.
    pub block_reason: Option<String>,
}

impl HookReport {
    /// `true` when a hook vetoed the step. The caller must not perform the
    /// action in that case.
    pub fn is_blocked(&self) -> bool {
        self.block_reason.is_some()
    }

    /// `true` when the time budget ended the chain, whether or not a hook
    /// reported a failure of its own.
    pub fn is_deadline_exceeded(&self) -> bool {
        self.deadline_exceeded
    }

    /// All injected text joined by newlines — the shape a prompt wants.
    pub fn injected_text(&self) -> String {
        self.injected.join("\n")
    }

    /// `true` when nothing ran and nothing was said: the caller can skip its
    /// own bookkeeping entirely.
    pub fn is_noop(&self) -> bool {
        self.ran == 0 && self.skipped.is_empty() && self.injected.is_empty() && !self.is_blocked()
    }
}

/// Ordered, shareable hook registry.
///
/// Registration is an exclusive startup action (`&mut self`); execution is
/// read-only (`&self`), so wrap the runtime in [`std::sync::Arc`] and call
/// [`HookRuntime::run`] from any thread. Each point keeps its hooks in
/// registration order because the underlying `Vec` is append-only.
pub struct HookRuntime {
    hooks: Vec<Arc<dyn Hook>>,
    budget: HookBudget,
    clock: ClockFn,
}

impl HookRuntime {
    /// An empty runtime with the given budget and [`monotonic_clock`].
    pub fn new(budget: HookBudget) -> Self {
        Self::with_clock(budget, monotonic_clock())
    }

    /// An empty runtime with an injected clock. Use this in tests and in any
    /// host that already owns a monotonic time source.
    pub fn with_clock(budget: HookBudget, clock: ClockFn) -> Self {
        Self { hooks: Vec::new(), budget, clock }
    }

    /// Append a hook. Hooks of the same point run in the order they are
    /// registered; hooks of different points never see each other.
    ///
    /// Called once during startup: an already shared runtime cannot be
    /// mutated, which is what makes concurrent execution lock-free.
    pub fn register(&mut self, hook: Arc<dyn Hook>) {
        self.hooks.push(hook);
    }

    /// Number of registered hooks across all points.
    pub fn len(&self) -> usize {
        self.hooks.len()
    }

    /// `true` when no hook is registered.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// The configured budget.
    pub fn budget(&self) -> HookBudget {
        self.budget
    }

    /// Names of the hooks attached to `point`, in registration order.
    pub fn hooks_at(&self, point: HookPoint) -> Vec<&str> {
        self.hooks
            .iter()
            .filter(|h| h.point() == point)
            .map(|h| h.name())
            .collect()
    }

    /// Run every hook of `point` in registration order and report the result.
    ///
    /// Semantics:
    /// 1. The working arguments start as `ctx.args_json`; each
    ///    [`HookOutcome::Rewrite`] replaces them for the hooks that follow.
    /// 2. [`HookOutcome::Block`] stops the chain immediately: later hooks are
    ///    listed in [`HookReport::skipped`] and `block_reason` is set.
    /// 3. [`HookOutcome::Failed`] is recorded in `failures` and the chain
    ///    continues — a broken hook is not a veto.
    /// 4. [`HookOutcome::Inject`] appends to `injected`; it never changes the
    ///    arguments.
    /// 5. Before each hook the total budget is checked; after each hook the
    ///    per-hook budget is checked. Either overrun records a timed-out
    ///    [`HookFailure`], sets `deadline_exceeded`, and skips the rest.
    /// 6. A point with no hooks returns an empty, non-blocked report.
    pub fn run(&self, point: HookPoint, ctx: &HookContext) -> HookReport {
        let mut report = HookReport {
            point,
            final_args: ctx.args_json.clone(),
            injected: Vec::new(),
            failures: Vec::new(),
            ran: 0,
            skipped: Vec::new(),
            deadline_exceeded: false,
            block_reason: None,
        };
        let chain: Vec<&Arc<dyn Hook>> =
            self.hooks.iter().filter(|h| h.point() == point).collect();
        if chain.is_empty() {
            return report;
        }

        let started = (self.clock)();
        let mut working = ctx.clone();
        for (idx, hook) in chain.iter().enumerate() {
            let before = (self.clock)();
            if before.saturating_sub(started) > self.budget.total_ms {
                report.deadline_exceeded = true;
                report
                    .skipped
                    .extend(chain[idx..].iter().map(|h| h.name().to_string()));
                break;
            }
            report.ran += 1;
            let outcome = hook.run(&working);
            let took = (self.clock)().saturating_sub(before);
            // P1-30: take the hook's verdict into account BEFORE the budget
            // check. Checking the timeout first and breaking there discarded a
            // Block returned by a slow hook (a PreTool veto became allow —
            // fail-open), and swallowed its Rewrite/Inject as well. An overrun
            // is still recorded and still skips the rest of the chain.
            let mut blocked = false;
            match outcome {
                HookOutcome::Allow => {}
                HookOutcome::Block { reason } => {
                    report.block_reason = Some(reason);
                    blocked = true;
                }
                HookOutcome::Rewrite { new_args } => {
                    working.args_json = new_args.clone();
                    report.final_args = new_args;
                }
                HookOutcome::Inject { text } => report.injected.push(text),
                HookOutcome::Failed { error } => report.failures.push(HookFailure {
                    hook: hook.name().to_string(),
                    error,
                    timed_out: false,
                }),
            }
            if took > self.budget.per_hook_ms {
                report.failures.push(HookFailure {
                    hook: hook.name().to_string(),
                    error: format!(
                        "hook took {took} ms, over its {} ms budget",
                        self.budget.per_hook_ms
                    ),
                    timed_out: true,
                });
                report.deadline_exceeded = true;
            }
            if blocked || took > self.budget.per_hook_ms {
                report
                    .skipped
                    .extend(chain[idx + 1..].iter().map(|h| h.name().to_string()));
                break;
            }
        }
        report
    }
}

impl fmt::Debug for HookRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookRuntime")
            .field("hooks", &self.len())
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    /// Records what a hook saw, then returns a fixed outcome.
    struct Probe {
        point: HookPoint,
        name: String,
        outcome: HookOutcome,
        seen: Arc<Mutex<Vec<(String, String, u64)>>>,
    }

    impl Probe {
        fn new(
            point: HookPoint,
            name: &str,
            outcome: HookOutcome,
            seen: Arc<Mutex<Vec<(String, String, u64)>>>,
        ) -> Arc<Self> {
            Arc::new(Self { point, name: name.to_string(), outcome, seen })
        }
    }

    impl Hook for Probe {
        fn point(&self) -> HookPoint {
            self.point
        }

        fn name(&self) -> &str {
            &self.name
        }

        fn run(&self, ctx: &HookContext) -> HookOutcome {
            self.seen.lock().expect("seen lock").push((
                self.name.clone(),
                ctx.args_json.clone(),
                ctx.now_ms,
            ));
            self.outcome.clone()
        }
    }

    fn journal() -> Arc<Mutex<Vec<(String, String, u64)>>> {
        Arc::new(Mutex::new(Vec::new()))
    }

    /// A clock that returns 1, 2, 3, ... on every call (milliseconds).
    fn ticking_clock() -> ClockFn {
        let ticks = Arc::new(AtomicU64::new(0));
        Arc::new(move || ticks.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn ctx(args: &str) -> HookContext {
        HookContext::new("s-1", "t-1", "write_file", args, "/work", 1_700_000_000_000)
    }

    fn runtime(budget: HookBudget) -> HookRuntime {
        HookRuntime::with_clock(budget, ticking_clock())
    }

    #[test]
    fn point_labels_are_stable() {
        assert_eq!(HookPoint::SessionStart.as_str(), "session_start");
        assert_eq!(HookPoint::TurnStart.to_string(), "turn_start");
        assert_eq!(HookPoint::PreTool.as_str(), "pre_tool");
        assert_eq!(HookPoint::PostTool.as_str(), "post_tool");
        assert_eq!(HookPoint::PreCompact.as_str(), "pre_compact");
        assert_eq!(HookPoint::PostCompact.as_str(), "post_compact");
        assert_eq!(HookPoint::TurnEnd.as_str(), "turn_end");
        assert_eq!(HookPoint::SessionEnd.as_str(), "session_end");
    }

    #[test]
    fn all_lists_every_point_once() {
        let all = HookPoint::all();
        assert_eq!(all.len(), 8);
        for (i, p) in all.iter().enumerate() {
            assert!(
                all.iter().skip(i + 1).all(|other| other != p),
                "{} is listed twice",
                p
            );
        }
    }

    #[test]
    fn outcome_helpers_report_correctly() {
        assert!(HookOutcome::block("no").is_block());
        assert!(!HookOutcome::Allow.is_block());
        assert!(!HookOutcome::rewrite("{}").is_block());
        assert!(!HookOutcome::inject("x").is_block());
        assert!(!HookOutcome::failed("boom").is_block());
        assert_eq!(HookOutcome::Allow.label(), "allow");
        assert_eq!(HookOutcome::block("no").label(), "block");
        assert_eq!(HookOutcome::rewrite("{}").label(), "rewrite");
        assert_eq!(HookOutcome::inject("x").label(), "inject");
        assert_eq!(HookOutcome::failed("boom").label(), "failed");
        assert_eq!(HookOutcome::rewrite("{}"), HookOutcome::Rewrite { new_args: "{}".into() });
    }

    #[test]
    fn context_builder_fills_and_overrides_fields() {
        let c = ctx("{\"path\":\"a\"}");
        assert_eq!(c.session_id, "s-1");
        assert_eq!(c.turn_id, "t-1");
        assert_eq!(c.tool_name, "write_file");
        assert_eq!(c.args_json, "{\"path\":\"a\"}");
        assert_eq!(c.cwd, "/work");
        assert_eq!(c.now_ms, 1_700_000_000_000);
        let c2 = c.clone().with_args_json("{}");
        assert_eq!(c2.args_json, "{}");
        assert_eq!(c2.session_id, c.session_id, "other fields must survive");
        assert_eq!(HookContext::default().args_json, "");
    }

    #[test]
    fn hooks_run_in_registration_order() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::TurnStart, "first", HookOutcome::Allow, seen.clone()));
        rt.register(Probe::new(HookPoint::TurnStart, "second", HookOutcome::Allow, seen.clone()));
        rt.register(Probe::new(HookPoint::TurnStart, "third", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::TurnStart, &ctx("{}"));
        let names: Vec<String> = seen.lock().expect("journal").iter().map(|e| e.0.clone()).collect();
        assert_eq!(names, vec!["first", "second", "third"]);
        assert_eq!(report.ran, 3);
        assert!(!report.is_blocked());
    }

    #[test]
    fn multiple_hooks_on_same_point_all_run() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        for i in 0..5 {
            rt.register(Probe::new(
                HookPoint::PreTool,
                &format!("h{i}"),
                HookOutcome::Allow,
                seen.clone(),
            ));
        }
        let report = rt.run(HookPoint::PreTool, &ctx("{}"));
        assert_eq!(report.ran, 5);
        assert_eq!(seen.lock().expect("journal").len(), 5);
        assert_eq!(rt.hooks_at(HookPoint::PreTool).len(), 5);
        assert!(report.skipped.is_empty());
    }

    #[test]
    fn unregistered_point_returns_empty_report() {
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::TurnStart, "only", HookOutcome::Allow, journal()));
        let report = rt.run(HookPoint::SessionEnd, &ctx("{\"keep\":1}"));
        assert_eq!(report.ran, 0);
        assert_eq!(report.final_args, "{\"keep\":1}");
        assert!(report.failures.is_empty());
        assert!(report.injected.is_empty());
        assert!(!report.is_blocked());
        assert!(!report.deadline_exceeded);
        assert!(report.is_noop());
    }

    #[test]
    fn other_points_do_not_run() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreCompact, "compact", HookOutcome::Block { reason: "x".into() }, seen.clone()));
        let report = rt.run(HookPoint::PostCompact, &ctx("{}"));
        assert_eq!(report.ran, 0);
        assert!(!report.is_blocked());
        assert!(seen.lock().expect("journal").is_empty());
    }

    #[test]
    fn block_short_circuits_remaining_hooks() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "allow", HookOutcome::Allow, seen.clone()));
        rt.register(Probe::new(HookPoint::PreTool, "veto", HookOutcome::block("no writes"), seen.clone()));
        rt.register(Probe::new(HookPoint::PreTool, "never", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::PreTool, &ctx("{}"));
        let names: Vec<String> = seen.lock().expect("journal").iter().map(|e| e.0.clone()).collect();
        assert_eq!(names, vec!["allow", "veto"]);
        assert_eq!(report.block_reason.as_deref(), Some("no writes"));
        assert_eq!(report.skipped, vec!["never".to_string()]);
        assert_eq!(report.ran, 2);
    }

    #[test]
    fn block_reason_is_preserved_verbatim() {
        let mut rt = runtime(HookBudget::unbounded());
        let reason = "\u{5371}\u{9669}\u{64cd}\u{4f5c}\u{ff1a}\u{7981}\u{6b62}\u{5199}\u{5165} /etc \u{1f6ab} (\u{542b} Unicode)";
        rt.register(Probe::new(HookPoint::PreTool, "veto", HookOutcome::block(reason), journal()));
        let report = rt.run(HookPoint::PreTool, &ctx("{}"));
        assert_eq!(report.block_reason.as_deref(), Some(reason));
        assert!(report.is_blocked());
    }

    #[test]
    fn failed_hook_does_not_block_and_is_recorded() {
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::TurnEnd, "broken", HookOutcome::failed("disk on fire"), journal()));
        let report = rt.run(HookPoint::TurnEnd, &ctx("{}"));
        assert!(!report.is_blocked());
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].hook, "broken");
        assert_eq!(report.failures[0].error, "disk on fire");
        assert!(!report.failures[0].timed_out);
    }

    #[test]
    fn failed_hook_does_not_stop_later_hooks() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PostTool, "broken", HookOutcome::failed("nope"), seen.clone()));
        rt.register(Probe::new(HookPoint::PostTool, "after", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::PostTool, &ctx("{}"));
        assert_eq!(report.ran, 2);
        assert_eq!(seen.lock().expect("journal").len(), 2);
        assert_eq!(report.failures.len(), 1);
        assert!(report.skipped.is_empty());
    }

    #[test]
    fn rewrite_is_passed_to_the_next_hook() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "rewrite", HookOutcome::rewrite("{\"path\":\"b\"}"), seen.clone()));
        rt.register(Probe::new(HookPoint::PreTool, "observer", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::PreTool, &ctx("{\"path\":\"a\"}"));
        let entries = seen.lock().expect("journal");
        assert_eq!(entries[0].1, "{\"path\":\"a\"}", "first hook sees the caller args");
        assert_eq!(entries[1].1, "{\"path\":\"b\"}", "the next hook sees the rewrite");
        assert_eq!(report.final_args, "{\"path\":\"b\"}");
    }

    #[test]
    fn rewrite_chain_is_applied_in_order() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "r1", HookOutcome::rewrite("step-1"), seen.clone()));
        rt.register(Probe::new(HookPoint::PreTool, "r2", HookOutcome::rewrite("step-2"), seen.clone()));
        rt.register(Probe::new(HookPoint::PreTool, "r3", HookOutcome::rewrite("step-3"), seen.clone()));
        let report = rt.run(HookPoint::PreTool, &ctx("step-0"));
        let args: Vec<String> = seen.lock().expect("journal").iter().map(|e| e.1.clone()).collect();
        assert_eq!(args, vec!["step-0", "step-1", "step-2"]);
        assert_eq!(report.final_args, "step-3");
    }

    #[test]
    fn block_after_rewrite_keeps_the_rewritten_args_in_the_report() {
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "r", HookOutcome::rewrite("{\"safe\":true}"), journal()));
        rt.register(Probe::new(HookPoint::PreTool, "veto", HookOutcome::block("still no"), journal()));
        rt.register(Probe::new(HookPoint::PreTool, "never", HookOutcome::Allow, journal()));
        let report = rt.run(HookPoint::PreTool, &ctx("{}"));
        assert!(report.is_blocked());
        assert_eq!(report.final_args, "{\"safe\":true}");
        assert_eq!(report.skipped, vec!["never".to_string()]);
    }

    #[test]
    fn inject_texts_are_collected_in_order() {
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::TurnStart, "i1", HookOutcome::inject("use tabs"), journal()));
        rt.register(Probe::new(HookPoint::TurnStart, "i2", HookOutcome::inject("run tests"), journal()));
        let report = rt.run(HookPoint::TurnStart, &ctx("{}"));
        assert_eq!(report.injected, vec!["use tabs".to_string(), "run tests".to_string()]);
        assert_eq!(report.injected_text(), "use tabs\nrun tests");
    }

    #[test]
    fn inject_does_not_replace_args() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::TurnStart, "i1", HookOutcome::inject("note"), seen.clone()));
        rt.register(Probe::new(HookPoint::TurnStart, "after", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::TurnStart, &ctx("{\"k\":1}"));
        assert_eq!(report.final_args, "{\"k\":1}");
        assert_eq!(seen.lock().expect("journal")[1].1, "{\"k\":1}");
    }

    #[test]
    fn per_hook_timeout_is_recorded_as_failed() {
        let seen = journal();
        let mut rt = runtime(HookBudget::new(10_000, 0));
        rt.register(Probe::new(HookPoint::PreTool, "slow", HookOutcome::Allow, seen.clone()));
        rt.register(Probe::new(HookPoint::PreTool, "never", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::PreTool, &ctx("{}"));
        assert_eq!(report.ran, 1);
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].timed_out);
        assert_eq!(report.failures[0].hook, "slow");
        assert!(report.deadline_exceeded);
        assert!(!report.is_blocked(), "a timeout is not a veto");
        assert_eq!(report.skipped, vec!["never".to_string()]);
        assert_eq!(seen.lock().expect("journal").len(), 1);
    }

    #[test]
    fn total_budget_stops_remaining_hooks() {
        let seen = journal();
        let mut rt = runtime(HookBudget::new(2, 1_000));
        for name in ["h1", "h2", "h3"] {
            rt.register(Probe::new(HookPoint::PreTool, name, HookOutcome::Allow, seen.clone()));
        }
        let report = rt.run(HookPoint::PreTool, &ctx("{}"));
        assert_eq!(report.ran, 1);
        assert!(report.deadline_exceeded);
        assert_eq!(report.skipped, vec!["h2".to_string(), "h3".to_string()]);
        assert_eq!(seen.lock().expect("journal").len(), 1);
    }

    #[test]
    fn zero_total_budget_runs_nothing() {
        let seen = journal();
        let mut rt = runtime(HookBudget::new(0, 1_000));
        rt.register(Probe::new(HookPoint::SessionStart, "h1", HookOutcome::Allow, seen.clone()));
        let report = rt.run(HookPoint::SessionStart, &ctx("{}"));
        assert_eq!(report.ran, 0);
        assert!(report.deadline_exceeded);
        assert_eq!(report.skipped, vec!["h1".to_string()]);
        assert!(seen.lock().expect("journal").is_empty());
    }

    #[test]
    fn empty_args_are_accepted() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "rewrite", HookOutcome::rewrite(""), seen.clone()));
        let report = rt.run(HookPoint::PreTool, &ctx(""));
        assert_eq!(report.ran, 1);
        assert_eq!(report.final_args, "");
        assert_eq!(seen.lock().expect("journal")[0].1, "");
        assert!(report.failures.is_empty());
    }

    #[test]
    fn hook_sees_the_caller_supplied_now_ms() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "clock", HookOutcome::Allow, seen.clone()));
        let c = HookContext::new("s", "t", "tool", "{}", "/w", 42);
        rt.run(HookPoint::PreTool, &c);
        let entries = seen.lock().expect("journal");
        assert_eq!(entries[0].2, 42, "context time comes from the caller, not the budget clock");
    }

    #[test]
    fn runtime_is_shareable_across_threads() {
        let seen = journal();
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::TurnStart, "counter", HookOutcome::Allow, seen.clone()));
        let shared = Arc::new(rt);
        let mut handles = Vec::new();
        for thread in 0..8 {
            let rt = shared.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..50 {
                    let c = HookContext::new(
                        format!("s-{thread}"),
                        format!("t-{i}"),
                        "",
                        "{}",
                        "/work",
                        i,
                    );
                    let report = rt.run(HookPoint::TurnStart, &c);
                    assert_eq!(report.ran, 1);
                    assert!(!report.is_blocked());
                }
            }));
        }
        for h in handles {
            h.join().expect("worker thread must not panic");
        }
        assert_eq!(seen.lock().expect("journal").len(), 8 * 50);
    }

    #[test]
    fn len_and_is_empty_track_registration() {
        let mut rt = runtime(HookBudget::unbounded());
        assert!(rt.is_empty());
        assert_eq!(rt.len(), 0);
        rt.register(Probe::new(HookPoint::TurnStart, "a", HookOutcome::Allow, journal()));
        rt.register(Probe::new(HookPoint::SessionEnd, "b", HookOutcome::Allow, journal()));
        assert!(!rt.is_empty());
        assert_eq!(rt.len(), 2);
    }

    #[test]
    fn hooks_at_lists_names_in_registration_order() {
        let mut rt = runtime(HookBudget::unbounded());
        rt.register(Probe::new(HookPoint::PreTool, "one", HookOutcome::Allow, journal()));
        rt.register(Probe::new(HookPoint::PostTool, "other", HookOutcome::Allow, journal()));
        rt.register(Probe::new(HookPoint::PreTool, "two", HookOutcome::Allow, journal()));
        assert_eq!(rt.hooks_at(HookPoint::PreTool), vec!["one", "two"]);
        assert_eq!(rt.hooks_at(HookPoint::PostTool), vec!["other"]);
        assert!(rt.hooks_at(HookPoint::TurnEnd).is_empty());
    }

    #[test]
    fn default_budget_is_finite_and_positive() {
        let b = HookBudget::default();
        assert!(b.total_ms > 0 && b.per_hook_ms > 0);
        assert!(b.total_ms >= b.per_hook_ms);
        let u = HookBudget::unbounded();
        assert_eq!(u.total_ms, u64::MAX);
        assert_eq!(HookBudget::new(7, 3), HookBudget { total_ms: 7, per_hook_ms: 3 });
    }

    #[test]
    fn real_clock_runtime_completes_a_clean_run() {
        let mut rt = HookRuntime::new(HookBudget::default());
        rt.register(Probe::new(HookPoint::SessionStart, "noop", HookOutcome::Allow, journal()));
        let report = rt.run(HookPoint::SessionStart, &ctx("{}"));
        assert_eq!(report.ran, 1);
        assert!(!report.is_blocked());
        assert!(!report.deadline_exceeded);
        assert!(report.failures.is_empty());
    }
}
