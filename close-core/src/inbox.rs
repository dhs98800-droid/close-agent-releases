//! Durable agent inbox: followup / steer / inject queues.
//!
//! Mirrors reference's `ReactLoopInbox` and inbox projection
//! (`packages/core/agent-loop/src/inbox.ts`, `docs/subsystems/core.md`):
//!
//! * **followup** — append to the `next-turn` queue and wake the driver. The
//!   message opens (or joins) a future turn.
//! * **steer** — append to the `next-step` queue and wake the driver. The
//!   message is claimed at the very next step boundary inside the running turn.
//! * **inject** — append to the `next-step` queue WITHOUT waking. It waits for
//!   an existing wake (or the serial `turn-stopping` hook, which runs while the
//!   turn is still open and is the documented "turn-end injection" path).
//!
//! Every mutation is recorded as one normalized `agent/inbox/spliced` record in
//! the durable [LoopLogSink]. Claiming removes messages with **no** outcome
//! (so they become `pending` claims that [AgentInbox::return_claims] can put
//! back before `turn/end` settles); cancellation carries `outcome: canceled`
//! and emits `Discarded`. Message ids are unique across both queues.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::loop_log::{CheckpointStore, LoopCheckpoint, LoopLogSink, LoopRecord};

/// Which pending queue a message belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InboxTarget {
    NextTurn,
    NextStep,
}

impl InboxTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NextTurn => "next-turn",
            Self::NextStep => "next-step",
        }
    }
}

/// One queued user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxMessage {
    pub id: String,
    pub text: String,
    /// Origin tag: "user", "steer", "inject", "hook", "turn-stopping", ...
    #[serde(default)]
    pub source: String,
}

impl InboxMessage {
    pub fn new(text: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            text: text.into(),
            source: source.into(),
        }
    }
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }
}

/// Live inbox notification (mirrors `agent/inbox/*` live events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxEvent {
    Inserted {
        target: InboxTarget,
        message: InboxMessage,
    },
    Claimed {
        message: InboxMessage,
        turn: u64,
    },
    Discarded {
        message: InboxMessage,
    },
}

/// Inbox mutation refused (duplicate id, invalid splice).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxError {
    DuplicateId(String),
    AlreadyPending(String),
}

impl fmt::Display for InboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId(id) => write!(f, "message \"{id}\" appears twice in one splice"),
            Self::AlreadyPending(id) => write!(f, "message \"{id}\" is already pending"),
        }
    }
}

impl std::error::Error for InboxError {}

/// Observer callback for live inbox events.
pub type InboxObserver = Arc<dyn Fn(&InboxEvent) + Send + Sync>;
/// Wake callback: asks the driver to start / continue its loop.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxSnapshot {
    pub next_turn: Vec<InboxMessage>,
    pub next_step: Vec<InboxMessage>,
    #[serde(default)]
    pub pending_claims: Vec<InboxMessage>,
    #[serde(default)]
    pub interrupted_claims: Vec<InboxMessage>,
}

#[derive(Debug)]
struct Inner {
    next_turn: Vec<InboxMessage>,
    next_step: Vec<InboxMessage>,
    claim_pending: Vec<InboxMessage>,
    claim_interrupted: Vec<InboxMessage>,
    claim_discarded: bool,
}

/// Durable inbox shared by the loop driver and its callers.
pub struct AgentInbox {
    inner: Mutex<Inner>,
    log: Arc<dyn LoopLogSink>,
    observer: Mutex<Option<InboxObserver>>,
    wake: Mutex<Option<WakeFn>>,
    wakes: AtomicU64,
    /// v4.0.0 (P2-6): optional checkpoint store + session id so every inbox
    /// mutation is durably projected into the loop checkpoint (reference durable
    /// inbox semantics).
    persistence: Mutex<Option<(Arc<dyn CheckpointStore>, String)>>,
}

