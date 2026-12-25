//! Server-loop tests: handshake, dispatch, event ordering, back-pressure,
//! shutdown and disconnects, all over in-memory transports.
//!
//! The loop owns one Transport, so "a connection" is one Server. The multi-client
//! test therefore proves what the type promises - two servers share no state and
//! can run concurrently - and does not claim that one server multiplexes sockets.

use std::collections::VecDeque;

use close_app_server::server::{
    BackpressurePolicy, Handler, HandlerError, IgnoreCommands, Server, ServerError, ServerOptions,
    ALREADY_HANDSHAKED, HANDSHAKE_REQUIRED, INVALID_COMMAND,
};
use close_app_server::transport::{Transport, TransportError};
use close_app_server::{
    AgentMode, ClientMessage, MemoryTransport, ProtocolVersion, ServerMessage, TurnEndReason,
    TurnStream, PROTOCOL_VERSION,
};

fn hello() -> ClientMessage {
    ClientMessage::Hello {
        id: None,
        protocol_version: PROTOCOL_VERSION,
        client_name: Some("test-client".to_string()),
    }
}

fn start_turn(turn_id: &str) -> ClientMessage {
    ClientMessage::StartTurn {
        id: None,
        turn_id: turn_id.to_string(),
        prompt: "say something".to_string(),
        mode: AgentMode::Do,
    }
}

/// Emit a complete, well-formed turn (started, two deltas, finished).
struct TurnHandler {
    seen: Vec<String>,
    fail: bool,
}

impl TurnHandler {
    fn new() -> Self {
        Self {
            seen: Vec::new(),
            fail: false,
        }
    }

    fn failing() -> Self {
        Self {
            seen: Vec::new(),
            fail: true,
        }
    }
}

impl Handler for TurnHandler {
    async fn handle(
        &mut self,
        command: ClientMessage,
        sink: close_app_server::EventSink,
    ) -> Result<(), HandlerError> {
        let turn_id = match command {
            ClientMessage::StartTurn { turn_id, .. } => turn_id,
            other => panic!("unexpected command: {other:?}"),
        };
        self.seen.push(turn_id.clone());
        if self.fail {
            return Err(HandlerError::new("turn_refused", "the turn could not start"));
        }
        let mut stream = TurnStream::new(turn_id, AgentMode::Do);
        sink.emit(stream.turn_started().expect("first event"))
            .await
            .expect("sink open");
        sink.emit(stream.delta("hel").expect("open turn"))
            .await
            .expect("sink open");
        sink.emit(stream.delta("lo").expect("open turn"))
            .await
            .expect("sink open");
        sink.emit(stream.finish(TurnEndReason::Completed).expect("open turn"))
            .await
            .expect("sink open");
        Ok(())
    }
}

fn deltas(messages: &[ServerMessage]) -> Vec<u64> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::MessageDelta { seq, .. } => Some(*seq),
            _ => None,
        })
        .collect()
}

fn error_of(message: &ServerMessage) -> (&str, Option<&str>) {
    match message {
        ServerMessage::Error { code, turn_id, .. } => (code.as_str(), turn_id.as_deref()),
        other => panic!("expected an error, got {other:?}"),
    }
}

/// v3.0.5 (B-11): the human half of an error frame.
fn message_text(message: &ServerMessage) -> &str {
    match message {
        ServerMessage::Error { message, .. } => message.as_str(),
        other => panic!("expected an error, got {other:?}"),
    }
}

/// A transport whose send and recv failures are chosen by the test.
struct ScriptedTransport {
    inbound: VecDeque<ClientMessage>,
    sent: Vec<ServerMessage>,
    fail_sends: usize,
    send_error: Option<TransportError>,
    recv_error: Option<TransportError>,
    capacity: usize,
}

impl ScriptedTransport {
    fn new(inbound: Vec<ClientMessage>) -> Self {
        Self {
            inbound: inbound.into(),
            sent: Vec::new(),
            fail_sends: 0,
            send_error: None,
            recv_error: None,
            capacity: 2,
        }
    }

