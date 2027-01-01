use super::*;

impl AgentPhase {
    /// `true` while the loop is still working.
    pub fn is_running(self) -> bool {
        matches!(
            self,
            AgentPhase::Requesting
                | AgentPhase::Dispatching
                | AgentPhase::Executing
                | AgentPhase::Collecting
                | AgentPhase::Verdict
        )
    }

    /// A short, stable, machine-readable name (used by the GUI and by
    /// `/api/state`).
    pub fn as_str(self) -> &'static str {
        match self {
            AgentPhase::Idle => "idle",
            AgentPhase::Requesting => "requesting",
            AgentPhase::Dispatching => "dispatching",
            AgentPhase::Executing => "executing",
            AgentPhase::Collecting => "collecting",
            AgentPhase::Verdict => "verdict",
            AgentPhase::Settled => "settled",
            AgentPhase::Failed => "failed",
            AgentPhase::Cancelled => "cancelled",
            AgentPhase::Exhausted => "exhausted",
        }
    }
}

impl TurnBuffer {
    /// Discard everything streamed so far. Called on `StreamChunk::reset()`
    /// and before every retry attempt.
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.tool_calls.clear();
        self.reasoning.clear();
        self.thinking_blocks.clear();
        self.finish_reason = None;
    }

    /// Remove duplicate tool calls (same `tool_call_id`) while preserving
    /// order. A provider that reuses an id across chunks would otherwise make
    /// the assistant message declare the same call twice.
    pub(super) fn dedupe_tool_calls(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.tool_calls.retain(|c| seen.insert(c.id.clone()));
    }
}

impl NoProgressGuard {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// v3.0.6: the loop ledger just told the model something it did not know
    /// (how many times the road was tried, and what else it could do). That
    /// round is not "no progress" any more — the information state changed —
    /// so the stall count restarts. Only the first two notices call this; after
    /// that the guard must still be able to converge (DeLoop §G.9 shows that
    /// neither a blocker nor a hard stop fixes the policy, so the bound exists
    /// to protect the context, not to pretend the loop was solved).
    pub(crate) fn note_intervention(&mut self) {
        self.stalled = 0;
        self.hinted = true;
    }

    /// Feed one finished round in. `duplicate_calls` counts calls whose
    /// `(tool, args)` pair already appeared earlier in this turn.
    pub(crate) fn observe(
        &mut self,
        mutated: bool,
        visible_chars: usize,
        duplicate_calls: usize,
        total_calls: usize,
    ) -> RoundAction {
        // v5.3.1 (B-05): only a round with NO visible text is "no output".
        // A non-empty short answer is visible output; the no-DONE contract is
        // handled by the short-reply settle in run_loop, never by claiming the
        // model was silent.
        let unproductive = !mutated
            && visible_chars == 0
            && (total_calls == 0 || duplicate_calls == total_calls);

        if !unproductive {
            self.stalled = 0;
            return RoundAction::Continue;
        }

        self.stalled += 1;

        if self.stalled >= NO_PROGRESS_ROUNDS {
            return RoundAction::Settle;
        }
        // One nudge before closing: the model may simply have lost the thread.
        if !self.hinted {
            self.hinted = true;
            return RoundAction::Hint(
                "You are repeating the same tool calls without changing anything and without \
                 producing output. Stop repeating; either take a genuinely different action, or \
                 write your conclusion now and end with [DONE].",
            );
        }
        RoundAction::Continue
    }
}

impl Drop for Agent {
    /// v1.0.68: release the per-task cancel token when the task ends, so a
    /// later task that happens to reuse the id never inherits a stale token.
    fn drop(&mut self) {
        crate::process_registry::unregister_cancel_flag(&self.config.task_id);
    }
}
