//! v3.0.5 — the three protocol findings that were parked as "another round":
//! B-09 (a named session was accepted and ignored), B-10 (shutdown never
//! acked), B-11 (handler codes were free-form strings).
//!
//! Each test drives the REAL server loop over the in-memory transport and
//! asserts on the frames a client would see.

mod support;

use std::sync::Arc;

use close_app_server::server::{Handler, HandlerError, Server, ServerOptions};
use close_app_server::{
    ClientMessage, ErrorCode, MemoryTransport, ProtocolVersion, ServerMessage, SessionState,
};
use support::*;

/// A handler that refuses everything with a chosen domain code.
struct Refuser {
    code: &'static str,
}

impl Handler for Refuser {
    async fn handle(
        &mut self,
        _command: ClientMessage,
        _sink: close_app_server::server::EventSink,
    ) -> Result<(), HandlerError> {
        Err(HandlerError::new(self.code, "the domain said no"))
    }
}

async fn run_with_session(
    state: Arc<SessionState>,
    session: Option<&str>,
    commands: Vec<ClientMessage>,
) -> Vec<ServerMessage> {
    let mut transport = MemoryTransport::with_capacity(256);
    for command in commands {
        transport.queue_client(command);
    }
    let options = ServerOptions {
        queue_capacity: 16,
        policy: Default::default(),
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_state(transport, Burst { count: 1 }, options, state);
    if let Some(name) = session {
        server = server.with_session(name);
    }
    server.run().await.expect("server loop");
    let (mut transport, _handler) = server.into_parts();
    let mut messages = Vec::new();
    while let Some(message) = transport.pop_outbound() {
        messages.push(message);
    }
    messages
}

fn resume_naming(session: Option<&str>, turn_id: &str) -> ClientMessage {
    ClientMessage::Resume {
        id: Some("r-1".to_string()),
        session: session.map(str::to_string),
        turn_id: turn_id.to_string(),
        from_seq: 0,
    }
}

// ── B-09 ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_resume_that_names_a_foreign_session_is_refused_not_ignored() {
    let state = fresh();
    // A turn this server really produced, so the ONLY reason to refuse is the
    // session name - not an unknown turn.
    let _ = run_with_session(
        state.clone(),
        None,
        vec![hello(None, 1), start("t-1", None), shutdown()],
    )
    .await;

    let messages = run_with_session(
        state.clone(),
        Some("session-A"),
        vec![
            hello(Some("h-1"), 1),
            resume_naming(Some("session-B"), "t-1"),
            shutdown(),
        ],
    )
    .await;
    let errs = errors(&messages);
    assert_eq!(
        errs.len(),
        1,
        "a foreign session name must be refused exactly once: {messages:?}"
    );
    assert_eq!(errs[0].0, "session_unsupported");
    assert_eq!(
        errs[0].3.as_deref(),
        Some("r-1"),
        "the refusal names the request it answers"
    );
    // Nothing was replayed: the client must not believe its resume landed.
    assert!(
        acks(&messages).iter().all(|(_, command, _)| command != "resume"),
        "a refused resume is not acked: {messages:?}"
    );
}

#[tokio::test]
async fn a_resume_that_names_the_served_session_still_works() {
    let state = fresh();
    let _ = run_with_session(
        state.clone(),
        Some("session-A"),
        vec![hello(None, 1), start("t-1", None), shutdown()],
    )
    .await;
    let messages = run_with_session(
        state.clone(),
        Some("session-A"),
        vec![
            hello(Some("h-1"), 1),
            resume_naming(Some("session-A"), "t-1"),
            shutdown(),
        ],
    )
    .await;
    assert!(
        errors(&messages).is_empty(),
        "the served session must not be refused: {messages:?}"
    );
    assert!(
        acks(&messages)
            .iter()
            .any(|(_, command, _)| command == "resume"),
        "the served session's resume is acked: {messages:?}"
    );
}

#[tokio::test]
async fn an_empty_session_field_keeps_working() {
    let state = fresh();
    let _ = run_with_session(
        state.clone(),
        None,
        vec![hello(None, 1), start("t-1", None), shutdown()],
    )
    .await;
    let messages = run_with_session(
        state.clone(),
        None,
        vec![
            hello(Some("h-1"), 1),
            resume_naming(None, "t-1"),
            shutdown(),
        ],
    )
    .await;
    // No session named: the session gate stays out of the way entirely, so the
    // resume is served exactly as it was before this change.
    assert!(
        errors(&messages).is_empty(),
        "an empty session field must never be refused: {messages:?}"
    );
    assert!(
        acks(&messages)
            .iter()
            .any(|(_, command, _)| command == "resume"),
        "the resume is still acked: {messages:?}"
    );
    assert!(
        !seqs(&messages, "t-1").is_empty(),
        "the buffered turn is still replayed: {messages:?}"
    );
}

