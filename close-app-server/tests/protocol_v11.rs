//! P1 correlation ids, P3 capabilities, P6 idempotency and cancel guarantees.
mod support;
use close_app_server::{
    AgentMode, ApprovalBroker, ClientMessage, ApprovalDecision, BeginOutcome, ErrorCode, EventLog,
    IgnoreCommands, ProtocolError, Replay, RespondOutcome, ServerMessage, TurnEndReason,
    TurnRegistry, TurnStream,
};
use support::*;
#[tokio::test]
async fn eight_concurrent_requests_are_correlated_by_id() {
    let mut commands = vec![hello(Some("h-1"), 1)];
    for index in 0..8 {
        commands.push(set_mode(Some(&format!("r-{index}"))));
    }
    commands.push(shutdown());
    let (messages, _, _) = run(fresh(), IgnoreCommands, commands).await;
    let mut pairs: Vec<(String, String)> = acks(&messages)
        .into_iter()
        .filter_map(|(id, command, _)| Some((id?, command)))
        .collect();
    assert_eq!(pairs.len(), 8, "one ack per request");
    pairs.sort_by(|left, right| right.0.cmp(&left.0));
    for (id, command) in &pairs {
        assert_eq!(command, "set_mode");
        assert!(id.starts_with("r-"), "unexpected id {id}");
    }
    let unique: std::collections::HashSet<&str> = pairs.iter().map(|pair| pair.0.as_str()).collect();
    assert_eq!(unique.len(), 8, "eight distinct ids");
}
#[tokio::test]
async fn an_error_echoes_the_request_id() {
    let bad = ClientMessage::StartTurn {
        id: Some("bad-1".to_string()),
        turn_id: "t-1".to_string(),
        prompt: " ".to_string(),
        mode: AgentMode::Do,
    };
    let (messages, _, _) = run(
        fresh(),
        IgnoreCommands,
        vec![hello(None, 1), bad, shutdown()],
    )
    .await;
    let (code, _, hint, request_id) = errors(&messages).remove(0);
    assert_eq!(code, "invalid_command");
    assert!(hint.is_some());
    assert_eq!(request_id.as_deref(), Some("bad-1"));
}
#[tokio::test]
async fn every_advertised_capability_has_a_mechanism() {
    let state = fresh();
    let (messages, _, _) = run(
        state.clone(),
        Scripted::new(state),
        vec![
            hello(Some("h-cap"), 1),
            cancel("never-started", Some("c-1")),
            shutdown(),
        ],
    )
    .await;
    let capabilities = match &messages[0] {
        ServerMessage::HelloAck {
            request_id,
            capabilities,
            ..
        } => {
            assert_eq!(request_id.as_deref(), Some("h-cap"));
            capabilities.clone()
        }
        other => panic!("expected hello_ack, got {other:?}"),
    };
    assert_eq!(capabilities, close_app_server::capabilities());
    let cancel_acked = acks(&messages)
        .iter()
        .any(|(id, command, _)| id.as_deref() == Some("c-1") && command == "cancel_turn");
    let mut proven = 0;
    for name in &capabilities {
        let ok = match name.as_str() {
            "request_id" => true, // asserted on hello_ack and on the cancel ack
            "resume" => {
                let mut log = EventLog::new(4);
                let mut stream = TurnStream::new("t", AgentMode::Do);
                log.record(&stream.turn_started().expect("start"));
                matches!(log.since("t", 0), Replay::Events(events) if events.len() == 1)
            }
            "approval" => {
                let mut broker = ApprovalBroker::new();
                broker.request("a", "t", "tool", 0, 10);
                broker.respond("a", ApprovalDecision::Deny, 1)
                    == RespondOutcome::Recorded(ApprovalDecision::Deny)
            }
            "cancel" => cancel_acked,
            "idempotent_start" => {
                let mut turns = TurnRegistry::new();
                turns.begin("t") == BeginOutcome::Fresh
                    && turns.begin("t") == BeginOutcome::Duplicate
            }
            "error_hint" => ProtocolError::new(ErrorCode::UnknownTurn, "x").hint.is_some(),
            "serve" => {
                // v1.2 daemon vocabulary: auth, ping, sessions and durable queued turns.
                close_app_server::ClientMessage::TAGS.contains(&"authenticate")
                    && close_app_server::ClientMessage::TAGS.contains(&"submit_turn")
                    && close_app_server::ServerMessage::TAGS.contains(&"pong")
                    && close_app_server::ServerMessage::TAGS.contains(&"session_list")
            }
            other => panic!("capability {other} has no test"),
        };
        assert!(ok, "capability {name} is advertised but not implemented");
        proven += 1;
    }
    assert_eq!(proven, capabilities.len());
}
#[tokio::test]
async fn duplicate_start_returns_the_same_turn() {
    let state = fresh();
    let (messages, handler, _) = run(
        state.clone(),
        Scripted::new(state),
        vec![
            hello(None, 1),
            start("t-1", Some("r-1")),
            start("t-1", Some("r-2")),
            shutdown(),
        ],
    )
    .await;
    assert_eq!(handler.starts, vec!["t-1".to_string()], "the handler ran once");
    let starts: Vec<_> = acks(&messages)
        .into_iter()
        .filter(|(_, command, _)| command == "start_turn")
        .collect();
    assert_eq!(starts.len(), 2);
    assert!(!starts[0].2, "first start is fresh");
    assert!(starts[1].2, "second start is a duplicate ack");
    let started = messages
        .iter()
        .filter(|message| {
            matches!(message, ServerMessage::TurnStarted { turn_id, .. } if turn_id == "t-1")
        })
        .count();
    assert_eq!(started, 1, "only one turn_started");
}
#[tokio::test]
async fn cancel_is_acked_and_cancelled_is_emitted_once() {
    let state = fresh();
    let (messages, _, _) = run(
        state.clone(),
        Scripted::new(state),
        vec![
            hello(None, 1),
            start("t-1", None),
            cancel("t-1", Some("c-1")),
            cancel("t-1", Some("c-2")),
            shutdown(),
        ],
    )
    .await;
    let cancels: Vec<_> = acks(&messages)
        .into_iter()
        .filter(|(_, command, _)| command == "cancel_turn")
        .collect();
    assert_eq!(cancels.len(), 2, "cancel is always acked");
    assert_eq!(cancels[0].0.as_deref(), Some("c-1"));
    assert!(!cancels[0].2);
    assert!(cancels[1].2, "the second cancel changes nothing");
    let terminals = terminals(&messages);
    assert_eq!(terminals.len(), 1, "cancelled is emitted exactly once");
    assert_eq!(terminals[0].1, TurnEndReason::Cancelled);
}