    fn failing_sends(mut self, times: usize) -> Self {
        self.fail_sends = times;
        self
    }

    fn with_send_error(mut self, error: TransportError) -> Self {
        self.send_error = Some(error);
        self
    }

    fn with_recv_error(mut self, error: TransportError) -> Self {
        self.recv_error = Some(error);
        self
    }

    fn messages(&self) -> &[ServerMessage] {
        &self.sent
    }
}

impl Transport for ScriptedTransport {
    async fn send(&mut self, message: ServerMessage) -> Result<(), TransportError> {
        if let Some(error) = &self.send_error {
            return Err(error.clone());
        }
        if self.fail_sends > 0 {
            self.fail_sends -= 1;
            return Err(TransportError::Backpressure {
                capacity: self.capacity,
            });
        }
        self.sent.push(message);
        Ok(())
    }

    async fn recv(&mut self) -> Result<Option<ClientMessage>, TransportError> {
        if let Some(error) = &self.recv_error {
            return Err(error.clone());
        }
        Ok(self.inbound.pop_front())
    }
}

fn outbound(mut transport: MemoryTransport) -> Vec<ServerMessage> {
    let mut all = Vec::new();
    while let Some(message) = transport.pop_outbound() {
        all.push(message);
    }
    all
}

#[tokio::test]
async fn handshake_answers_hello_with_hello_ack_first() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    let mut server = Server::new(transport, IgnoreCommands);
    server.run().await.expect("clean session");

    let mut transport = server.into_parts().0;
    match transport.pop_outbound() {
        Some(ServerMessage::HelloAck {
            protocol_version, ..
        }) => assert_eq!(protocol_version, PROTOCOL_VERSION),
        other => panic!("expected hello_ack, got {other:?}"),
    }
    assert_eq!(transport.pop_outbound(), None, "ack is sent exactly once");
}

#[tokio::test]
async fn handshake_major_mismatch_is_refused_and_the_session_closes() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(ClientMessage::Hello {
        id: None,
        protocol_version: ProtocolVersion::new(PROTOCOL_VERSION.major + 1, 0),
        client_name: None,
    });
    // A follow-up command must never be acted on after a refused handshake.
    transport.queue_client(start_turn("t-late"));
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("refusal is a clean close");

    let (transport, handler) = server.into_parts();
    let messages = outbound(transport);
    assert_eq!(messages.len(), 1, "only the error goes out");
    let (code, turn_id) = error_of(&messages[0]);
    assert_eq!(code, "incompatible_protocol_version");
    assert_eq!(turn_id, None);
    assert!(handler.seen.is_empty(), "nothing reached the handler");
}

#[tokio::test]
async fn command_before_hello_is_rejected_and_a_late_hello_is_accepted() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(start_turn("t-early"));
    transport.queue_client(hello());
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("clean session");

    let (transport, handler) = server.into_parts();
    let messages = outbound(transport);
    assert_eq!(messages.len(), 2);
    let (code, turn_id) = error_of(&messages[0]);
    assert_eq!(code, HANDSHAKE_REQUIRED);
    assert_eq!(turn_id, Some("t-early"));
    assert!(matches!(messages[1], ServerMessage::HelloAck { .. }));
    assert!(handler.seen.is_empty(), "the rejected command never ran");
}

#[tokio::test]
async fn a_second_hello_is_rejected_without_renegotiating() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(hello());
    let mut server = Server::new(transport, IgnoreCommands);
    server.run().await.expect("clean session");

    let messages = outbound(server.into_parts().0);
    assert_eq!(messages.len(), 2);
    assert!(matches!(messages[0], ServerMessage::HelloAck { .. }));
    assert_eq!(error_of(&messages[1]).0, ALREADY_HANDSHAKED);
}