// ── B-10 ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn shutdown_acks_its_correlation_id_before_it_closes() {
    let state = fresh();
    let messages = run_with_session(
        state.clone(),
        None,
        vec![
            hello(Some("h-1"), 1),
            ClientMessage::Shutdown {
                id: Some("bye-1".to_string()),
            },
        ],
    )
    .await;
    let acks = acks(&messages);
    let shutdown_ack = acks
        .iter()
        .find(|(_, command, _)| command == "shutdown")
        .unwrap_or_else(|| panic!("shutdown must be acked: {messages:?}"));
    assert_eq!(
        shutdown_ack.0.as_deref(),
        Some("bye-1"),
        "the ack echoes the id the client sent"
    );
    // And it is the LAST frame: the client learns the server saw it before the
    // stream ends.
    let last_ack_index = messages
        .iter()
        .rposition(|m| matches!(m, ServerMessage::CommandAck { .. }))
        .unwrap();
    assert_eq!(
        last_ack_index,
        messages.len() - 1,
        "the shutdown ack is the final frame: {messages:?}"
    );
}

#[tokio::test]
async fn a_shutdown_without_an_id_stays_silent_like_before() {
    let state = fresh();
    let messages = run_with_session(state, None, vec![hello(None, 1), shutdown()]).await;
    assert!(
        acks(&messages).iter().all(|(_, command, _)| command != "shutdown"),
        "nothing to echo means no frame: {messages:?}"
    );
}

// ── B-11 ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_unknown_domain_code_collapses_to_handler_error_and_keeps_its_words() {
    let state = fresh();
    let mut transport = MemoryTransport::with_capacity(64);
    transport.queue_client(hello(None, 1));
    transport.queue_client(start("t-1", Some("s-1")));
    let options = ServerOptions {
        queue_capacity: 16,
        policy: Default::default(),
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server =
        Server::with_state(transport, Refuser { code: "some_new_thing" }, options, state);
    server.run().await.expect("server loop");
    let (mut transport, _) = server.into_parts();
    let mut messages = Vec::new();
    while let Some(message) = transport.pop_outbound() {
        messages.push(message);
    }
    let errs = errors(&messages);
    assert_eq!(errs.len(), 1, "one refusal: {messages:?}");
    assert_eq!(
        errs[0].0, "handler_error",
        "a code outside the closed table collapses: {messages:?}"
    );
    let text = messages
        .iter()
        .find_map(|m| match m {
            ServerMessage::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        text.contains("some_new_thing"),
        "the handler's own word must survive in the message: {text}"
    );
    assert!(
        errs[0].2.is_some(),
        "the closed code brings its hint with it: {messages:?}"
    );
}

#[tokio::test]
async fn a_known_code_passes_through_unchanged() {
    let state = fresh();
    let mut transport = MemoryTransport::with_capacity(64);
    transport.queue_client(hello(None, 1));
    transport.queue_client(start("t-1", None));
    let options = ServerOptions {
        queue_capacity: 16,
        policy: Default::default(),
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_state(transport, Refuser { code: "unknown_turn" }, options, state);
    server.run().await.expect("server loop");
    let (mut transport, _) = server.into_parts();
    let mut messages = Vec::new();
    while let Some(message) = transport.pop_outbound() {
        messages.push(message);
    }
    assert_eq!(
        errors(&messages)[0].0, "unknown_turn",
        "a code the table knows is not rewritten: {messages:?}"
    );
}

#[test]
fn the_error_table_is_closed_and_every_code_has_a_wire_spelling() {
    // The whole point of B-11: a front end can branch on a CLOSED set.
    let all = [
        ErrorCode::IncompatibleProtocolVersion,
        ErrorCode::HandshakeRequired,
        ErrorCode::AlreadyHandshaked,
        ErrorCode::InvalidCommand,
        ErrorCode::UnknownCommand,
        ErrorCode::UnknownTurn,
        ErrorCode::ResyncNeeded,
        ErrorCode::ApprovalExpired,
        ErrorCode::ApprovalUnknown,
        ErrorCode::SessionUnsupported,
        ErrorCode::HandlerError,
    ];
    for code in all {
        let wire = code.as_str();
        assert_eq!(
            ErrorCode::from_wire(wire),
            code,
            "every code must round-trip through the wire spelling"
        );
        assert!(!wire.is_empty());
        assert_eq!(wire, wire.to_ascii_lowercase(), "codes are lowercase");
        assert!(code.hint().is_some(), "{wire} needs a hint for the UI");
    }
    // Anything else is handler_error - never a new code invented by a handler.
    assert_eq!(
        ErrorCode::from_wire("turn_refused"),
        ErrorCode::HandlerError
    );
    assert_eq!(
        ErrorCode::from_wire("sink_closed"),
        ErrorCode::HandlerError
    );
}
