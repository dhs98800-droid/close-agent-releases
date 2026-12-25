//! State shared across the connections of one session: the replay ring, the turn
//! registry and the approval table.
//!
//! It is in memory. A process restart loses it, and a restart is not a reconnect.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::approval::{ApprovalBroker, ApprovalDecision, PendingApproval, RespondOutcome};
use crate::ServerMessage;

/// The answer to [EventLog::since].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replay {
    /// The missing suffix, oldest first, with no duplicates.
    Events(Vec<ServerMessage>),
    /// The requested start was evicted; the client must rebuild from a snapshot.
    ResyncNeeded {
        /// The oldest sequence number still replayable for this turn.
        oldest_retained: u64,
    },
}

/// The bounded ring of turn events, per session.
#[derive(Clone, Debug)]
pub struct EventLog {
    capacity: usize,
    entries: VecDeque<ServerMessage>,
    /// Highest evicted seq per turn, so a gap is reported instead of hidden.
    evicted: HashMap<String, u64>,
}

impl EventLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: VecDeque::new(),
            evicted: HashMap::new(),
        }
    }

    /// Record one outgoing turn event. Protocol-level messages are not recorded:
    pub fn record(&mut self, message: &ServerMessage) {
        // seq 0 is reserved for protocol-level messages (including turn-scoped
        // errors the server stamps itself); replaying it would repeat it for
        // every from_seq and break "no duplicates".
        if message.turn_id().is_none() || !message.seq().is_some_and(|seq| seq > 0) {
            return;
        }
        if self.entries.len() >= self.capacity {
            if let Some(evicted) = self.entries.pop_front() {
                if let (Some(turn_id), Some(seq)) = (evicted.turn_id(), evicted.seq()) {
                    let slot = self.evicted.entry(turn_id.to_string()).or_insert(0);
                    *slot = (*slot).max(seq);
                }
            }
        }
        self.entries.push_back(message.clone());
    }

    pub fn since(&self, turn_id: &str, from_seq: u64) -> Replay {
        if let Some(&evicted_seq) = self.evicted.get(turn_id) {
            if from_seq < evicted_seq {
                return Replay::ResyncNeeded {
                    oldest_retained: evicted_seq + 1,
                };
            }
        }
        Replay::Events(
            self.entries
                .iter()
                .filter(|message| message.turn_id() == Some(turn_id))
                .filter(|message| message.seq().is_some_and(|seq| seq > from_seq))
                .cloned()
                .collect(),
        )
    }

    /// v3.0.3 B-07: the highest seq already recorded for a turn.
    ///
    /// The approval tick emits a terminal event on the SERVER's own initiative,
    /// so it cannot use the handler's TurnStream counter — it derives the next
    /// seq from the ring instead, which keeps the stream monotonic for a client
    /// that resumes.
    pub fn last_seq(&self, turn_id: &str) -> u64 {
        self.entries
            .iter()
            .rev()
            .find(|message| message.turn_id() == Some(turn_id))
            .and_then(|message| message.seq())
            .unwrap_or(0)
    }

    pub fn knows_turn(&self, turn_id: &str) -> bool {
        self.evicted.contains_key(turn_id)
            || self
                .entries
                .iter()
                .any(|message| message.turn_id() == Some(turn_id))
    }
}

/// Whether a turn is still running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnLifecycle {
    Running,
    Cancelling,
    Finished,
}

/// The answer to [TurnRegistry::begin].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeginOutcome {
    Fresh,
    Duplicate,
}

/// The answer to [TurnRegistry::cancel].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    First,
    Repeated,
    Finished,
    Unknown,
}

/// Turn ids this session has seen, and whether they are terminal.
#[derive(Clone, Debug, Default)]
pub struct TurnRegistry {
    turns: HashMap<String, TurnLifecycle>,
}

impl TurnRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(&mut self, turn_id: &str) -> BeginOutcome {
        match self.turns.get(turn_id) {
            Some(_) => BeginOutcome::Duplicate,
            None => {
                self.turns
                    .insert(turn_id.to_string(), TurnLifecycle::Running);
                BeginOutcome::Fresh
            }
        }
    }

    pub fn cancel(&mut self, turn_id: &str) -> CancelOutcome {
        match self.turns.get_mut(turn_id) {
            None => CancelOutcome::Unknown,
            Some(TurnLifecycle::Running) => {
                *self.turns.get_mut(turn_id).expect("just matched") = TurnLifecycle::Cancelling;
                CancelOutcome::First
            }
            Some(TurnLifecycle::Cancelling) => CancelOutcome::Repeated,
            Some(TurnLifecycle::Finished) => CancelOutcome::Finished,
        }
    }

    /// Mark a turn terminal. Returns `false` when it already was, which is how the
    pub fn finish(&mut self, turn_id: &str) -> bool {
        if self.turns.get(turn_id) == Some(&TurnLifecycle::Finished) {
            return false;
        }
        self.turns
            .insert(turn_id.to_string(), TurnLifecycle::Finished);
        true
    }

    pub fn knows(&self, turn_id: &str) -> bool {
        self.turns.contains_key(turn_id)
    }

}

