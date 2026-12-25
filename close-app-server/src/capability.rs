//! What this build can do, advertised in `hello_ack`.
//!
//! A capability is only advertised when a test exercises its mechanism. `image`
//! and `canvas` are absent because no message carries either.

/// One protocol capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    RequestId,
    Resume,
    Approval,
    Cancel,
    IdempotentStart,
    ErrorHint,
    /// v1.2: `close serve` daemon — token auth, ping, sessions and queued turns.
    Serve,
}

impl Capability {
    fn serve_name() -> &'static str {
        "serve"
    }
}

impl Capability {
    /// Every capability this build implements.
    pub const ALL: [Self; 7] = [
        Self::RequestId,
        Self::Resume,
        Self::Approval,
        Self::Cancel,
        Self::IdempotentStart,
        Self::ErrorHint,
        Self::Serve,
    ];

    /// The stable wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequestId => "request_id",
            Self::Resume => "resume",
            Self::Approval => "approval",
            Self::Cancel => "cancel",
            Self::IdempotentStart => "idempotent_start",
            Self::ErrorHint => "error_hint",
            Self::Serve => Self::serve_name(),
        }
    }
}

/// The wire form of [Capability::ALL], in declaration order.
pub fn capabilities() -> Vec<String> {
    Capability::ALL
        .iter()
        .map(|capability| capability.as_str().to_string())
        .collect()
}

