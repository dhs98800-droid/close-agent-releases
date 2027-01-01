//! Event bus - publish/subscribe with topics

use flume::{Sender, Receiver};
use std::collections::HashMap;
use parking_lot::RwLock;
use uuid::Uuid;

/// Event topic (domain.entity.action)
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct Topic(String);

impl Topic {
    pub fn new(topic: impl Into<String>) -> Self {
        Self(topic.into())
    }
}

impl std::fmt::Display for Topic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An event published on the bus
#[derive(Clone, Debug)]
pub struct Event {
    pub id: Uuid,
    pub topic: Topic,
    pub payload: Vec<u8>,
    pub source: String,
}

impl Event {
    pub fn new(topic: impl Into<String>, payload: Vec<u8>, source: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            topic: Topic::new(topic),
            payload,
            source: source.into(),
        }
    }
}

/// Subscription handle
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Subscription(u64);

struct Subscriber {
    tx: Sender<Event>,
}

/// In-memory event bus
pub struct EventBus {
    subscribers: RwLock<HashMap<Topic, Vec<Subscriber>>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            subscribers: RwLock::new(HashMap::new()),
        }
    }

    /// Publish an event to all subscribers of the topic
    pub fn publish(&self, event: &Event) {
        // P2-82: a dropped receiver stayed in the table forever and its send
        // error was swallowed. Prune disconnected subscribers while sending.
        let mut subscribers = self.subscribers.write();
        if let Some(list) = subscribers.get_mut(&event.topic) {
            list.retain(|sub| sub.tx.send(event.clone()).is_ok());
        }
    }

    /// Subscribe to a topic; returns a receiver
    pub fn subscribe(&self, topic: impl Into<String>) -> Receiver<Event> {
        let (tx, rx) = flume::unbounded();
        self.subscribers.write().entry(Topic::new(topic)).or_default().push(Subscriber { tx });
        rx
    }

    /// Number of subscribers for a topic
    pub fn subscriber_count(&self, topic: impl Into<String>) -> usize {
        // P2-82: count only live receivers, not entries whose Receiver dropped.
        let subscribers = self.subscribers.read();
        subscribers
            .get(&Topic::new(topic))
            .map(|l| l.iter().filter(|s| !s.tx.is_disconnected()).count())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_delivers_to_subscriber() {
        let bus = EventBus::new();
        let rx = bus.subscribe("agent.task.started");

        let event = Event::new("agent.task.started", b"payload".to_vec(), "test");
        bus.publish(&event);

        let received = rx.try_recv().unwrap();
        assert_eq!(received.id, event.id);
        assert_eq!(received.payload, b"payload");
    }

    #[test]
    fn publish_ignores_unrelated_topics() {
        let bus = EventBus::new();
        let rx = bus.subscribe("a.b.c");
        let event = Event::new("x.y.z", vec![], "test");
        bus.publish(&event);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn multiple_subscribers_all_receive() {
        let bus = EventBus::new();
        let rx1 = bus.subscribe("topic");
        let rx2 = bus.subscribe("topic");
        assert_eq!(bus.subscriber_count("topic"), 2);

        bus.publish(&Event::new("topic", vec![42], "test"));
        assert!(rx1.try_recv().is_ok());
        assert!(rx2.try_recv().is_ok());
    }
}

// ===========================================================================
// v1.1 (P0 wiring, G) — the events the ReAct loop publishes.
// ===========================================================================
//
// The 1.1 contract is a WIRE contract: the frontend reads these objects as
// `{"type": ..., ...}` and nothing else. They are typed here (not built with
// `json!`) so the field names, their ORDER and the enum spellings cannot drift:
// serde writes struct fields in declaration order, and every enum is
// `snake_case`. Adding a field is therefore only allowed at the END of a
// variant, and a variant is never renamed.
//
// Nothing existing in this module is changed — the bus above is untouched.

use serde::Serialize;

use crate::context_budget::Pressure;
use crate::turn_outcome::{Evidence, Terminal};

/// Which side of a compaction round asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactReason {
    /// The budget crossed the threshold on its own.
    Auto,
    /// A caller asked for a fresh window.
    Manual,
}