#[tokio::test]
async fn start_turn_events_arrive_in_emission_order_with_their_seq() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-1"));
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("clean session");

    let stats = server.stats();
    let messages = outbound(server.into_parts().0);
    assert_eq!(stats.commands_received, 2);
    assert_eq!(
        stats.events_sent, 6,
        "hello_ack + start ack + four turn events"
    );

    assert!(matches!(messages[0], ServerMessage::HelloAck { .. }));
    assert!(matches!(
        messages[1],
        ServerMessage::CommandAck {
            ref command,
            duplicate: false,
            ..
        } if command == "start_turn"
    ));
    assert!(matches!(
        messages[2],
        ServerMessage::TurnStarted { seq: 1, .. }
    ));
    assert_eq!(deltas(&messages), vec![2, 3], "seq follows turn order");
    assert!(matches!(
        messages[5],
        ServerMessage::TurnFinished {
            reason: TurnEndReason::Completed,
            seq: 4,
            ..
        }
    ));
}

#[tokio::test]
async fn sequential_commands_are_fully_delivered_turn_by_turn() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-a"));
    transport.queue_client(start_turn("t-b"));
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("clean session");

    let (transport, handler) = server.into_parts();
    assert_eq!(handler.seen, vec!["t-a".to_string(), "t-b".to_string()]);
    let messages = outbound(transport);
    let ids: Vec<&str> = messages.iter().filter_map(|m| m.turn_id()).collect();
    let mut expected = vec!["t-a"; 4];
    expected.extend(vec!["t-b"; 4]);
    assert_eq!(
        ids, expected,
        "one command's ack and events never interleave with the next"
    );
}

#[tokio::test]
async fn a_handler_error_becomes_an_error_event_and_the_loop_continues() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-1"));
    transport.queue_client(start_turn("t-2"));
    let mut server = Server::new(transport, TurnHandler::failing());
    server.run().await.expect("a handler error is not fatal");

    let stats = server.stats();
    let (transport, handler) = server.into_parts();
    assert_eq!(stats.handler_errors, 2);
    assert_eq!(handler.seen.len(), 2, "the second command still ran");
    let messages = outbound(transport);
    let errors: Vec<&ServerMessage> = messages
        .iter()
        .filter(|m| matches!(m, ServerMessage::Error { .. }))
        .collect();
    assert_eq!(errors.len(), 2);
    for message in errors {
        let (code, turn_id) = error_of(message);
        // v3.0.5 (B-11): the domain code is no longer free-form on the wire.
        // A code outside the closed table collapses to handler_error, and the
        // handler's own word is kept in the message so nothing is lost.
        assert_eq!(code, "handler_error");
        let text = message_text(message);
        assert!(
            text.contains("turn_refused"),
            "the handler's own code must survive in the message: {text}"
        );
        assert!(turn_id.is_some(), "the failing turn is named");
    }
}

#[tokio::test]
async fn an_invalid_command_never_reaches_the_handler() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(ClientMessage::StartTurn {
        id: None,
        turn_id: "t-1".to_string(),
        prompt: "   ".to_string(),
        mode: AgentMode::Do,
    });
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("clean session");

    let stats = server.stats();
    let (transport, handler) = server.into_parts();
    assert_eq!(stats.commands_rejected, 1);
    assert!(handler.seen.is_empty());
    let messages = outbound(transport);
    assert_eq!(error_of(&messages[1]).0, INVALID_COMMAND);
}

#[tokio::test]
async fn shutdown_stops_reading_the_commands_queued_behind_it() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-1"));
    transport.queue_client(ClientMessage::Shutdown { id: None });
    transport.queue_client(start_turn("t-never"));
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("clean shutdown");

    let (transport, handler) = server.into_parts();
    assert_eq!(handler.seen, vec!["t-1".to_string()]);
    let messages = outbound(transport);
    assert!(messages.iter().all(|m| m.turn_id() != Some("t-never")));
    assert!(messages
        .iter()
        .any(|m| matches!(m, ServerMessage::TurnFinished { .. })));
}

