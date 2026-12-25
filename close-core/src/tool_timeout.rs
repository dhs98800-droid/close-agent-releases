//! v3.0 R10-B: a per-CALL ceiling on one tool, separate from the turn.
//!
//! ## The hole this closes
//!
//! R9-H3-3 put a wall clock on the TURN, but the clock is only read at a step
//! boundary: the loop checks "may I start the next step?" between steps. A
//! single `run_shell` asking for `sleep 600` therefore runs for ten
//! minutes inside one step, and the turn ceiling never gets a chance to fire.
//! The turn is bounded by rounds, and by time between rounds — not by one
//! round.
//!
//! ## The contract
//!
//! * Every command-running tool resolves its timeout through this module.
//! * A call that names no timeout gets `[tools] default_tool_timeout_secs`
//!   (120 s by default), or the tool's own documented default when the module
//!   is configured with `0`.
//! * A call may ask for a longer one, up to `[tools] max_tool_timeout_secs`
//!   (3600 s). Nothing may ask for an unbounded run.
//! * A timeout KILLS the process tree and returns `Err`: the tool call failed,
//!   the TURN did not. The next step still runs, and the model sees what
//!   happened instead of a turn that died mid-way.
//!
//! ## Why Err, not the old Ok("Tool timeout…")
//!
//! Until this change a timeout came back as a SUCCESSFUL tool result carrying
//! a message that said the command was killed. The card said ok, the model was
//! told it went fine apart from a note, and `success` was `true`. That is
//! the opposite of what happened. The message text is unchanged (job runners
//! grep for `Tool timeout after`), but it now travels as a tool failure.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Duration;

/// How long a command tool may run when the call names no timeout.
pub const DEFAULT_SECS: u64 = 120;
/// The longest a call may ask for.
pub const DEFAULT_CEILING_SECS: u64 = 3600;

/// The two numbers that describe the ceiling. `0` means "no configured
/// value": the tool's own documented default, and no ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub default_secs: u64,
    pub ceiling_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            default_secs: DEFAULT_SECS,
            ceiling_secs: DEFAULT_CEILING_SECS,
        }
    }
}

/// The process-wide limits.
///
/// An `Option` inside the cell, not `OnceLock<Limits>`: a plain `get_or_init`
/// pins the DEFAULT the first time anything merely READS the limits, and the
/// later `configure_global` from `config.toml` would then be silently ignored —
/// which is exactly how a configured 2 s timeout stayed 120 s in the first
/// version of this module.
static GLOBAL: OnceLock<std::sync::RwLock<Option<Limits>>> = OnceLock::new();

fn slot() -> &'static std::sync::RwLock<Option<Limits>> {
    GLOBAL.get_or_init(|| std::sync::RwLock::new(None))
}

/// The process-wide limits. Configured once from `config.toml`; a caller that
/// never configures them gets the documented defaults.
pub fn global() -> Limits {
    slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_default()
}

/// Configure the process-wide limits from the user's settings. First explicit
/// configuration wins, so switching profile mid-turn cannot move the ceiling
/// under a running call.
pub fn configure_global(limits: Limits) -> bool {
    let mut guard = slot().write().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.as_ref() {
        // v3.0.6 (P2): the refusal was silent. The caller gets `false`, but one
        // that ignores the value (or a profile switch that does not read it)
        // left a user believing their new timeout was in force. Say it, and say
        // what is actually in force.
        if *existing != limits {
            tracing::warn!(
                requested_default_secs = limits.default_secs,
                requested_ceiling_secs = limits.ceiling_secs,
                active_default_secs = existing.default_secs,
                active_ceiling_secs = existing.ceiling_secs,
                "tool timeouts are already configured for this process; the new values are NOT applied"
            );
        }
        return false;
    }
    *guard = Some(limits);
    true
}

thread_local! {
    /// A per-thread override. The suites use it to prove the numbers are read
    /// from configuration at all (a 2 s default is not something a 120 s
    /// constant could fake), and a sub-agent may use it to scope its children.
    static OVERRIDE: Cell<Option<Limits>> = const { Cell::new(None) };
}

/// Run `f` with these limits on THIS thread, restoring the previous value.
pub fn with_limits<T>(limits: Limits, f: impl FnOnce() -> T) -> T {
    // P2-84: restore through a Drop guard, so a panic in `f` (caught by
    // catch_unwind) cannot leave this thread stuck on a stale override.
    struct Restore(Option<Limits>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            OVERRIDE.with(|o| o.set(prev));
        }
    }
    let prev = OVERRIDE.with(|o| o.replace(Some(limits)));
    let _guard = Restore(prev);
    f()
}

