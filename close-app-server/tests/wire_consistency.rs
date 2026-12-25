//! One protocol sequence over both wires, plus the 1.0 compatibility run.

mod support;

use std::sync::Arc;

use close_app_server::server::{Server, ServerOptions};
use close_app_server::transport::line::LineTransport;
use close_app_server::transport::sse::SseTransport;
use close_app_server::transport::{Transport, TransportError};
use close_app_server::{AgentMode, ApprovalDecision, ClientMessage, ServerMessage, SessionState};
use support::*;
use tokio::io::{duplex, split, AsyncReadExt, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wire {
    Jsonl,
    Sse,
}

type Read = ReadHalf<DuplexStream>;
type Write = WriteHalf<DuplexStream>;

enum AnyTransport {
    Jsonl(LineTransport<Read, Write>),
    Sse(SseTransport<Read, Write>),
}

impl Transport for AnyTransport {
    async fn send(&mut self, message: ServerMessage) -> Result<(), TransportError> {
        match self {
            Self::Jsonl(transport) => transport.send(message).await,
            Self::Sse(transport) => transport.send(message).await,
        }
    }
    async fn recv(&mut self) -> Result<Option<ClientMessage>, TransportError> {
        match self {
            Self::Jsonl(transport) => transport.recv().await,
            Self::Sse(transport) => transport.recv().await,
        }
    }
}

fn encode(wire: Wire, command: &ClientMessage) -> String {
    let json = serde_json::to_string(command).expect("command");
    match wire {
        Wire::Jsonl => format!("{json}\n"),
        Wire::Sse => format!("data: {json}\n\n"),
    }
}

fn decode(wire: Wire, bytes: &[u8]) -> Vec<ServerMessage> {
    let text = String::from_utf8_lossy(bytes);
    let frames: Vec<&str> = match wire {
        Wire::Jsonl => text.lines().filter(|line| !line.trim().is_empty()).collect(),
        Wire::Sse => text
            .split("\n\n")
            .filter(|block| !block.trim().is_empty())
            .collect(),
    };
    frames
        .into_iter()
        .map(|frame| {
            let json = match wire {
                Wire::Jsonl => frame,
                Wire::Sse => frame
                    .trim()
                    .strip_prefix("data:")
                    .expect("data frame")
                    .trim(),
            };
            serde_json::from_str(json).expect("server message")
        })
        .collect()
}

async fn session(
    wire: Wire,
    state: Arc<SessionState>,
    commands: &[ClientMessage],
) -> Vec<ServerMessage> {
    let (mut client, server) = duplex(1 << 20);
    let (read, write) = split(server);
    let transport = match wire {
        Wire::Jsonl => AnyTransport::Jsonl(LineTransport::new(read, write)),
        Wire::Sse => AnyTransport::Sse(SseTransport::new(read, write)),
    };
    for command in commands {
        client
            .write_all(encode(wire, command).as_bytes())
            .await
            .expect("write command");
    }
    client.shutdown().await.expect("half-close");
    {
        let handler = Scripted::new(state.clone());
        let mut server = Server::with_state(transport, handler, ServerOptions::default(), state);
        server.run().await.expect("session");
    }
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).await.expect("read events");
    decode(wire, &bytes)
}

fn scenario() -> Vec<ClientMessage> {
    vec![
        hello(Some("h-1"), 1),
        start("t-1", Some("r-1")),
        approve("ap-1", ApprovalDecision::AllowOnce),
        cancel("t-1", Some("r-2")),
        shutdown(),
    ]
}
#[tokio::test]
async fn jsonl_and_sse_run_the_same_sequence() {
    let jsonl = session(Wire::Jsonl, fresh(), &scenario()).await;
    let sse = session(Wire::Sse, fresh(), &scenario()).await;
    assert_eq!(jsonl, sse, "both wires carry identical messages");
    assert!(matches!(&jsonl[0], ServerMessage::HelloAck { .. }));
    assert!(acks(&jsonl)
        .iter()
        .any(|(id, command, _)| id.as_deref() == Some("r-2") && command == "cancel_turn"));
    assert!(jsonl
        .iter()
        .any(|message| matches!(message, ServerMessage::ApprovalRequest { id, .. } if id == "ap-1")));
    assert_eq!(terminals(&jsonl).len(), 1, "one terminal event");

    // Disconnect after seq 2 and resume: both wires replay 3 and 4, once.
    let state = fresh();
    let first = vec![hello(None, 1), start("t-1", None), shutdown()];
    let _ = session(Wire::Jsonl, state.clone(), &first).await;
    let resume_commands = vec![
        hello(None, 1),
        support::resume("t-1", 2, None),
        shutdown(),
    ];
    let via_jsonl = session(Wire::Jsonl, state.clone(), &resume_commands).await;
    let via_sse = session(Wire::Sse, state, &resume_commands).await;
    assert_eq!(via_jsonl, via_sse);
    assert_eq!(seqs(&via_jsonl, "t-1"), vec![3, 4]);
}
#[tokio::test]
async fn a_legacy_client_runs_a_turn_with_only_the_minimal_fields() {
    let lines = [
        r#"{"type":"hello","protocol_version":"1.0"}"#,
        r#"{"type":"start_turn","turn_id":"t-legacy","prompt":"hi"}"#,
        r#"{"type":"shutdown"}"#,
    ];
    let (mut client, server) = duplex(1 << 20);
    let (read, write) = split(server);
    let transport = AnyTransport::Jsonl(LineTransport::new(read, write));
    for line in lines {
        client.write_all(line.as_bytes()).await.expect("write");
        client.write_all(b"\n").await.expect("write");
    }
    client.shutdown().await.expect("half-close");
    {
        let mut server = Server::with_state(
            transport,
            Burst { count: 1 },
            ServerOptions::default(),
            fresh(),
        );
        server.run().await.expect("session");
    }
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).await.expect("read events");
    let messages = decode(Wire::Jsonl, &bytes);
    assert!(
        acks(&messages).is_empty(),
        "a 1.0 client never receives command_ack"
    );
    assert_eq!(messages.len(), 4, "hello_ack + started + delta + finished");
    assert!(matches!(&messages[0], ServerMessage::HelloAck { capabilities, .. } if !capabilities.is_empty()));
    assert_eq!(messages.last().and_then(ServerMessage::seq), Some(3));
    let _ = AgentMode::Do; // imported for the scenario's mode
}
