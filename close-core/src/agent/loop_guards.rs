use super::*;

impl Drop for LoopStepGuard<'_> {
    fn drop(&mut self) {
        loop_close_step(self.machine, self.extensions, self.session_id, None);
    }
}

/// Close an open step (Request / Streaming / ToolBatch -> PreStep), append
/// `step/end` and fire `step_end` notifications exactly once.
pub(super) fn loop_close_step(
    machine: &std::cell::RefCell<crate::loop_state::TurnMachine>,
    extensions: &crate::loop_state::LoopExtensions,
    session_id: &str,
    reason: Option<&str>,
) {
    let ctx = {
        let Ok(mut m) = machine.try_borrow_mut() else {
            return;
        };
        if !matches!(
            m.phase(),
            crate::loop_state::LoopPhase::Request
                | crate::loop_state::LoopPhase::Streaming
                | crate::loop_state::LoopPhase::ToolBatch
        ) {
            return;
        }
        let ctx = crate::loop_state::StepContext {
            turn: m.turn(),
            step: m.step(),
            session_id: session_id.to_string(),
        };
        let _ = m.end_step(reason);
        ctx
    };
    extensions.notify_step_end(&ctx, reason);
}

/// Turn-end reason derived from the loop's settled outcome / claim.
pub(super) fn loop_turn_end_reason(
    outcome: &TurnOutcome,
    claim: &Terminal,
    ended_by: &str,
    cancelled: bool,
    turn_timeout: Option<&str>,
    blocked_reason: Option<&str>,
) -> crate::loop_state::TurnEndReason {
    use crate::loop_state::TurnEndReason;
    if ended_by == "blocked" {
        return TurnEndReason::Blocked {
            reason: blocked_reason.unwrap_or("").to_string(),
        };
    }
    if cancelled || ended_by == "cancel" {
        return TurnEndReason::Aborted {
            reason: "user".to_string(),
        };
    }
    if ended_by == "timeout" {
        return TurnEndReason::Aborted {
            reason: turn_timeout.unwrap_or("timeout").to_string(),
        };
    }
    if let Terminal::Failed { stage, cause } = claim {
        // A guard / cap stop (NeedsInput) is not a terminal failure; a real
        // failed claim is recorded as a structured error ending.
        return TurnEndReason::Error {
            code: if stage.is_empty() {
                "turn_failed".to_string()
            } else {
                stage.clone()
            },
            message: cause.clone(),
        };
    }
    let _ = outcome;
    TurnEndReason::Completed
}

impl Drop for SessionEndGuard {
    fn drop(&mut self) {
        let _ = self
            .engine
            .run(crate::hooks::HookEvent::SessionEnd, "", &self.payload);
    }
}

/// v1.4: wall-clock milliseconds since the epoch, for `HookContext::now_ms`.
///
/// The hook runtime has no clock of its own on purpose (see its module docs):
/// the caller supplies the time, which keeps the runtime's budget accounting
/// deterministic and testable.
pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

impl Drop for TurnEndGuard {
    fn drop(&mut self) {
        let Some(runtime) = &self.runtime else { return };
        let report = runtime.run(crate::hooks_runtime::HookPoint::TurnEnd, &self.ctx);
        for failure in &report.failures {
            tracing::warn!(
                hook = %failure.hook,
                error = %failure.error,
                timed_out = failure.timed_out,
                "turn_end hook failed; the turn is already over"
            );
        }
    }
}
