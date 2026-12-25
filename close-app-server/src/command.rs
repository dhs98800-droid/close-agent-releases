//! Commands a front end sends to the kernel.
//!
//! Every command is a JSON object tagged with `type` in `snake_case`, the mirror
//! image of [crate::ServerMessage]. A command names the turn it affects
//! explicitly: the kernel may run more than one turn per process, and an
//! unqualified "cancel" would be ambiguous.
//!
//! # Request ids
//!
//! Every command carries an optional `id`. The server echoes it on the ack or the
//! error for that command, so a front end with several requests in flight can pair
//! answers by id instead of by position. A client that omits `id` is anonymous and
//! keeps the pre-1.1 behaviour; nothing about the session changes.
//!
//! `approval_response` is the one command whose `id` is **required**: it names the
//! approval being answered, and that same value is the correlation id of the ack.
//! Two ids on one message would be one too many.
//!
//! # Unknown tags
//!
//! An unrecognised `type` parses as [ClientMessage::Unknown] rather than a
//! transport error, so the session survives and the peer gets an `unknown_command`
//! error it can act on. A frame that is not JSON at all is still malformed and
//! still ends the connection.

use serde::{Deserialize, Serialize};

use crate::approval::ApprovalDecision;
use crate::protocol::ProtocolVersion;

/// How a session is allowed to act.
///
/// Mirrors `close_gui::dto::AgentMode` so the desktop shell and the CLI describe
/// the same two behaviours with the same words on the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// Read-only: inspect and propose, but ask before writing.
    Plan,
    /// Execute tools, including writes, without asking per call.
    #[default]
    Do,
}

/// The user's answer to a legacy [ClientMessage::ApproveTool].
///
/// Only the two answers the pre-1.1 flow has. Protocol-level approvals use
/// [ApprovalDecision], which also carries `allow_always`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Run the tool call.
    Approve,
    /// Skip the tool call.
    Deny,
}

/// Why a command was rejected before it reached the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// A command that must name a turn named none.
    #[error("command needs a non-empty turn_id")]
    EmptyTurnId,
    /// `start_turn` carried an empty prompt.
    #[error("start_turn needs a non-empty prompt")]
    EmptyPrompt,
    /// `approval_response` carried an empty approval id.
    #[error("approval_response needs a non-empty id")]
    EmptyApprovalId,
}