#[tokio::test]
async fn shutdown_flushes_events_already_produced() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-1"));
    transport.queue_client(ClientMessage::Shutdown { id: None });
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("clean shutdown");

    let messages = outbound(server.into_parts().0);
    assert_eq!(
        messages.len(),
        6,
        "hello_ack, start ack and the whole turn were flushed"
    );
    assert!(matches!(
        messages.last(),
        Some(ServerMessage::TurnFinished { .. })
    ));
}

#[tokio::test]
async fn transport_eof_ends_the_loop_after_flushing() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-1"));
    // No shutdown: the queue simply runs dry.
    let mut server = Server::new(transport, TurnHandler::new());
    server.run().await.expect("eof is an ordinary end");

    let messages = outbound(server.into_parts().0);
    assert_eq!(messages.len(), 6);
}

#[tokio::test]
async fn a_closed_transport_is_reported_as_a_transport_error() {
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.close();
    let mut server = Server::new(transport, IgnoreCommands);
    let err = server.run().await.expect_err("cannot send the ack");
    assert_eq!(err, ServerError::Transport(TransportError::Closed));
}

#[tokio::test]
async fn a_malformed_frame_ends_the_loop_with_a_transport_error() {
    let transport = ScriptedTransport::new(Vec::new()).with_recv_error(
        TransportError::Malformed {
            message: "not json".to_string(),
        },
    );
    let mut server = Server::new(transport, IgnoreCommands);
    match server.run().await.expect_err("malformed input is fatal") {
        ServerError::Transport(TransportError::Malformed { message }) => {
            assert_eq!(message, "not json")
        }
        other => panic!("expected a malformed transport error, got {other:?}"),
    }
}

