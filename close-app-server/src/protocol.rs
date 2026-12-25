//! Protocol version, the `hello» / `hello_ack» handshake, and its errors.
//!
//! # Versioning policy
//!
//! Versions are `major.minor» and follow one rule: **the major must match**.
//! A minor bump only adds optional fields or new message tags, so a peer speaking
//! an older minor can still parse everything it understands; the negotiated
//! version is therefore the *lower* of the two minors. A major bump means a tag
//! was renamed, a field changed meaning, or a required field was added, and the
//! handshake refuses it instead of letting a half-understood session run.
//!
//! `PROTOCOL_VERSION» is the version this crate speaks. `negotiate» is the only
//! supported way to decide whether a peer may connect: on success it answers with
//! a `crate::ServerMessage::HelloAck», and on a major mismatch it answers with a
//! readable `HandshakeError» which can be turned into the wire error event the
//! peer will actually see.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ServerMessage;

/// The protocol version implemented by this build.
///
/// Compare with [`ProtocolVersion::is_compatible_with»] or let [`negotiate»] do
/// it; never order versions by their `Display» form.
///
/// 1.1 adds the optional request `id`, `command_ack`, `approval_request` /
/// `approval_response`, `resume`, `capabilities`, `error.hint` and
/// `turn_finished.detail`. Every one of them is optional or a new tag, so a 1.0
/// peer keeps working and negotiates down to 1.0.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(1, 2);

/// A `major.minor» wire protocol version.
///
/// On the wire it is the string `"1.0"», not a two-field object, so a log line or
/// an error message can quote it verbatim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    /// Breaking-change counter. Peers must agree on this number.
    pub major: u16,
    /// Additive-change counter. Peers may differ; the lower one wins.
    pub minor: u16,
}

impl ProtocolVersion {
    /// Build a version from its two components.
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    /// Whether the two versions can talk at all, i.e. share a major.
    ///
    /// Minor differences are compatible in both directions: a minor bump only
    /// adds optional fields, which an older peer ignores.
    pub fn is_compatible_with(self, other: Self) -> bool {
        self.major == other.major
    }

    /// The version both peers can speak: the higher major, the lower minor.
    ///
    /// Only meaningful for compatible versions; [`negotiate»] performs that check
    /// and returns an error for a major mismatch instead of intersecting.
    pub fn intersect(self, other: Self) -> Self {
        Self::new(self.major.max(other.major), self.minor.min(other.minor))
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for ProtocolVersion {
    type Err = VersionParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let (major, minor) = raw
            .split_once('.')
            .ok_or_else(|| VersionParseError::Shape {
                input: raw.to_string(),
            })?;
        let major = major
            .parse::<u16>()
            .map_err(|_| VersionParseError::Number {
                input: raw.to_string(),
                component: "major",
            })?;
        let minor = minor
            .parse::<u16>()
            .map_err(|_| VersionParseError::Number {
                input: raw.to_string(),
                component: "minor",
            })?;
        Ok(Self::new(major, minor))
    }
}

impl Serialize for ProtocolVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ProtocolVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// Why a string was not a `major.minor» version.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VersionParseError {
    /// No dot separator at all.
    #[error("malformed protocol version `{input}»: expected `major.minor», e.g. `1.0»")]
    Shape {
        /// The string that failed to parse.
        input: String,
    },
    /// A component was not an unsigned 16-bit number.
    #[error("malformed protocol version `{input}»: `{component}» is not a number")]
    Number {
        /// The string that failed to parse.
        input: String,
        /// Which component was wrong (`major» or `minor»).
        component: &'static str,
    },
}

/// Why a peer's handshake was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandshakeError {
    /// The peer speaks a different major version.
    #[error("incompatible close-app-server protocol: client speaks {client}, server speaks {server}; major versions must match (a minor mismatch is fine and negotiates down to the lower minor)")]
    MajorMismatch {
        /// What the client announced in its `hello».
        client: ProtocolVersion,
        /// What this build implements ([`PROTOCOL_VERSION»]).
        server: ProtocolVersion,
    },
}

impl HandshakeError {
    /// The machine-readable `code» the wire error carries.
    ///
    /// Stable across minor versions: clients may match on it.
    pub fn code(&self) -> &'static str {
        match self {
            Self::MajorMismatch { .. } => "incompatible_protocol_version",
        }
    }

    /// Whether retrying the same handshake with the same version could ever
    /// succeed. It cannot: the fix is upgrading one of the two sides.
    pub fn retryable(&self) -> bool {
        false
    }

    /// The [`ServerMessage::Error»] the peer should be told about before the
    /// connection is closed.
    ///
    /// The error is not turn-scoped, so it carries `turn_id: None» and `seq: 0»
    /// (see [`crate::event»] for the reserved-sequence rule).
    pub fn into_message(self) -> ServerMessage {
        ServerMessage::Error {
            request_id: None,
            turn_id: None,
            seq: 0,
            code: self.code().to_string(),
            message: self.to_string(),
            retryable: self.retryable(),
            hint: crate::error::ErrorCode::IncompatibleProtocolVersion
                .hint()
                .map(str::to_string),
        }
    }
}

/// Answer a client's `hello».
///
/// Returns the `hello_ack» to send when the majors match, carrying the version
/// both sides will speak ([`ProtocolVersion::intersect»]) plus this build's
/// package version for logs. Returns [`HandshakeError::MajorMismatch»] when they
/// do not; the caller is expected to forward
/// [`HandshakeError::into_message»] and then close the session.
pub fn negotiate(client: ProtocolVersion) -> Result<ServerMessage, HandshakeError> {
    let server = PROTOCOL_VERSION;
    if !client.is_compatible_with(server) {
        return Err(HandshakeError::MajorMismatch { client, server });
    }
    Ok(ServerMessage::HelloAck {
        request_id: None,
        protocol_version: client.intersect(server),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        capabilities: crate::capability::capabilities(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_round_trips_as_a_string() {
        let json = serde_json::to_string(&ProtocolVersion::new(3, 14)).expect("serialize");
        assert_eq!(json, "\"3.14\"");
        let back: ProtocolVersion = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, ProtocolVersion::new(3, 14));
    }

    #[test]
    fn malformed_version_is_rejected_with_a_readable_message() {
        let err: VersionParseError = "1".parse::<ProtocolVersion>().expect_err("no dot");
        assert!(err.to_string().contains("expected"));
        assert!(err.to_string().contains("1"));
    }
}
