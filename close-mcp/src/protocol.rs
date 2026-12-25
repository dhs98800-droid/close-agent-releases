//! MCP protocol revisions: the one this client offers, the ones it can still
//! drive, and how a server's `initialize` answer is checked.
//!
//! The revision is negotiated once per session. Sending a version and then
//! ignoring the server's answer is how a client ends up "connected" to a server
//! it cannot actually talk to: the next `tools/list` fails with a confusing
//! method/field error instead of naming the real cause. So the answer is checked
//! here and a mismatch becomes a readable, actionable error.
//!
//! # Compatibility
//!
//! This client offers [`PROTOCOL_VERSION`] (`2025-06-18`). If the server answers
//! with an older revision listed in [`SUPPORTED_VERSIONS`] the session continues
//! on that revision and the caller can see the downgrade through
//! [`Negotiation::is_downgrade`]. Anything else — an unknown revision, or a
//! server that reports none — is refused before any other request is sent.
//!
//! Being listed in [`SUPPORTED_VERSIONS`] means "the JSON-RPC methods this client
//! uses (`initialize`, `notifications/initialized`, `tools/list`, `tools/call`)
//! exist in that revision"; it does not mean every feature of the newer revision
//! is emulated for the older one (see the module docs of `crate::client`).

/// The revision this client offers in `initialize`.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Revisions this client can operate with, newest first.
///
/// * `2025-06-18` — current: Streamable HTTP, `MCP-Protocol-Version` header.
/// * `2025-03-26` — Streamable HTTP introduced, HTTP+SSE deprecated.
/// * `2024-11-05` — original revision, HTTP+SSE only.
pub const SUPPORTED_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// Outcome of checking the server's `initialize` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Negotiation {
    /// The server agreed to the revision we offered.
    Agreed(String),
    /// The server speaks an older revision we still understand; the session
    /// continues on the server's revision.
    Older {
        /// The revision this client offered.
        requested: String,
        /// The (older, supported) revision the server answered with.
        server: String,
    },
}

impl Negotiation {
    /// The revision the session will actually use.
    pub fn version(&self) -> &str {
        match self {
            Self::Agreed(v) => v,
            Self::Older { server, .. } => server,
        }
    }

    /// True when the server answered with an older revision than we offered.
    pub fn is_downgrade(&self) -> bool {
        matches!(self, Self::Older { .. })
    }
}

/// A server answered `initialize` with a revision this client cannot drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolMismatch {
    /// The revision this client offered.
    pub offered: String,
    /// The revision the server reported, if it reported one at all.
    pub server: Option<String>,
}

impl std::fmt::Display for ProtocolMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.server {
            Some(version) => write!(
                f,
                "the server speaks MCP protocol revision '{version}', which this client cannot use;                  offered '{}', supported: {}",
                self.offered,
                supported_list()
            ),
            None => write!(
                f,
                "the server reported no protocolVersion in its initialize result, so the session \
                 cannot be trusted; offered '{}', supported: {}",
                self.offered,
                supported_list()
            ),
        }
    }
}

impl std::error::Error for ProtocolMismatch {}

/// `"2025-06-18, 2025-03-26, 2024-11-05"` — for error and log messages.
pub fn supported_list() -> String {
    SUPPORTED_VERSIONS.join(", ")
}

/// True when this client can drive `version`.
pub fn is_supported(version: &str) -> bool {
    let version = version.trim();
    SUPPORTED_VERSIONS.contains(&version)
}

/// Check the server's `initialize` answer against what this client offers.
///
/// `server` is the `protocolVersion` field of the `initialize` result; values are
/// trimmed, because trailing whitespace from a hand-written server is common and
/// harmless.
pub fn negotiate(offered: &str, server: Option<&str>) -> Result<Negotiation, ProtocolMismatch> {
    let Some(raw) = server else {
        return Err(ProtocolMismatch { offered: offered.to_string(), server: None });
    };
    let version = raw.trim();
    if version.is_empty() {
        // Blank is "reported nothing", not "reported a version we dislike": the
        // caller needs the difference, because the fixes are different too.
        return Err(ProtocolMismatch { offered: offered.to_string(), server: None });
    }
    if version == offered.trim() {
        return Ok(Negotiation::Agreed(version.to_string()));
    }
    if is_supported(version) {
        return Ok(Negotiation::Older {
            requested: offered.trim().to_string(),
            server: version.to_string(),
        });
    }
    Err(ProtocolMismatch { offered: offered.to_string(), server: Some(version.to_string()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offered_revision_is_agreed() {
        let n = negotiate(PROTOCOL_VERSION, Some("2025-06-18")).expect("same revision");
        assert_eq!(n, Negotiation::Agreed("2025-06-18".into()));
        assert_eq!(n.version(), PROTOCOL_VERSION);
        assert!(!n.is_downgrade());
    }

    #[test]
    fn an_older_supported_revision_is_accepted_as_a_downgrade() {
        let n = negotiate(PROTOCOL_VERSION, Some("2024-11-05")).expect("older revision is usable");
        assert!(n.is_downgrade());
        assert_eq!(n.version(), "2024-11-05");
    }

    #[test]
    fn surrounding_whitespace_in_the_answer_is_tolerated() {
        let n = negotiate(PROTOCOL_VERSION, Some(" 2025-06-18 ")).expect("trimmed");
        assert_eq!(n.version(), "2025-06-18");
    }

    #[test]
    fn an_unknown_revision_names_both_sides_in_the_error() {
        let err = negotiate(PROTOCOL_VERSION, Some("1999-01-01")).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("1999-01-01"), "{text}");
        assert!(text.contains(PROTOCOL_VERSION), "{text}");
        assert!(text.contains("2024-11-05"), "the supported list must be visible: {text}");
    }

    #[test]
    fn a_missing_revision_is_refused_with_a_readable_reason() {
        let err = negotiate(PROTOCOL_VERSION, None).unwrap_err();
        assert_eq!(err.server, None);
        assert!(err.to_string().contains("no protocolVersion"), "{err}");
        let err = negotiate(PROTOCOL_VERSION, Some("   ")).unwrap_err();
        assert!(err.to_string().contains("no protocolVersion"), "{err}");
    }

    #[test]
    fn support_is_about_the_known_revisions_only() {
        assert!(is_supported("2025-06-18"));
        assert!(is_supported(" 2025-03-26 "));
        assert!(!is_supported("2025-07-01"));
        assert!(!is_supported(""));
    }
}
