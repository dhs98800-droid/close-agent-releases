//! Protocol-level tool approval, with a fail-closed expiry.
//!
//! The clock is injected, so "expired means deny" is deterministic and testable
//! without sleeping. A second answer is [RespondOutcome::Duplicate]: it changes
//! nothing and is not an error, because a UI may retry a click.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The user's answer to a protocol-level approval request.
///
/// `allow_always` is the "stop asking for this tool in this session" answer; it is
/// carried on the wire even when a front end chooses to treat it like
/// `allow_once`, because the kernel decides what "always" means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

impl ApprovalDecision {
    pub fn is_allow(self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowAlways)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowAlways => "allow_always",
            Self::Deny => "deny",
        }
    }
}

/// One approval that is waiting for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    /// The approval id echoed by `approval_response` and every ack.
    pub id: String,
    /// The turn that will continue (or fail) with the answer.
    pub turn_id: String,
    /// Tool name, for the UI row.
    pub tool: String,
    /// Unix milliseconds after which the answer is `deny`.
    pub expires_at: u64,
    /// The answer, once one was recorded.
    pub decision: Option<ApprovalDecision>,
}

/// What [ApprovalBroker::respond] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RespondOutcome {
    /// The first answer was recorded; the handler should act on it.
    Recorded(ApprovalDecision),
    /// The approval was already answered; nothing changed.
    Duplicate(ApprovalDecision),
    Expired,
    Unknown,
}

/// The pending-approval table.
///
/// Bounded in practice by the number of tools a turn may call concurrently; a
/// caller that keeps records forever should sweep with [Self::expire].
#[derive(Clone, Debug, Default)]
pub struct ApprovalBroker {
    pending: BTreeMap<String, PendingApproval>,
}

impl ApprovalBroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an approval request. Returns `false` when the id is already used;
    pub fn request(
        &mut self,
        id: impl Into<String>,
        turn_id: impl Into<String>,
        tool: impl Into<String>,
        now_ms: u64,
        ttl_ms: u64,
    ) -> bool {
        let id = id.into();
        if id.trim().is_empty() || self.pending.contains_key(&id) {
            return false;
        }
        self.pending.insert(
            id.clone(),
            PendingApproval {
                id,
                turn_id: turn_id.into(),
                tool: tool.into(),
                expires_at: now_ms.saturating_add(ttl_ms),
                decision: None,
            },
        );
        true
    }

    /// Record an answer.
    ///
    /// `now_ms` decides expiry: at or after `expires_at` the answer is forced to
    /// [ApprovalDecision::Deny] and reported as [RespondOutcome::Expired]. A
    /// second answer to an already-decided approval is [RespondOutcome::Duplicate]
    pub fn respond(
        &mut self,
        id: &str,
        decision: ApprovalDecision,
        now_ms: u64,
    ) -> RespondOutcome {
        let Some(record) = self.pending.get_mut(id) else {
            return RespondOutcome::Unknown;
        };
        if let Some(recorded) = record.decision {
            return RespondOutcome::Duplicate(recorded);
        }
        if now_ms >= record.expires_at {
            record.decision = Some(ApprovalDecision::Deny);
            return RespondOutcome::Expired;
        }
        record.decision = Some(decision);
        RespondOutcome::Recorded(decision)
    }

    /// Deny every approval whose deadline has passed, and report the ones this
    pub fn expire(&mut self, now_ms: u64) -> Vec<PendingApproval> {
        let mut expired = Vec::new();
        for record in self.pending.values_mut() {
            if record.decision.is_none() && now_ms >= record.expires_at {
                record.decision = Some(ApprovalDecision::Deny);
                expired.push(record.clone());
            }
        }
        expired
    }

    /// Forget every approval belonging to a finished turn.
    ///
    /// Without this the map only ever grew, and a turn that reused an id got the
    /// previous turn's answer back as [RespondOutcome::Duplicate] (SRV-004).
    /// Returns how many records were reclaimed.
    pub fn finish_turn(&mut self, turn_id: &str) -> usize {
        let before = self.pending.len();
        self.pending.retain(|_, record| record.turn_id != turn_id);
        before - self.pending.len()
    }

    pub fn decision_of(&self, id: &str) -> Option<ApprovalDecision> {
        self.pending.get(id).and_then(|record| record.decision)
    }

    pub fn pending_len(&self) -> usize {
        self.pending
            .values()
            .filter(|record| record.decision.is_none())
            .count()
    }

}

/// A stable, dependency-free digest of a tool call's serialized arguments.
///
/// The wire carries a digest rather than the arguments: a front end that needs the
/// payload asks the kernel, and a log line stays short. FNV-1a 64 is not a
/// cryptographic hash and does not need to be; it only has to be stable across
pub fn args_digest(args: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in args.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64:{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_answer_wins_and_the_deadline_denies() {
        let mut broker = ApprovalBroker::new();
        broker.request("a1", "t1", "run_shell", 0, 100);
        assert_eq!(
            broker.respond("a1", ApprovalDecision::AllowOnce, 10),
            RespondOutcome::Recorded(ApprovalDecision::AllowOnce)
        );
        assert_eq!(
            broker.respond("a1", ApprovalDecision::Deny, 11),
            RespondOutcome::Duplicate(ApprovalDecision::AllowOnce)
        );
        broker.request("a2", "t1", "run_shell", 100, 50);
        assert_eq!(
            broker.respond("a2", ApprovalDecision::AllowOnce, 150),
            RespondOutcome::Expired
        );
        assert_eq!(broker.decision_of("a2"), Some(ApprovalDecision::Deny));
    }

    #[test]
    fn the_args_digest_is_stable_and_distinguishes_payloads() {
        let one = args_digest("{\"command\":\"ls\"}");
        assert_eq!(one, args_digest("{\"command\":\"ls\"}"));
        assert_ne!(one, args_digest("{\"command\":\"rm -rf /\"}"));
        assert_eq!(one.len(), "fnv1a64:".len() + 16);
    }
}