/// A command a front end sends to the kernel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// First message on every connection: announce the protocol version.
    Hello {
        /// Correlation id; echoed on `hello_ack`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The version the client speaks.
        protocol_version: ProtocolVersion,
        /// Free-form client name, for logs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_name: Option<String>,
    },
    /// Begin a turn.
    StartTurn {
        /// Correlation id; echoed on the ack and on `turn_started`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Caller-chosen identifier, echoed on every event of the turn.
        turn_id: String,
        /// The user's request.
        prompt: String,
        /// Initial mode; `set_mode` may change it mid-turn.
        #[serde(default)]
        mode: AgentMode,
    },
    /// Stop a running turn.
    CancelTurn {
        /// Correlation id; echoed on the ack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The turn to stop.
        turn_id: String,
        /// Why it was stopped, for the transcript.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Answer a pending tool approval in the pre-1.1 flow.
    ApproveTool {
        /// Correlation id; echoed on the ack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The `call_id` from `tool_call_started`.
        call_id: String,
        /// The user's answer.
        decision: Decision,
    },
    /// Answer a protocol-level [crate::ServerMessage::ApprovalRequest].
    ApprovalResponse {
        /// The approval id from `approval_request`; also the correlation id.
        id: String,
        /// The user's answer.
        decision: ApprovalDecision,
    },
    /// Change the mode of the session.
    SetMode {
        /// Correlation id; echoed on the ack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The new mode, applied to the next turn.
        mode: AgentMode,
    },
    /// Continue a turn after a reconnect, starting after `from_seq`.
    Resume {
        /// Correlation id; echoed on the ack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Session the turn belongs to. This server serves one session, so the
        /// field is accepted and ignored; it exists for an embedding that hosts
        /// several.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// The turn to continue.
        turn_id: String,
        /// The last sequence number the client already has; replay starts at +1.
        from_seq: u64,
    },
    /// Ask the server to shut down gracefully.
    Shutdown {
        /// Correlation id, accepted for uniformity; shutdown closes without an ack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// v1.2: authenticate a daemon connection. `close serve` requires this
    /// before `hello`; a single-connection kernel server ignores it.
    Authenticate {
        /// Correlation id; echoed on the ack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The bearer token the daemon started with.
        token: String,
    },
    /// v1.2: health probe over the protocol connection.
    Ping {
        /// Correlation id; echoed on the `pong`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// v1.2: create (or adopt) a named session inside the daemon.
    CreateSession {
        /// Correlation id; echoed on the `session_created`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Caller-chosen session id.
        session_id: String,
        /// Optional title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Optional working directory recorded for this session's turns.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// v1.2: submit a turn for a session. Several turns on one session run in
    /// FIFO order; the queue is durable across daemon restarts.
    SubmitTurn {
        /// Correlation id; echoed on the ack and `turn_started`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Session that owns the turn.
        session_id: String,
        /// Caller-chosen identifier, echoed on every event of the turn.
        turn_id: String,
        /// The user's request.
        prompt: String,
        /// Initial mode for this turn.
        #[serde(default)]
        mode: AgentMode,
    },
    /// v1.2: list sessions known to the daemon (persisted + in-memory state).
    ListSessions {
        /// Correlation id; echoed on the `session_list`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Include archived conversations.
        #[serde(default)]
        include_archived: bool,
    },
    /// A `type` tag this build does not know.
    ///
    /// Never constructed by a front end that follows this version; it exists so an
    /// unknown tag becomes a protocol error instead of a dead connection.
    #[serde(other)]
    Unknown,
}

impl ClientMessage {
    /// Every `type` this crate sends or accepts, for the documentation check.
    ///
    /// [Self::Unknown] is absent: it is a parse fallback, not a command a front end
    /// may send.
    pub const TAGS: [&'static str; 13] = [
        "hello",
        "start_turn",
        "cancel_turn",
        "approve_tool",
        "approval_response",
        "set_mode",
        "resume",
        "shutdown",
        "authenticate",
        "ping",
        "create_session",
        "submit_turn",
        "list_sessions",
    ];

    /// The correlation id the response must echo.
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Hello { id, .. }
            | Self::StartTurn { id, .. }
            | Self::CancelTurn { id, .. }
            | Self::ApproveTool { id, .. }
            | Self::SetMode { id, .. }
            | Self::Resume { id, .. }
            | Self::Shutdown { id }
            | Self::Authenticate { id, .. }
            | Self::Ping { id }
            | Self::CreateSession { id, .. }
            | Self::SubmitTurn { id, .. }
            | Self::ListSessions { id, .. } => id.as_deref(),
            Self::ApprovalResponse { id, .. } => Some(id.as_str()),
            Self::Unknown => None,
        }
    }

    /// The stable `snake_case` tag, for acks and error text.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::StartTurn { .. } => "start_turn",
            Self::CancelTurn { .. } => "cancel_turn",
            Self::ApproveTool { .. } => "approve_tool",
            Self::ApprovalResponse { .. } => "approval_response",
            Self::SetMode { .. } => "set_mode",
            Self::Resume { .. } => "resume",
            Self::Shutdown { .. } => "shutdown",
            Self::Authenticate { .. } => "authenticate",
            Self::Ping { .. } => "ping",
            Self::CreateSession { .. } => "create_session",
            Self::SubmitTurn { .. } => "submit_turn",
            Self::ListSessions { .. } => "list_sessions",
            Self::Unknown => "unknown",
        }
    }

    /// Reject a command that cannot be acted on.
    ///
    /// The transport delivers whatever it received; this is the cheap sanity
    /// check the server runs before touching kernel state.
    pub fn validate(&self) -> Result<(), CommandError> {
        match self {
            Self::StartTurn {
                turn_id, prompt, ..
            } => {
                if turn_id.trim().is_empty() {
                    return Err(CommandError::EmptyTurnId);
                }
                if prompt.trim().is_empty() {
                    return Err(CommandError::EmptyPrompt);
                }
                Ok(())
            }
            Self::CancelTurn { turn_id, .. } => {
                if turn_id.trim().is_empty() {
                    return Err(CommandError::EmptyTurnId);
                }
                Ok(())
            }
            Self::Resume { turn_id, .. } => {
                if turn_id.trim().is_empty() {
                    return Err(CommandError::EmptyTurnId);
                }
                Ok(())
            }
            Self::ApprovalResponse { id, .. } => {
                if id.trim().is_empty() {
                    return Err(CommandError::EmptyApprovalId);
                }
                Ok(())
            }
            Self::Authenticate { token, .. } => {
                if token.trim().is_empty() {
                    return Err(CommandError::EmptyApprovalId);
                }
                Ok(())
            }
            Self::CreateSession { session_id, .. } => {
                if session_id.trim().is_empty() {
                    return Err(CommandError::EmptyTurnId);
                }
                Ok(())
            }
            Self::SubmitTurn {
                session_id,
                turn_id,
                prompt,
                ..
            } => {
                if session_id.trim().is_empty() || turn_id.trim().is_empty() {
                    return Err(CommandError::EmptyTurnId);
                }
                if prompt.trim().is_empty() {
                    return Err(CommandError::EmptyPrompt);
                }
                Ok(())
            }
            Self::Hello { .. }
            | Self::ApproveTool { .. }
            | Self::SetMode { .. }
            | Self::Shutdown { .. }
            | Self::Ping { .. }
            | Self::ListSessions { .. }
            | Self::Unknown => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_commands_keep_the_old_wire_shape_and_ids_round_trip() {
        let anonymous: ClientMessage =
            serde_json::from_str(r#"{"type":"start_turn","turn_id":"t1","prompt":"hi"}"#)
                .expect("parse");
        assert_eq!(anonymous.request_id(), None);
        assert!(serde_json::to_value(&anonymous)
            .expect("value")
            .get("id")
            .is_none());
        let with_id: ClientMessage =
            serde_json::from_str(r#"{"type":"cancel_turn","id":"r-7","turn_id":"t1"}"#)
                .expect("parse");
        assert_eq!(with_id.request_id(), Some("r-7"));
    }

    #[test]
    fn an_unknown_tag_becomes_the_unknown_variant() {
        let message: ClientMessage =
            serde_json::from_str(r#"{"type":"restart"}"#).expect("parse");
        assert_eq!(message, ClientMessage::Unknown);
    }
}