#[tokio::test]
async fn drop_and_count_policy_discards_and_counts_when_the_buffer_is_full() {
    // Capacity 1: the hello_ack fills it, so the four turn events cannot queue.
    let mut transport = MemoryTransport::with_capacity(1);
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-1"));
    transport.queue_client(ClientMessage::Shutdown { id: None });
    let options = ServerOptions {
        queue_capacity: 16,
        policy: BackpressurePolicy::DropAndCount,
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_options(transport, TurnHandler::new(), options);
    // SRV-005: progress events are dropped and counted, but the terminal event
    // is the one thing a client cannot do without - losing it leaves that client
    // waiting forever. A buffer that never drains must therefore be reported,
    // not swallowed, so the old `expect("dropping is not fatal")` was asserting
    // exactly the defect.
    let err = server
        .run()
        .await
        .expect_err("a permanently full buffer must be reported, not lose the turn end");
    assert!(matches!(err, ServerError::Backpressure { .. }), "{err:?}");

    let stats = server.stats();
    assert!(stats.events_dropped > 0, "the policy must count its losses");
    assert_eq!(
        stats.events_sent + stats.events_dropped,
        5,
        "five events were sent or counted; the terminal one is reported instead of dropped"
    );
    assert!(!server.policy().is_lossless());
}

#[tokio::test]
async fn block_policy_retries_until_the_buffer_accepts_the_message() {
    let transport =
        ScriptedTransport::new(vec![hello(), start_turn("t-1")]).failing_sends(3);
    let options = ServerOptions {
        queue_capacity: 16,
        policy: BackpressurePolicy::Block { max_retries: 8 },
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_options(transport, TurnHandler::new(), options);
    server.run().await.expect("retries must win");

    let stats = server.stats();
    let (transport, _) = server.into_parts();
    assert_eq!(stats.events_dropped, 0, "the block policy never drops");
    assert_eq!(stats.events_sent, 6);
    assert_eq!(transport.messages().len(), 6, "every event arrived, in order");
    assert_eq!(deltas(transport.messages()), vec![2, 3]);
}

#[tokio::test]
async fn exhausting_the_block_budget_is_a_fatal_error() {
    let transport = ScriptedTransport::new(vec![hello()]).failing_sends(usize::MAX);
    let options = ServerOptions {
        queue_capacity: 16,
        policy: BackpressurePolicy::Block { max_retries: 2 },
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_options(transport, IgnoreCommands, options);
    match server.run().await.expect_err("the budget runs out") {
        ServerError::Backpressure { attempts, capacity } => {
            assert_eq!(attempts, 2);
            assert_eq!(capacity, 2);
        }
        other => panic!("expected back-pressure exhaustion, got {other:?}"),
    }
    assert_eq!(server.stats().events_sent, 0, "nothing was silently dropped");
}

#[tokio::test]
async fn a_send_failure_other_than_backpressure_is_fatal() {
    let transport =
        ScriptedTransport::new(vec![hello()]).with_send_error(TransportError::Closed);
    let mut server = Server::new(transport, IgnoreCommands);
    assert_eq!(
        server.run().await.expect_err("closed peer"),
        ServerError::Transport(TransportError::Closed)
    );
}

/// Emit `count` deltas in one synchronous burst, ignoring the queue capacity.
struct FloodHandler {
    count: usize,
}

impl Handler for FloodHandler {
    async fn handle(
        &mut self,
        command: ClientMessage,
        sink: close_app_server::EventSink,
    ) -> Result<(), HandlerError> {
        let turn_id = match command {
            ClientMessage::StartTurn { turn_id, .. } => turn_id,
            other => panic!("unexpected command: {other:?}"),
        };
        for index in 0..self.count {
            let message = ServerMessage::MessageDelta {
                turn_id: turn_id.clone(),
                seq: index as u64 + 1,
                text: format!("chunk {index}"),
            };
            sink.emit(message).await.expect("the loop drains while we run");
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_handler_may_emit_more_events_than_the_queue_holds() {
    // Queue capacity 2, 50 events: with a drain that only ran after the handler
    // returned, the third emit would wait forever. Both sides are polled.
    let mut transport = MemoryTransport::new();
    transport.queue_client(hello());
    transport.queue_client(start_turn("t-flood"));
    transport.queue_client(ClientMessage::Shutdown { id: None });
    let options = ServerOptions {
        queue_capacity: 2,
        policy: BackpressurePolicy::default(),
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_options(transport, FloodHandler { count: 50 }, options);
    server.run().await.expect("no deadlock");

    let messages = outbound(server.into_parts().0);
    assert_eq!(messages.len(), 52, "hello_ack, start ack and fifty deltas");
    let seen = deltas(&messages);
    assert_eq!(seen.len(), 50);
    assert_eq!(seen.first(), Some(&1));
    assert_eq!(seen.last(), Some(&50), "order is preserved end to end");
}

#[tokio::test]
async fn two_servers_share_no_state_and_run_concurrently() {
    // One server is one connection; two clients are two servers. This proves the
    // isolation the type promises and that the loop needs no global state.
    let mut client_a = MemoryTransport::new();
    client_a.queue_client(hello());
    client_a.queue_client(start_turn("turn-a"));
    let mut client_b = MemoryTransport::new();
    client_b.queue_client(hello());
    client_b.queue_client(start_turn("turn-b"));

    let mut server_a = Server::new(client_a, TurnHandler::new());
    let mut server_b = Server::new(client_b, TurnHandler::new());
    let (a, b) = tokio::join!(server_a.run(), server_b.run());
    a.expect("server a");
    b.expect("server b");

    let sent_a = server_a.stats().events_sent;
    let sent_b = server_b.stats().events_sent;
    let (transport_a, handler_a) = server_a.into_parts();
    let (transport_b, handler_b) = server_b.into_parts();
    assert_eq!(handler_a.seen, vec!["turn-a".to_string()]);
    assert_eq!(handler_b.seen, vec!["turn-b".to_string()]);

    let messages_a = outbound(transport_a);
    let messages_b = outbound(transport_b);
    assert_eq!(messages_a.len(), 6);
    assert_eq!(messages_b.len(), 6);
    assert!(messages_a.iter().all(|m| m.turn_id() != Some("turn-b")));
    assert!(messages_b.iter().all(|m| m.turn_id() != Some("turn-a")));
    assert_eq!(sent_a, 6);
    assert_eq!(sent_b, 6);
}