/// The wire spelling of `Pressure`.
///
/// `Pressure::Calm` has no spelling on purpose: a calm context is not an event
/// (the frontend would only have to ignore it), so `PressureWire::from_pressure`
/// returns `None` and no `context_pressure` is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureWire {
    Warn,
    Compact,
    Reset,
}

impl PressureWire {
    pub fn from_pressure(pressure: Pressure) -> Option<Self> {
        match pressure {
            Pressure::Calm => None,
            Pressure::Warn => Some(Self::Warn),
            Pressure::Compact => Some(Self::Compact),
            Pressure::Reset => Some(Self::Reset),
        }
    }
}

/// One event the agent loop publishes for the 1.1 UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LoopEvent {
    /// How full the context is before a request.
    ContextPressure {
        pressure: PressureWire,
        used: u64,
        window: u64,
    },
    /// The transcript was compacted; the counts say what happened to it.
    ///
    /// v3.0 R11-B3: a round is now allowed to happen MORE than once per turn,
    /// so the record has to say which one this was. `step` is the loop step the
    /// round ran at, and the token pair is the transcript size before/after,
    /// measured by the same estimator the threshold uses.
    ContextCompacted {
        step: u64,
        tokens_before: u64,
        tokens_after: u64,
        kept: usize,
        summarized: usize,
        dropped: usize,
        reason: CompactReason,
    },
    /// v1.1.22: the advisor (second model) reviewed the worker. `calls` and
    /// `failures` are the run's totals, so the UI can say "2 reviews" and a
    /// reviewer can see that a failure did not stop the turn.
    AdvisorConsulted {
        model: String,
        verdict: String,
        trigger: String,
        latency_ms: u64,
        calls: usize,
        failures: usize,
        /// The advisor's own text. Bounded by the advisor (700 output tokens),
        /// so the event stays a notification, not a transcript.
        advice: String,
    },
    /// v3.0.3 F5.2: the turn is still alive.
    ///
    /// Emitted by the turn clock's own thread every ten minutes, so it also
    /// arrives while a tool is blocked. With `max_turn_secs = 0` this is the
    /// ONLY signal that distinguishes "long job" from "hung", which is why it
    /// carries the counters the loop already knows: elapsed time, steps done,
    /// and the tool currently running (empty while the model is thinking).
    TurnHeartbeat {
        elapsed_secs: u64,
        steps: usize,
        tool: String,
    },
    /// v3.0.6: the judge model missed its deadline and the DETERMINISTIC table
    /// decided the call.
    ///
    /// This event exists because a fallback used to be invisible: the timeout was
    /// folded into a `high` verdict, so the user saw a card and could not tell
    /// whether a model or a table had asked. `decision` is "allow" | "high" and
    /// `category` names the table row that produced it ("dev_command",
    /// "read_only", "cheap_low", "unclassified").
    JudgeFallback {
        tool: String,
        decision: String,
        category: String,
        /// The deadline that was missed, in milliseconds — the setting the user
        /// can change (`[tools] judge_timeout_ms`).
        timeout_ms: u64,
    },
    /// v3.2 (agent loop parity): the turn/step state machine moved.
    ///
    /// `phase` is one of idle/pre_step/request/streaming/tool_batch/
    /// turn_stopping. `queued_turn` / `queued_step` are the inbox queue
    /// depths at the transition, so a surface can show pending followups and
    /// steers without polling the kernel.
    LoopState {
        turn: u64,
        step: u64,
        phase: String,
        queued_turn: usize,
        queued_step: usize,
    },
    /// v3.2: a model-request retry was scheduled (durable before its wait).
    RetryScheduled {
        retry_id: String,
        turn: u64,
        step: u64,
        provider: String,
        mode: String,
        retry: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        delay_ms: u64,
        code: String,
        message: String,
    },
    /// v3.2: the retry wait finished and the next attempt is starting.
    RetryStarted {
        retry_id: String,
        turn: u64,
        step: u64,
        retry: u32,
    },
    /// The settled result of the turn, with the evidence behind it.
    TurnOutcome {
        terminal: Terminal,
        downgrade_reason: Option<String>,
        evidence: Evidence,
        /// v3.0 R3-B: which layer failed. Only meaningful when terminal is
        /// failed; kept as a sibling so the wire shape of terminal stays a
        /// plain string.
        #[serde(skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        /// What failed, in the caller's words.
        #[serde(skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
        /// v3.0.3 F3: the turn ceiling that was hit, in SECONDS, present only
        /// for a timeout. The UI renders it in the unit it was set in; parsing
        /// it back out of `cause` was the alternative and would have made the
        /// hint depend on prose.
        #[serde(skip_serializing_if = "Option::is_none")]
        limit_secs: Option<u64>,
    },
}

