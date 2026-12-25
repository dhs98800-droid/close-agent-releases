//! The one error shape every refusal uses: `{ code, message, retriable, hint }`.
//!
//! [ErrorCode] owns every string the protocol produces, so a server path cannot
//! invent a loose error string a front end has no branch for.

use crate::ServerMessage;

/// A machine-readable error code the protocol itself can produce.
///
/// The list is closed on purpose: adding one is a minor protocol change, and every
/// code has a row in `docs/v3/PROTOCOL.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    IncompatibleProtocolVersion,
    HandshakeRequired,
    AlreadyHandshaked,
    InvalidCommand,
    UnknownCommand,
    UnknownTurn,
    ResyncNeeded,
    ApprovalExpired,
    ApprovalUnknown,
    /// v3.0.5 (B-09): the peer named a session this server does not serve.
    ///
    /// The server hosts ONE session. The old shape accepted resume.session and
    /// ignored it, so a multi-session client believed its resume had landed on
    /// the right conversation when it had landed on the only one there is.
    /// Refusing is the honest answer.
    SessionUnsupported,
    /// v3.0.5 (B-11): the DOMAIN (a tool, a provider, the kernel) failed.
    ///
    /// Every handler failure used to travel as a free-form string, so a front
    /// end had no branch for it and a typo in a handler silently became a new
    /// "code". The wire keeps a string (it is a stable, versioned shape), but
    /// the string is now produced by this table: a known domain code passes
    /// through, an unknown one collapses to this variant.
    HandlerError,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IncompatibleProtocolVersion => "incompatible_protocol_version",
            Self::HandshakeRequired => "handshake_required",
            Self::AlreadyHandshaked => "already_handshaked",
            Self::InvalidCommand => "invalid_command",
            Self::UnknownCommand => "unknown_command",
            Self::UnknownTurn => "unknown_turn",
            Self::ResyncNeeded => "resync_needed",
            Self::ApprovalExpired => "approval_expired",
            Self::ApprovalUnknown => "approval_unknown",
            Self::SessionUnsupported => "session_unsupported",
            Self::HandlerError => "handler_error",
        }
    }

    pub fn retriable(self) -> bool {
        match self {
            Self::HandshakeRequired | Self::ResyncNeeded => true,
            Self::IncompatibleProtocolVersion
            | Self::AlreadyHandshaked
            | Self::InvalidCommand
            | Self::UnknownCommand
            | Self::UnknownTurn
            | Self::ApprovalExpired
            | Self::ApprovalUnknown
            | Self::SessionUnsupported
            | Self::HandlerError => false,
        }
    }

    pub fn hint(self) -> Option<&'static str> {
        match self {
            Self::IncompatibleProtocolVersion => Some("upgrade one side so both speak the same major version"),
            Self::HandshakeRequired => Some("send hello first, then retry"),
            Self::AlreadyHandshaked => Some("open a new connection to renegotiate"),
            Self::InvalidCommand => Some("fill the required fields and resend"),
            Self::UnknownCommand => Some("check the type tag against docs/v3/PROTOCOL.md"),
            Self::UnknownTurn => Some("resume needs a turn_id this session started"),
            Self::ResyncNeeded => Some("drop the local cache and rebuild from a full snapshot"),
            Self::ApprovalExpired => Some("start the tool call again to get a fresh approval"),
            Self::ApprovalUnknown => Some("the approval id is stale; wait for a new approval_request"),
            Self::SessionUnsupported => {
                Some("this server hosts one session; leave the session field empty")
            }
            Self::HandlerError => {
                Some("read the message; the failure came from the agent, not from the protocol")
            }
        }
    }

    /// Parse a wire code back into the closed table.
    ///
    /// v3.0.5 (B-11): the ONE door a free-form handler code may enter through.
    /// A known code survives; anything else becomes [Self::HandlerError], so the
    /// set of codes a front end must branch on stays closed.
    pub fn from_wire(code: &str) -> Self {
        match code {
            "incompatible_protocol_version" => Self::IncompatibleProtocolVersion,
            "handshake_required" => Self::HandshakeRequired,
            "already_handshaked" => Self::AlreadyHandshaked,
            "invalid_command" => Self::InvalidCommand,
            "unknown_command" => Self::UnknownCommand,
            "unknown_turn" => Self::UnknownTurn,
            "resync_needed" => Self::ResyncNeeded,
            "approval_expired" => Self::ApprovalExpired,
            "approval_unknown" => Self::ApprovalUnknown,
            "session_unsupported" => Self::SessionUnsupported,
            "handler_error" => Self::HandlerError,
            _ => Self::HandlerError,
        }
    }
}

/// One refusal, in the shape the wire carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError {
    /// Stable code.
    pub code: ErrorCode,
    /// Human-readable explanation.
    pub message: String,
    /// Whether the same request may succeed later.
    pub retriable: bool,
    /// What to do next, when there is something to say.
    pub hint: Option<String>,
}

impl ProtocolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retriable: code.retriable(),
            hint: code.hint().map(str::to_string),
        }
    }

    /// The wire message, echoing `request_id` when the failing request had one.
    ///
    /// Protocol-level errors carry `seq: 0` and no turn; pass `turn_id` only when
    pub fn into_message(
        self,
        request_id: Option<String>,
        turn_id: Option<String>,
    ) -> ServerMessage {
        ServerMessage::Error {
            request_id,
            turn_id,
            seq: 0,
            code: self.code.as_str().to_string(),
            message: self.message,
            retryable: self.retriable,
            hint: self.hint,
        }
    }
}