impl AgentInbox {
    pub fn new(log: Arc<dyn LoopLogSink>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_turn: Vec::new(),
                next_step: Vec::new(),
                claim_pending: Vec::new(),
                claim_interrupted: Vec::new(),
                claim_discarded: false,
            }),
            log,
            observer: Mutex::new(None),
            wake: Mutex::new(None),
            wakes: AtomicU64::new(0),
            persistence: Mutex::new(None),
        }
    }

    /// v4.0.0 (P2-6): bind this inbox to a checkpoint store so queued input
    /// survives a process crash and is re-delivered after resume.
    pub fn attach_persistence(&self, store: Arc<dyn CheckpointStore>, session_id: impl Into<String>) {
        *self.persistence.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((store, session_id.into()));
    }

    /// Project the current queues into the bound checkpoint store (no-op when
    /// no persistence is attached). Preserves the machine's turn/step fields
    /// already stored in the checkpoint.
    pub fn persist_current(&self) {
        let bound = self
            .persistence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some((store, session_id)) = bound else { return };
        let mut cp = store.load().unwrap_or_default();
        cp.session_id = session_id;
        self.fill_checkpoint(&mut cp);
        cp.updated_at_ms = crate::loop_state::now_ms();
        store.save(&cp);
    }

    /// Fill the id lists AND the full message snapshot into one checkpoint.
    pub fn fill_checkpoint(&self, checkpoint: &mut LoopCheckpoint) {
        let snap = self.snapshot();
        checkpoint.next_turn = snap.next_turn.iter().map(|m| m.id.clone()).collect();
        checkpoint.next_step = snap.next_step.iter().map(|m| m.id.clone()).collect();
        checkpoint.pending_claims = snap.pending_claims.iter().map(|m| m.id.clone()).collect();
        checkpoint.interrupted_claims =
            snap.interrupted_claims.iter().map(|m| m.id.clone()).collect();
        checkpoint.inbox_snapshot = snap;
    }

    /// Install the live event observer (at most one; replaces the previous).
    pub fn set_observer(&self, observer: InboxObserver) {
        *self.observer.lock().unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    /// Install the driver wake callback.
    pub fn set_wake(&self, wake: WakeFn) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    }

    /// How many wake requests were delivered (tests / diagnostics).
    pub fn wake_count(&self) -> u64 {
        self.wakes.load(Ordering::Relaxed)
    }

    fn notify(&self, event: &InboxEvent) {
        if let Some(observer) = self.observer.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            observer(event);
        }
    }

    fn wake_driver(&self) {
        self.wakes.fetch_add(1, Ordering::Relaxed);
        if let Some(wake) = self.wake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            wake();
        }
    }

    /// Queue prompts awaiting individual turns.
    pub fn next_turn(&self) -> Vec<InboxMessage> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).next_turn.clone()
    }

    /// Input awaiting the next step boundary.
    pub fn next_step(&self) -> Vec<InboxMessage> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).next_step.clone()
    }

    pub fn pending_claims(&self) -> Vec<InboxMessage> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).claim_pending.clone()
    }

    pub fn interrupted_claims(&self) -> Vec<InboxMessage> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).claim_interrupted.clone()
    }

    /// Whether either pending-message list contains work.
    pub fn has_pending(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !inner.next_turn.is_empty() || !inner.next_step.is_empty()
    }

    /// Whether there is any queued or claimed input at all.
    pub fn is_empty(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_turn.is_empty()
            && inner.next_step.is_empty()
            && inner.claim_pending.is_empty()
            && inner.claim_interrupted.is_empty()
    }

    /// Append to `next-turn` and wake (a followup prompt).
    pub fn followup(&self, text: impl Into<String>) -> InboxMessage {
        let msg = InboxMessage::new(text, "followup");
        let _ = self.splice(InboxTarget::NextTurn, usize::MAX, 0, vec![msg.clone()], true);
        self.wake_driver();
        msg
    }

    /// Append to `next-step` and wake (steer the running turn).
    pub fn steer(&self, text: impl Into<String>) -> InboxMessage {
        let msg = InboxMessage::new(text, "steer");
        let _ = self.splice(InboxTarget::NextStep, usize::MAX, 0, vec![msg.clone()], true);
        self.wake_driver();
        msg
    }

    /// Append to `next-step` WITHOUT waking (injected context waits for wake).
    pub fn inject(&self, text: impl Into<String>) -> InboxMessage {
        let msg = InboxMessage::new(text, "inject");
        let _ = self.splice(InboxTarget::NextStep, usize::MAX, 0, vec![msg.clone()], true);
        msg
    }

    /// Append one message to a pending list without waking (hook/turn-stopping).
    pub fn append(&self, target: InboxTarget, message: InboxMessage) -> Result<(), InboxError> {
        self.splice(target, usize::MAX, 0, vec![message], true).map(|_| ())
    }

    /// Prepend one message to a pending list.
    pub fn prepend(&self, target: InboxTarget, message: InboxMessage) -> Result<(), InboxError> {
        self.splice(target, 0, 0, vec![message], true).map(|_| ())
    }

    /// reference `send(message, target, wakeup)`: waking input cannot join an aborted
    /// activity, so `wake_after_abort` reroutes it to `next-turn`.
    pub fn send(
        &self,
        message: InboxMessage,
        target: InboxTarget,
        wakeup: bool,
        wake_after_abort: bool,
    ) -> Result<(), InboxError> {
        let resolved = if wakeup && wake_after_abort {
            InboxTarget::NextTurn
        } else {
            target
        };
        self.splice(resolved, usize::MAX, 0, vec![message], true).map(|_| ())?;
        if wakeup {
            self.wake_driver();
        }
        Ok(())
    }

    /// Remove and return the complete batch proposed for one step.
    ///
    /// `NextTurn` also consumes one queued turn prompt; `NextStep` claims only
    /// next-step input. Claimed messages become `pending` claims so an aborted
    /// turn can return them to the queue head before `turn/end` settles.
    pub fn claim(&self, target: InboxTarget, turn: u64) -> Vec<InboxMessage> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.claim_discarded = false;
        let mut claimed = Vec::new();
        let step_removed: Vec<InboxMessage> = inner.next_step.drain(..).collect();
        if !step_removed.is_empty() {
            self.log_splice("next-step", 0, step_removed.len(), &[], None);
            claimed.extend(step_removed);
        }
        if target == InboxTarget::NextTurn && !inner.next_turn.is_empty() {
            let first = inner.next_turn.remove(0);
            self.log_splice("next-turn", 0, 1, &[], None);
            claimed.push(first);
        }
        if !claimed.is_empty() {
            inner.claim_pending.extend(claimed.iter().cloned());
        }
        let claimed_clone = claimed.clone();
        drop(inner);
        for message in &claimed_clone {
            self.notify(&InboxEvent::Claimed {
                message: message.clone(),
                turn,
            });
        }
        self.persist_current();
        claimed_clone
    }

    /// Settle the pending claim once its step started (reference's `step/start`
    /// projection clears `claim.pending`): delivered input is no longer
    /// eligible to be returned to the queue head.
    pub fn settle_claims(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .claim_pending
            .clear();
        self.persist_current();
    }

    /// Return the batch claimed for an unopened step to the `next-turn` head
    /// when the turn ends before `step/start`, unless [Self::clear] discarded it.
    pub fn return_claims(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.claim_discarded {
            return;
        }
        let pending = std::mem::take(&mut inner.claim_pending);
        if pending.is_empty() {
            return;
        }
        let queued: std::collections::HashSet<String> = inner
            .next_turn
            .iter()
            .chain(inner.next_step.iter())
            .map(|m| m.id.clone())
            .collect();
        let to_return: Vec<InboxMessage> = pending
            .into_iter()
            .filter(|m| !queued.contains(&m.id))
            .collect();
        if to_return.is_empty() {
            return;
        }
        let ids: Vec<String> = to_return.iter().map(|m| m.id.clone()).collect();
        inner.next_turn.splice(0..0, to_return);
        self.log_splice("next-turn", 0, 0, &ids, None);
        drop(inner);
        self.persist_current();
    }

    /// Return the claim an interrupted turn left for an unopened step; a no-op
    /// after a completed turn.
    pub fn restore_interrupted(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let interrupted = std::mem::take(&mut inner.claim_interrupted);
        if interrupted.is_empty() {
            return;
        }
        let queued: std::collections::HashSet<String> = inner
            .next_turn
            .iter()
            .chain(inner.next_step.iter())
            .map(|m| m.id.clone())
            .collect();
        let to_return: Vec<InboxMessage> = interrupted
            .into_iter()
            .filter(|m| !queued.contains(&m.id))
            .collect();
        let ids: Vec<String> = to_return.iter().map(|m| m.id.clone()).collect();
        inner.next_turn.splice(0..0, to_return);
        self.log_splice("next-turn", 0, 0, &ids, None);
        drop(inner);
        self.persist_current();
    }

    /// Durably cancel all pending input, clearing next-step before next-turn.
    pub fn clear(&self) {
        let (discarded, logs) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.claim_discarded = true;
            let mut discarded = Vec::new();
            let mut logs = Vec::new();
            let step_len = inner.next_step.len();
            let removed_step: Vec<InboxMessage> = inner.next_step.drain(..).collect();
            if step_len > 0 {
                logs.push(("next-step", 0usize, step_len, Some("canceled")));
                discarded.extend(removed_step);
            }
            let turn_len = inner.next_turn.len();
            let removed_turn: Vec<InboxMessage> = inner.next_turn.drain(..).collect();
            if turn_len > 0 {
                logs.push(("next-turn", 0usize, turn_len, Some("canceled")));
                discarded.extend(removed_turn);
            }
            (discarded, logs)
        };
        for (target, start, count, outcome) in logs {
            self.log_splice(target, start, count, &[], outcome);
        }
        for message in discarded {
            self.notify(&InboxEvent::Discarded { message });
        }
        self.persist_current();
    }

    /// Replace one pending message in place. Returns whether it was pending.
    pub fn replace(&self, message_id: &str, new_message: InboxMessage) -> Result<bool, InboxError> {
        let location = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            locate(&inner, message_id)
        };
        let Some((target, index)) = location else {
            return Ok(false);
        };
        self.splice(target, index, 1, vec![new_message], true)?;
        Ok(true)
    }

    /// Remove one pending message. Returns whether it was pending.
    pub fn remove(&self, message_id: &str) -> bool {
        let location = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            locate(&inner, message_id)
        };
        let Some((target, index)) = location else {
            return false;
        };
        self.splice(target, index, 1, Vec::new(), true)
            .map(|removed| !removed.is_empty())
            .unwrap_or(false)
    }

    /// Standard splice semantics, durably recorded as one normalized splice.
    ///
    /// `discard_removed = true` marks removals with `outcome: canceled` and
    /// emits `Discarded`. `false` records a claim (removal without outcome).
    pub fn splice(
        &self,
        target: InboxTarget,
        start: usize,
        delete_count: usize,
        inserted: Vec<InboxMessage>,
        discard_removed: bool,
    ) -> Result<Vec<InboxMessage>, InboxError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let queue_len = match target {
            InboxTarget::NextTurn => inner.next_turn.len(),
            InboxTarget::NextStep => inner.next_step.len(),
        };
        let actual_start = if start == usize::MAX {
            queue_len
        } else {
            start.min(queue_len)
        };
        let actual_delete = delete_count.min(queue_len - actual_start);
        if actual_delete == 0 && inserted.is_empty() {
            return Ok(Vec::new());
        }
        // Reject duplicate ids inside the inserted batch and against the queues
        // that remain after the removal.
        let mut seen = std::collections::HashSet::new();
        for m in &inserted {
            if !seen.insert(m.id.clone()) {
                return Err(InboxError::DuplicateId(m.id.clone()));
            }
        }
        let remaining: Vec<&InboxMessage> = match target {
            InboxTarget::NextTurn => inner
                .next_turn
                .iter()
                .enumerate()
                .filter(|(i, _)| *i < actual_start || *i >= actual_start + actual_delete)
                .map(|(_, m)| m)
                .collect(),
            InboxTarget::NextStep => inner
                .next_step
                .iter()
                .enumerate()
                .filter(|(i, _)| *i < actual_start || *i >= actual_start + actual_delete)
                .map(|(_, m)| m)
                .collect(),
        };
        let other_queue = match target {
            InboxTarget::NextTurn => &inner.next_step,
            InboxTarget::NextStep => &inner.next_turn,
        };
        for m in inserted.iter() {
            if remaining.iter().any(|q| q.id == m.id) || other_queue.iter().any(|q| q.id == m.id) {
                return Err(InboxError::AlreadyPending(m.id.clone()));
            }
        }
        let inserted_ids: Vec<String> = inserted.iter().map(|m| m.id.clone()).collect();
        let removed: Vec<InboxMessage> = match target {
            InboxTarget::NextTurn => inner
                .next_turn
                .splice(actual_start..actual_start + actual_delete, inserted.iter().cloned())
                .collect(),
            InboxTarget::NextStep => inner
                .next_step
                .splice(actual_start..actual_start + actual_delete, inserted.iter().cloned())
                .collect(),
        };
        let outcome = if discard_removed && !removed.is_empty() {
            Some("canceled")
        } else {
            None
        };
        if outcome.is_none() && !removed.is_empty() {
            inner.claim_pending.extend(removed.iter().cloned());
        }
        if outcome.is_some() {
            // Inserted ids are not discarded (reference fold rule).
            let discarded_ids: std::collections::HashSet<&String> =
                removed.iter().map(|m| &m.id).collect();
            let _ = (discarded_ids, &inserted_ids);
        }
        let removed_clone = removed.clone();
        let inserted_clone = inserted.clone();
        drop(inner);
        self.log_splice(
            target.as_str(),
            actual_start,
            removed_clone.len(),
            &inserted_ids,
            outcome,
        );
        if outcome.is_some() {
            for message in &removed_clone {
                self.notify(&InboxEvent::Discarded {
                    message: message.clone(),
                });
            }
        }
        for message in &inserted_clone {
            self.notify(&InboxEvent::Inserted {
                target,
                message: message.clone(),
            });
        }
        self.persist_current();
        Ok(removed_clone)
    }

    fn log_splice(
        &self,
        target: &str,
        start: usize,
        removed_count: usize,
        inserted: &[String],
        outcome: Option<&str>,
    ) {
        self.log.append(LoopRecord::InboxSpliced {
            target: target.to_string(),
            start,
            removed_count,
            inserted: inserted.to_vec(),
            outcome: outcome.map(|s| s.to_string()),
        });
    }

    /// Snapshot for persistence / inspection.
    pub fn snapshot(&self) -> InboxSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        InboxSnapshot {
            next_turn: inner.next_turn.clone(),
            next_step: inner.next_step.clone(),
            pending_claims: inner.claim_pending.clone(),
            interrupted_claims: inner.claim_interrupted.clone(),
        }
    }

    /// Restore queues and claims from a snapshot (checkpoint resume).
    pub fn restore_snapshot(&self, snapshot: InboxSnapshot) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_turn = snapshot.next_turn;
        inner.next_step = snapshot.next_step;
        inner.claim_pending = snapshot.pending_claims;
        inner.claim_interrupted = snapshot.interrupted_claims;
        inner.claim_discarded = false;
    }

    /// Persist this inbox into a [LoopCheckpoint] built from the live machine
    /// position; called by the agent after every mutation/transition.
    pub fn persist_into(
        &self,
        store: &dyn CheckpointStore,
        session_id: &str,
        mut checkpoint: LoopCheckpoint,
    ) {
        checkpoint.session_id = session_id.to_string();
        self.fill_checkpoint(&mut checkpoint);
        checkpoint.updated_at_ms = crate::loop_state::now_ms();
        store.save(&checkpoint);
    }
}