/// Everything one session remembers between connections.
#[derive(Debug)]
pub struct SessionState {
    events: Mutex<EventLog>,
    turns: Mutex<TurnRegistry>,
    approvals: Mutex<ApprovalBroker>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new(1000)
    }
}

impl SessionState {
    pub fn new(ring_capacity: usize) -> Self {
        Self {
            events: Mutex::new(EventLog::new(ring_capacity)),
            turns: Mutex::new(TurnRegistry::new()),
            approvals: Mutex::new(ApprovalBroker::new()),
        }
    }

    pub fn record(&self, message: &ServerMessage) {
        self.events
            .lock()
            .expect("event log mutex poisoned")
            .record(message);
    }

    pub fn replay(&self, turn_id: &str, from_seq: u64) -> Replay {
        self.events
            .lock()
            .expect("event log mutex poisoned")
            .since(turn_id, from_seq)
    }

    pub fn log_knows_turn(&self, turn_id: &str) -> bool {
        self.events
            .lock()
            .expect("event log mutex poisoned")
            .knows_turn(turn_id)
    }

    pub fn begin_turn(&self, turn_id: &str) -> BeginOutcome {
        self.turns
            .lock()
            .expect("turn registry mutex poisoned")
            .begin(turn_id)
    }

    pub fn cancel_turn(&self, turn_id: &str) -> CancelOutcome {
        self.turns
            .lock()
            .expect("turn registry mutex poisoned")
            .cancel(turn_id)
    }

    /// Mark a turn terminal and reclaim its approvals.
    ///
    /// The approvals are dropped here rather than kept forever: the broker used
    /// to grow one entry per approval for the life of the process, and an id
    /// reused by a later turn was answered with the previous turn's decision
    /// (SRV-004). A turn that has finished owns no pending approval.
    pub fn finish_turn(&self, turn_id: &str) -> bool {
        self.approvals
            .lock()
            .expect("approval mutex poisoned")
            .finish_turn(turn_id);
        self.turns
            .lock()
            .expect("turn registry mutex poisoned")
            .finish(turn_id)
    }

    pub fn knows_turn(&self, turn_id: &str) -> bool {
        self.turns
            .lock()
            .expect("turn registry mutex poisoned")
            .knows(turn_id)
    }

    pub fn request_approval(
        &self,
        id: &str,
        turn_id: &str,
        tool: &str,
        now_ms: u64,
        ttl_ms: u64,
    ) -> bool {
        self.approvals
            .lock()
            .expect("approval mutex poisoned")
            .request(id, turn_id, tool, now_ms, ttl_ms)
    }

    pub fn respond_approval(
        &self,
        id: &str,
        decision: ApprovalDecision,
        now_ms: u64,
    ) -> RespondOutcome {
        self.approvals
            .lock()
            .expect("approval mutex poisoned")
            .respond(id, decision, now_ms)
    }

    pub fn approval_decision(&self, id: &str) -> Option<ApprovalDecision> {
        self.approvals
            .lock()
            .expect("approval mutex poisoned")
            .decision_of(id)
    }

    pub fn expire_approvals(&self, now_ms: u64) -> Vec<PendingApproval> {
        self.approvals
            .lock()
            .expect("approval mutex poisoned")
            .expire(now_ms)
    }

    /// v3.0.3 B-07: the seq the NEXT server-emitted terminal event uses.
    ///
    /// Taken from the event ring, so it follows whatever the handler already
    /// published for that turn. A turn with no events yet starts at 1.
    pub fn next_seq(&self, turn_id: &str) -> u64 {
        let log = self.events.lock().expect("event log mutex poisoned");
        log.last_seq(turn_id).saturating_add(1)
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentMode, TurnEndReason, TurnStream};

    fn turn_events(count: u64) -> Vec<ServerMessage> {
        let mut stream = TurnStream::new("t-1", AgentMode::Do);
        let mut events = vec![stream.turn_started().expect("start")];
        for index in 0..count {
            events.push(stream.delta(format!("chunk {index}")).expect("open"));
        }
        events.push(stream.finish(TurnEndReason::Completed).expect("open"));
        events
    }

    #[test]
    fn replay_returns_the_missing_suffix_and_eviction_resyncs() {
        let mut log = EventLog::new(5);
        for event in turn_events(10) {
            log.record(&event);
        }
        assert_eq!(
            log.since("t-1", 1),
            Replay::ResyncNeeded { oldest_retained: 8 }
        );
        let Replay::Events(events) = log.since("t-1", 10) else {
            panic!("the retained suffix is replayable");
        };
        let seqs: Vec<u64> = events.iter().filter_map(ServerMessage::seq).collect();
        assert_eq!(seqs, vec![11, 12], "no duplicates and no gaps");
    }

}
