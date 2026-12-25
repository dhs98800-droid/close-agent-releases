//! Shared harness for the protocol integration tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use close_app_server::server::{EventSink, Handler, HandlerError, Server, ServerOptions, ServerStats};
use close_app_server::{
    args_digest, AgentMode, ApprovalDecision, ClientMessage, MemoryTransport, ProtocolVersion,
    ServerMessage, SessionState, StreamError, ToolCallArgs, ToolOutcome, TurnEndReason, TurnStream,
};

/// Far enough that no test depends on the wall clock.
pub const FAR_FUTURE: u64 = 4_000_000_000_000;

pub fn fresh() -> Arc<SessionState> {
    Arc::new(SessionState::default())
}

pub fn hello(id: Option<&str>, minor: u16) -> ClientMessage {
    ClientMessage::Hello {
        id: id.map(str::to_string),
        protocol_version: ProtocolVersion::new(1, minor),
        client_name: Some("test-client".to_string()),
    }
}

pub fn start(turn_id: &str, id: Option<&str>) -> ClientMessage {
    ClientMessage::StartTurn {
        id: id.map(str::to_string),
        turn_id: turn_id.to_string(),
        prompt: "do the thing".to_string(),
        mode: AgentMode::Do,
    }
}

pub fn cancel(turn_id: &str, id: Option<&str>) -> ClientMessage {
    ClientMessage::CancelTurn {
        id: id.map(str::to_string),
        turn_id: turn_id.to_string(),
        reason: None,
    }
}

pub fn resume(turn_id: &str, from_seq: u64, id: Option<&str>) -> ClientMessage {
    ClientMessage::Resume {
        id: id.map(str::to_string),
        session: None,
        turn_id: turn_id.to_string(),
        from_seq,
    }
}

pub fn approve(id: &str, decision: ApprovalDecision) -> ClientMessage {
    ClientMessage::ApprovalResponse {
        id: id.to_string(),
        decision,
    }
}

pub fn set_mode(id: Option<&str>) -> ClientMessage {
    ClientMessage::SetMode {
        id: id.map(str::to_string),
        mode: AgentMode::Plan,
    }
}

pub fn shutdown() -> ClientMessage {
    ClientMessage::Shutdown { id: None }
}

/// Run one connection over an in-memory transport.
pub async fn run<H: Handler>(
    state: Arc<SessionState>,
    handler: H,
    commands: Vec<ClientMessage>,
) -> (Vec<ServerMessage>, H, ServerStats) {
    let mut transport = MemoryTransport::with_capacity(256);
    for command in commands {
        transport.queue_client(command);
    }
    let options = ServerOptions {
        queue_capacity: 16,
        policy: Default::default(),
        approval_tick: std::time::Duration::from_secs(5),
    };
    let mut server = Server::with_state(transport, handler, options, state);
    server.run().await.expect("server loop");
    let stats = server.stats();
    let (mut transport, handler) = server.into_parts();
    let mut messages = Vec::new();
    while let Some(message) = transport.pop_outbound() {
        messages.push(message);
    }
    (messages, handler, stats)
}

async fn emit(
    sink: &EventSink,
    message: Result<ServerMessage, StreamError>,
) -> Result<(), HandlerError> {
    sink.emit(message.expect("the turn stream is open"))
        .await
        .map_err(|_| HandlerError::new("sink_closed", "the session closed"))
}

/// A handler that drives one realistic turn: text, a tool call, an approval,
/// and a terminal event on cancel.
pub struct Scripted {
    state: Arc<SessionState>,
    pub starts: Vec<String>,
    pub approval_responses: usize,
    streams: HashMap<String, TurnStream>,
    approval_turns: HashMap<String, String>,
}

impl Scripted {
    pub fn new(state: Arc<SessionState>) -> Self {
        Self {
            state,
            starts: Vec::new(),
            approval_responses: 0,
            streams: HashMap::new(),
            approval_turns: HashMap::new(),
        }
    }
}