fn locate(inner: &Inner, message_id: &str) -> Option<(InboxTarget, usize)> {
    if let Some(index) = inner.next_turn.iter().position(|m| m.id == message_id) {
        return Some((InboxTarget::NextTurn, index));
    }
    if let Some(index) = inner.next_step.iter().position(|m| m.id == message_id) {
        return Some((InboxTarget::NextStep, index));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_log::MemoryLoopLog;

    fn inbox() -> (AgentInbox, MemoryLoopLog) {
        let log = MemoryLoopLog::new();
        (AgentInbox::new(Arc::new(log.clone())), log)
    }

    #[test]
    fn followup_steer_inject_route_to_the_right_queue_and_wake_only_when_asked() {
        let (ib, _log) = inbox();
        ib.followup("later prompt");
        ib.steer("change course");
        ib.inject("quiet context");
        let wakes = Arc::new(AtomicU64::new(0));
        let w = wakes.clone();
        ib.set_wake(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }));
        ib.followup("wake me");
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        ib.steer("wake me too");
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        ib.inject("no wake");
        assert_eq!(wakes.load(Ordering::Relaxed), 2, "inject must not wake the driver");

        let turn: Vec<String> = ib.next_turn().into_iter().map(|m| m.text).collect();
        let step: Vec<String> = ib.next_step().into_iter().map(|m| m.text).collect();
        assert_eq!(turn, vec!["later prompt", "wake me"]);
        assert_eq!(step, vec!["change course", "quiet context", "wake me too", "no wake"]);
    }

    #[test]
    fn claim_next_turn_takes_all_next_step_then_one_queued_turn() {
        let (ib, log) = inbox();
        ib.inject("s1");
        ib.steer("s2");
        let _t1 = ib.followup("t1");
        let t2 = ib.followup("t2");
        let claimed = ib.claim(InboxTarget::NextTurn, 7);
        let texts: Vec<&str> = claimed.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["s1", "s2", "t1"]);
        assert_eq!(ib.next_turn(), vec![t2.clone()]);
        assert!(ib.next_step().is_empty());
        assert_eq!(ib.pending_claims().len(), 3);
        // durable splices: one step removal (both), one turn removal, no outcome.
        let snap = log.snapshot();
        let splices: Vec<&LoopRecord> = snap
            .iter()
            .filter(|r| matches!(r, LoopRecord::InboxSpliced { .. }))
            .collect();
        assert!(splices
            .iter()
            .any(|r| matches!(r, LoopRecord::InboxSpliced { target, removed_count: 2, outcome: None, .. } if target == "next-step")));
    }

    #[test]
    fn claim_next_step_never_consumes_a_queued_turn() {
        let (ib, _) = inbox();
        ib.followup("turn");
        ib.steer("step");
        let claimed = ib.claim(InboxTarget::NextStep, 1);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].text, "step");
        assert_eq!(ib.next_turn().len(), 1);
    }

    #[test]
    fn return_claims_prepends_back_unless_cleared() {
        let (ib, _) = inbox();
        ib.followup("t");
        let m1 = ib.steer("claimed");
        let claimed = ib.claim(InboxTarget::NextTurn, 1);
        assert_eq!(claimed.len(), 2);
        ib.return_claims();
        let turn: Vec<String> = ib.next_turn().into_iter().map(|m| m.text).collect();
        assert_eq!(turn, vec!["claimed", "t"]);
        assert!(ib.pending_claims().is_empty());
        // Returning twice must not duplicate.
        ib.return_claims();
        assert_eq!(ib.next_turn().len(), 2);

        // clear() discards the claimed batch: return_claims is a no-op after it.
        // One NextTurn claim consumes only the head turn prompt; the other
        // turn prompt stays queued until clear discards it.
        let claimed2 = ib.claim(InboxTarget::NextTurn, 2);
        assert_eq!(claimed2.len(), 1);
        ib.clear();
        assert!(!ib.has_pending());
        assert!(ib.pending_claims().len() == 1, "claim stays settled until turn/end");
        ib.return_claims();
        assert!(!ib.has_pending(), "a cleared claim is never returned to the queue");
        let _ = m1;
    }

    #[test]
    fn clear_emits_discarded_for_next_step_first_then_next_turn() {
        let (ib, log) = inbox();
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        ib.set_observer(Arc::new(move |e| {
            ev.lock().unwrap().push(format!("{e:?}"));
        }));
        ib.followup("t");
        ib.steer("s");
        ib.clear();
        let discarded: Vec<String> = log
            .snapshot()
            .iter()
            .filter_map(|r| match r {
                LoopRecord::InboxSpliced {
                    target, outcome, ..
                } if outcome.as_deref() == Some("canceled") => Some(target.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(discarded, vec!["next-step", "next-turn"]);
        let ev = events.lock().unwrap();
        let discarded_events: Vec<&String> = ev.iter().filter(|e| e.contains("Discarded")).collect();
        assert_eq!(discarded_events.len(), 2);
        assert!(discarded_events[0].contains("next-step") || discarded_events[0].contains("steer"));
        assert!(discarded_events[0].contains("s"));
        assert!(discarded_events[1].contains("t"));
    }

    #[test]
    fn restore_interrupted_only_restores_the_interrupted_claim() {
        let (ib, _) = inbox();
        ib.followup("pending claim");
        let _ = ib.claim(InboxTarget::NextTurn, 1);
        ib.restore_interrupted();
        assert!(ib.next_turn().is_empty(), "pending claim is not an interrupted claim");
        let mut snap = ib.snapshot();
        snap.interrupted_claims = vec![InboxMessage::new("interrupted", "steer").with_id("i1")];
        ib.restore_snapshot(snap);
        ib.restore_interrupted();
        assert_eq!(ib.next_turn()[0].text, "interrupted");
        assert!(ib.interrupted_claims().is_empty());
    }

    #[test]
    fn replace_remove_and_duplicate_ids_are_handled() {
        let (ib, _) = inbox();
        let a = ib.followup("a");
        let b = ib.steer("b");
        let replacement = InboxMessage::new("A2", "edit").with_id(a.id.clone());
        assert!(ib.replace(&a.id, replacement).unwrap());
        assert_eq!(ib.next_turn()[0].text, "A2");
        assert!(ib.remove(&b.id));
        assert!(ib.next_step().is_empty());
        assert!(!ib.remove("missing"));
        // Duplicate id inserted twice is refused.
        let dup = InboxMessage::new("x", "s").with_id("dup");
        let err = ib
            .splice(InboxTarget::NextStep, usize::MAX, 0, vec![dup.clone(), dup], true)
            .unwrap_err();
        assert!(matches!(err, InboxError::DuplicateId(_)));
        // An id already pending in another queue is refused too.
        let again = InboxMessage::new("y", "s").with_id(ib.next_turn()[0].id.clone());
        let err = ib
            .splice(InboxTarget::NextStep, usize::MAX, 0, vec![again], true)
            .unwrap_err();
        assert!(matches!(err, InboxError::AlreadyPending(_)));
    }

    #[test]
    fn waking_after_abort_reroutes_to_next_turn() {
        let (ib, _) = inbox();
        let msg = InboxMessage::new("late", "steer");
        ib.send(msg, InboxTarget::NextStep, true, true).unwrap();
        assert!(ib.next_step().is_empty());
        assert_eq!(ib.next_turn()[0].text, "late");
        assert!(ib.wake_count() >= 1);
    }
}