/// The limits in force on this thread.
pub fn current() -> Limits {
    OVERRIDE.with(|o| o.get()).unwrap_or_else(global)
}

fn clamp_to_ceiling(secs: u64, ceiling: u64) -> u64 {
    let secs = secs.max(1);
    if ceiling == 0 {
        secs
    } else {
        secs.min(ceiling.max(1))
    }
}

/// Resolve the timeout for a tool that has NO inherent default: the call's own
/// value, else the configured default, always under the ceiling.
pub fn resolve_or_default(requested: Option<u64>) -> u64 {
    let limits = current();
    let base = match requested {
        Some(v) => v,
        None => {
            if limits.default_secs == 0 {
                DEFAULT_SECS
            } else {
                limits.default_secs
            }
        }
    };
    clamp_to_ceiling(base, limits.ceiling_secs)
}

/// Resolve the timeout for a tool whose default is part of its contract (a
/// build may legitimately take minutes; a git read may not). Only the ceiling
/// applies when the call names a value.
pub fn resolve(requested: Option<u64>, builtin_default: u64) -> u64 {
    let limits = current();
    let base = requested.unwrap_or(builtin_default);
    clamp_to_ceiling(base, limits.ceiling_secs)
}

/// The message a timed-out command tool returns. Unchanged from the pre-R10
/// text on purpose: `close-gui/src/jobs.rs` and the model's own retry prompt both
/// key on "Tool timeout after".
pub fn timed_out_message(tool_secs: u64, max_secs: u64, stdout: &str, stderr: &str) -> String {
    format!(
        "Tool timeout after {tool_secs}s. {{timeout:true, elapsed_s:{tool_secs}}} you can set a \
         larger timeout (max {max_secs}s) and retry.The command was killed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_default_replaces_the_builtin_one() {
        with_limits(Limits { default_secs: 2, ceiling_secs: 3600 }, || {
            assert_eq!(resolve_or_default(None), 2);
            assert_eq!(resolve_or_default(Some(30)), 30);
        });
    }

    #[test]
    fn nothing_may_ask_for_more_than_the_ceiling() {
        with_limits(Limits { default_secs: 120, ceiling_secs: 60 }, || {
            assert_eq!(resolve_or_default(Some(9999)), 60);
            assert_eq!(resolve(None, 600), 60);
        });
    }

    #[test]
    fn zero_means_each_tools_own_default_and_no_ceiling() {
        with_limits(Limits { default_secs: 0, ceiling_secs: 0 }, || {
            assert_eq!(resolve_or_default(None), DEFAULT_SECS);
            assert_eq!(resolve_or_default(Some(120_000)), 120_000);
        });
    }

    #[test]
    fn a_call_never_resolves_to_zero_seconds() {
        with_limits(Limits { default_secs: 0, ceiling_secs: 0 }, || {
            assert_eq!(resolve_or_default(Some(0)), 1);
        });
    }

    #[test]
    fn a_configured_global_is_not_lost_to_a_reader_that_came_first() {
        // Regression: reading the limits before configuring them used to pin
        // the default for the life of the process.
        let _ = global(); // a reader first
        assert!(configure_global(Limits { default_secs: 3, ceiling_secs: 30 }));
        assert_eq!(global().default_secs, 3, "configuration must still land");
        assert!(!configure_global(Limits::default()), "first call wins");
        // v3.0.6 (P2): and the refusal is not silent -- the ACTIVE values stay,
        // which is what the warning reports.
        assert_eq!(
            global(),
            Limits { default_secs: 3, ceiling_secs: 30 },
            "a refused configuration must not move the ceiling"
        );
    }

    #[test]
    fn the_override_is_restored_after_the_scope_ends() {
        let before = current();
        with_limits(Limits { default_secs: 7, ceiling_secs: 9 }, || {
            assert_eq!(current(), Limits { default_secs: 7, ceiling_secs: 9 });
        });
        assert_eq!(current(), before);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-84: with_limits had no Drop guard, so a caught panic inside `f` left
    /// the thread-local override in place for every later call on that thread.
    #[test]
    fn p2_84_with_limits_restores_on_panic() {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_limits(Limits { default_secs: 77, ceiling_secs: 99 }, || panic!("boom"));
        }));
        assert!(r.is_err());
        assert_eq!(current(), global(), "thread-local timeout override leaked after panic");
    }
}