impl Handler for Scripted {
    async fn handle(
        &mut self,
        command: ClientMessage,
        sink: EventSink,
    ) -> Result<(), HandlerError> {
        match command {
            ClientMessage::StartTurn { id, turn_id, .. } => {
                self.starts.push(turn_id.clone());
                self.state
                    .request_approval("ap-1", &turn_id, "run_shell", 0, FAR_FUTURE);
                self.approval_turns
                    .insert("ap-1".to_string(), turn_id.clone());
                let mut stream = TurnStream::new(turn_id.clone(), AgentMode::Do);
                if let Some(id) = id {
                    stream = stream.with_request_id(id);
                }
                let digest = args_digest("{}");
                emit(&sink, stream.turn_started()).await?;
                emit(&sink, stream.delta("hello")).await?;
                emit(
                    &sink,
                    stream.tool_started("call-1", "run_shell", ToolCallArgs::summarize("{}")),
                )
                .await?;
                emit(
                    &sink,
                    stream.approval_request("ap-1", "run_shell", digest, FAR_FUTURE),
                )
                .await?;
                self.streams.insert(turn_id, stream);
            }
            ClientMessage::ApprovalResponse { id, .. } => {
                self.approval_responses += 1;
                if let Some(turn) = self.approval_turns.get(&id).cloned() {
                    if let Some(stream) = self.streams.get_mut(&turn) {
                        emit(&sink, stream.tool_finished("call-1", ToolOutcome::succeeded(3)))
                            .await?;
                        emit(&sink, stream.delta("done")).await?;
                    }
                }
            }
            ClientMessage::CancelTurn { turn_id, .. } => {
                if let Some(stream) = self.streams.get_mut(&turn_id) {
                    emit(&sink, stream.finish(TurnEndReason::Cancelled)).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Emit \`count\` deltas in one turn, then finish. Used by the resume tests.
pub struct Burst {
    pub count: usize,
}

impl Handler for Burst {
    async fn handle(
        &mut self,
        command: ClientMessage,
        sink: EventSink,
    ) -> Result<(), HandlerError> {
        if let ClientMessage::StartTurn { turn_id, .. } = command {
            let mut stream = TurnStream::new(turn_id, AgentMode::Do);
            emit(&sink, stream.turn_started()).await?;
            for index in 0..self.count {
                emit(&sink, stream.delta(format!("chunk {index}"))).await?;
            }
            emit(&sink, stream.finish(TurnEndReason::Completed)).await?;
        }
        Ok(())
    }
}

/// \`(request_id, command, duplicate)\` for every ack.
pub fn acks(messages: &[ServerMessage]) -> Vec<(Option<String>, String, bool)> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::CommandAck {
                request_id,
                command,
                duplicate,
                ..
            } => Some((request_id.clone(), command.clone(), *duplicate)),
            _ => None,
        })
        .collect()
}

/// \`(code, retryable, hint, request_id)\` for every error.
pub fn errors(messages: &[ServerMessage]) -> Vec<(String, bool, Option<String>, Option<String>)> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::Error {
                request_id,
                code,
                retryable,
                hint,
                ..
            } => Some((code.clone(), *retryable, hint.clone(), request_id.clone())),
            _ => None,
        })
        .collect()
}

/// Sequence numbers belonging to \`turn_id\`, in delivery order.
pub fn seqs(messages: &[ServerMessage], turn_id: &str) -> Vec<u64> {
    messages
        .iter()
        .filter(|message| message.turn_id() == Some(turn_id))
        .filter_map(ServerMessage::seq)
        .filter(|seq| *seq > 0)
        .collect()
}

/// The terminal events.
pub fn terminals(messages: &[ServerMessage]) -> Vec<(String, TurnEndReason, Option<String>)> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::TurnFinished {
                turn_id,
                reason,
                detail,
                ..
            } => Some((turn_id.clone(), *reason, detail.clone())),
            _ => None,
        })
        .collect()
}
