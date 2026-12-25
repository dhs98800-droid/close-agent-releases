//! P5: approvals are first-class, fail closed, and tolerate a duplicate answer.

mod support;

use close_app_server::{
    AgentMode, ApprovalBroker, ApprovalDecision, ClientMessage, RespondOutcome, ServerMessage,
    TurnEndReason, TurnStream,
};
use support::*;
#[tokio::test]
async fn approval_allow_deny_timeout_and_duplicate_response() {
    let mut broker = ApprovalBroker::new();
    broker.request("a1", "t", "tool", 0, 100);
    broker.request("a2", "t", "tool", 0, 100);
    broker.request("a3", "t", "tool", 0, 100);
    assert_eq!(
        broker.respond("a1", ApprovalDecision::AllowOnce, 1),
        RespondOutcome::Recorded(ApprovalDecision::AllowOnce)
    );
    assert_eq!(
        broker.respond("a2", ApprovalDecision::Deny, 1),
        RespondOutcome::Recorded(ApprovalDecision::Deny)
    );
    assert_eq!(
        broker.respond("a3", ApprovalDecision::AllowOnce, 100),
        RespondOutcome::Expired,
        "a late answer is denied, never allowed"
    );
    assert_eq!(broker.decision_of("a3"), Some(ApprovalDecision::Deny));
    assert_eq!(
        broker.respond("a1", ApprovalDecision::Deny, 2),
        RespondOutcome::Duplicate(ApprovalDecision::AllowOnce),
        "the first answer wins"
    );

    // The terminal event names the timeout without a new enum value.
    let mut stream = TurnStream::new("t-1", AgentMode::Do);
    stream.turn_started().expect("start");
    match stream
        .finish_with_detail(TurnEndReason::Error, Some("approval_timeout".to_string()))
        .expect("finish")
    {
        ServerMessage::TurnFinished { reason, detail, .. } => {
            assert_eq!(reason, TurnEndReason::Error);
            assert_eq!(detail.as_deref(), Some("approval_timeout"));
        }
        other => panic!("expected turn_finished, got {other:?}"),
    }

    // A repeated answer at the server is an ack-only no-op.
    let state = fresh();
    let (messages, handler, _) = run(
        state.clone(),
        Scripted::new(state.clone()),
        vec![
            hello(None, 1),
            start("t-1", None),
            approve("ap-1", ApprovalDecision::AllowOnce),
            approve("ap-1", ApprovalDecision::Deny),
            shutdown(),
        ],
    )
    .await;
    assert_eq!(handler.approval_responses, 1, "the second answer is ignored");
    assert_eq!(
        state.approval_decision("ap-1"),
        Some(ApprovalDecision::AllowOnce)
    );
    let responses: Vec<_> = acks(&messages)
        .into_iter()
        .filter(|(_, command, _)| command == "approval_response")
        .collect();
    assert_eq!(responses.len(), 2, "both responses are acked");
    assert!(!responses[0].2);
    assert!(responses[1].2, "the duplicate is marked, not rejected");
}

/// SRV-002: an answer that arrived after the deadline is refused as
/// approval_expired, not acked as if the Allow had landed.
#[tokio::test]
async fn a_late_approval_answer_is_refused_as_expired() {
    let state = fresh();
    // ttl 0: the answer is already late when it arrives.
    assert!(state.request_approval("ap-late", "t-late", "run_shell", now_ms(), 0));
    let (messages, _handler, _) = run(
        state.clone(),
        Scripted::new(state.clone()),
        vec![
            hello(None, 1),
            approve("ap-late", ApprovalDecision::AllowOnce),
            shutdown(),
        ],
    )
    .await;

    let errs = errors(&messages);
    let expired = errs
        .iter()
        .find(|(code, ..)| code == "approval_expired")
        .unwrap_or_else(|| panic!("a late answer must be refused as approval_expired, got {errs:?}"));
    assert!(!expired.1, "a late answer is not retriable as-is: {expired:?}");
    assert!(expired.2.is_some(), "the refusal must tell the client what to do: {expired:?}");
    assert_eq!(
        state.approval_decision("ap-late"),
        Some(ApprovalDecision::Deny),
        "the deadline deny stands whatever the client sent"
    );
    assert_eq!(
        acks(&messages)
            .into_iter()
            .filter(|(_, command, _)| command == "approval_response")
            .count(),
        0,
        "a refused answer must not also be acknowledged as accepted"
    );
}

/// SRV-004: a finished turn reclaims its approvals, so a later turn that reuses
/// an id starts fresh instead of inheriting the previous decision.
#[tokio::test]
async fn a_finished_turn_reclaims_its_approvals() {
    let state = fresh();
    state.begin_turn("t-first");
    assert!(state.request_approval("ap-reused", "t-first", "run_shell", 0, 1000));
    assert!(matches!(
        state.respond_approval("ap-reused", ApprovalDecision::AllowOnce, 1),
        RespondOutcome::Recorded(ApprovalDecision::AllowOnce)
    ));

    assert!(state.finish_turn("t-first"), "the turn ends");
    assert_eq!(
        state.approval_decision("ap-reused"),
        None,
        "a finished turn owns no approval record (it used to keep the Allow forever)"
    );

    // A later turn may reuse the id and gets its own decision.
    state.begin_turn("t-second");
    assert!(
        state.request_approval("ap-reused", "t-second", "run_shell", 10, 1000),
        "the id is free again"
    );
    assert_eq!(
        state.respond_approval("ap-reused", ApprovalDecision::Deny, 11),
        RespondOutcome::Recorded(ApprovalDecision::Deny),
        "the new answer must not read as a duplicate of the old one"
    );
}