impl LoopEvent {
    /// The exact JSON the frontend consumes (`{"type": "...", ...}`).
    pub fn to_json(&self) -> String {
        // Serialising these plain structs cannot fail: no maps with non-string
        // keys, no non-finite floats. The fallback keeps a publish infallible.
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// The `type` discriminant, for logs and tests.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ContextPressure { .. } => "context_pressure",
            Self::ContextCompacted { .. } => "context_compacted",
            Self::AdvisorConsulted { .. } => "advisor_consulted",
            Self::TurnHeartbeat { .. } => "turn_heartbeat",
            Self::JudgeFallback { .. } => "judge_fallback",
            Self::LoopState { .. } => "loop_state",
            Self::RetryScheduled { .. } => "retry_scheduled",
            Self::RetryStarted { .. } => "retry_started",
            Self::TurnOutcome { .. } => "turn_outcome",
        }
    }
}

#[cfg(test)]
mod loop_event_tests {
    use super::*;

    #[test]
    fn variant_names_and_field_order_are_pinned() {
        let ev = LoopEvent::ContextPressure {
            pressure: PressureWire::Warn,
            used: 12_000,
            window: 32_000,
        };
        assert_eq!(
            ev.to_json(),
            r#"{"type":"context_pressure","pressure":"warn","used":12000,"window":32000}"#
        );

        let ev = LoopEvent::ContextCompacted {
            step: 42,
            tokens_before: 24_000,
            tokens_after: 9_000,
            kept: 8,
            summarized: 12,
            dropped: 3,
            reason: CompactReason::Auto,
        };
        assert_eq!(
            ev.to_json(),
            r#"{"type":"context_compacted","step":42,"tokens_before":24000,"tokens_after":9000,"kept":8,"summarized":12,"dropped":3,"reason":"auto"}"#
        );
    }

    /// v3.0.6: the fallback event names the tool, the table's answer and the
    /// deadline that was missed, so the row can say "per the deterministic table" instead of
    /// looking like a model judgement.
    #[test]
    fn a_judge_fallback_event_carries_the_table_decision() {
        let ev = LoopEvent::JudgeFallback {
            tool: "run_shell".into(),
            decision: "allow".into(),
            category: "dev_command".into(),
            timeout_ms: 2_000,
        };
        assert_eq!(ev.kind(), "judge_fallback");
        assert_eq!(
            ev.to_json(),
            r#"{"type":"judge_fallback","tool":"run_shell","decision":"allow","category":"dev_command","timeout_ms":2000}"#
        );
    }

    #[test]
    fn calm_never_produces_a_pressure_event() {
        assert!(PressureWire::from_pressure(Pressure::Calm).is_none());
        assert_eq!(PressureWire::from_pressure(Pressure::Reset), Some(PressureWire::Reset));
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-82: dropped receivers stayed in the table forever and were counted as
    /// subscribers; publish swallowed the send error and kept them.
    #[test]
    fn p2_82_dropped_receivers_are_not_counted_or_retained() {
        let bus = EventBus::new();
        let rx_live = bus.subscribe("t");
        let rx_dead = bus.subscribe("t");
        assert_eq!(bus.subscriber_count("t"), 2);
        drop(rx_dead);
        assert_eq!(bus.subscriber_count("t"), 1, "a dropped receiver is not a subscriber");
        bus.publish(&Event::new("t", vec![1], "test"));
        assert_eq!(bus.subscriber_count("t"), 1, "dead subscriber must be pruned");
        assert!(rx_live.try_recv().is_ok(), "the live receiver still gets the event");
    }
}