/// SRV-005: DropAndCount may drop progress events, but never the terminal one -
/// a client that never sees turn_finished waits forever.
#[tokio::test]
async fn a_terminal_event_is_not_dropped_under_backpressure() {
    use close_app_server::transport::Transport;
    use close_app_server::{
        BackpressurePolicy, Server, ServerMessage as Msg, ServerOptions, TransportError,
    };

    /// A transport whose buffer is full for the first N sends.
    struct Full {
        queued: std::collections::VecDeque<ClientMessage>,
        out: Vec<Msg>,
        full_for: usize,
    }

    impl Transport for Full {
        async fn send(&mut self, msg: Msg) -> std::result::Result<(), TransportError> {
            if self.full_for > 0 {
                self.full_for -= 1;
                return Err(TransportError::Backpressure { capacity: 1 });
            }
            self.out.push(msg);
            Ok(())
        }
        async fn recv(&mut self) -> std::result::Result<Option<ClientMessage>, TransportError> {
            Ok(self.queued.pop_front())
        }
    }

    let state = fresh();
    let transport = Full {
        queued: vec![hello(None, 1), start("t-bp", None), cancel("t-bp", None), shutdown()].into(),
        out: Vec::new(),
        // More than the number of progress events: only the retry of the
        // terminal event can get through.
        full_for: 4,
    };
    let options = ServerOptions {
        queue_capacity: 16,
        policy: BackpressurePolicy::DropAndCount,
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_state(transport, Scripted::new(state.clone()), options, state);
    server.run().await.expect("server loop");
    let (transport, _handler) = server.into_parts();
    let finished = transport
        .out
        .iter()
        .filter(|m| matches!(m, Msg::TurnFinished { .. }))
        .count();
    assert_eq!(
        finished, 1,
        "the terminal event is the one message that must survive backpressure, got {:?}",
        transport.out
    );
}

/// v3.0.3 B-07: a transport that WAITS for the next command instead of
/// reporting the queue empty. The memory transport ends the loop as soon as its
/// queue drains, which is right for command scripts and wrong for a test about
/// something the SERVER does on its own schedule.
struct BlockingTransport {
    rx: tokio::sync::mpsc::Receiver<ClientMessage>,
    out: Vec<ServerMessage>,
}

impl close_app_server::transport::Transport for BlockingTransport {
    async fn send(
        &mut self,
        msg: ServerMessage,
    ) -> std::result::Result<(), close_app_server::transport::TransportError> {
        self.out.push(msg);
        Ok(())
    }

    async fn recv(
        &mut self,
    ) -> std::result::Result<Option<ClientMessage>, close_app_server::transport::TransportError>
    {
        Ok(self.rx.recv().await)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn approval_timeouts(events: &[ServerMessage]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            ServerMessage::TurnFinished {
                turn_id,
                detail,
                reason,
                ..
            } => Some((turn_id.clone(), format!("{reason:?}/{:?}", detail))),
            _ => None,
        })
        .filter(|(_, why)| why.contains("approval_timeout"))
        .collect()
}

/// v3.0.3 B-07: nobody answers an approval. The SERVER must deny it at its
/// deadline, close the turn, and say `approval_timeout` — exactly once.
#[tokio::test]
async fn an_unanswered_approval_is_denied_by_the_server_tick_exactly_once() {
    use close_app_server::server::{IgnoreCommands, Server, ServerOptions};
    use std::sync::Arc;

    let state = Arc::new(close_app_server::state::SessionState::new(64));
    let (tx, rx) = tokio::sync::mpsc::channel::<ClientMessage>(8);
    tx.send(hello(None, 1)).await.expect("hello");
    tx.send(start("t-tick", None)).await.expect("start");
    // The host registers the card (its handler would do this from the tool
    // call). TTL 120 ms so the test can watch the deadline fire.
    assert!(state.request_approval("ap-tick", "t-tick", "run_shell", now_ms(), 120));

    let mut server = Server::with_state(
        BlockingTransport { rx, out: Vec::new() },
        IgnoreCommands,
        ServerOptions {
            queue_capacity: 64,
            policy: Default::default(),
            approval_tick: std::time::Duration::from_millis(20),
        },
        state.clone(),
    );
    let dropper = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        drop(tx);
    });
    server.run().await.expect("the loop ends when the peer closes");
    dropper.await.expect("dropper");

    let stats = server.stats();
    let (transport, _) = server.into_parts();
    let hits = approval_timeouts(&transport.out);
    assert_eq!(
        hits.len(),
        1,
        "exactly one approval_timeout in the whole stream, got {hits:?}"
    );
    assert_eq!(hits[0].0, "t-tick");
    assert_eq!(stats.approvals_expired, 1, "the tick counted its one expiry");
    // Fail-closed: the terminal event says the approval timed out, and the
    // broker holds no Allow for it. The record itself is reclaimed when the
    // turn ends (SRV-004), which is why the decision is gone rather than Deny:
    // keeping every decision forever is the leak, and a stale id is answered as
    // stale, never as allowed.
    assert_eq!(state.approval_decision("ap-tick"), None, "a finished turn owns no approval record");

    // A late answer to a reclaimed id is stale, not an allow, and the broker has
    // nothing left to expire — the second event cannot happen.
    let late = state.respond_approval("ap-tick", ApprovalDecision::AllowOnce, now_ms());
    assert!(
        matches!(late, RespondOutcome::Unknown),
        "a late allow for a finished turn must be stale, got {late:?}"
    );
    assert!(
        state.expire_approvals(now_ms()).is_empty(),
        "the expired approval must not be due a second time"
    );
}
