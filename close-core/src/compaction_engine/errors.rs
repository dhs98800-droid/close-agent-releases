use super::*;

impl fmt::Display for CompactionConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompactionConfigError::UnknownKey(key) => {
                write!(f, "BasicCompactionConfig: unknown key \"{key}\"")
            }
            CompactionConfigError::InvalidValue { key, message } => write!(f, "{key}: {message}"),
            CompactionConfigError::DuplicatePolicy { provider, model } => write!(
                f,
                "BasicCompactionConfig: duplicate model policy for {provider}/{model}"
            ),
            CompactionConfigError::TargetPressure {
                target_key,
                message,
            } => {
                write!(f, "compaction-basic: {target_key}: {message}")
            }
        }
    }
}

impl std::error::Error for CompactionConfigError {}

impl ManualCompactionErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ManualCompactionErrorCode::Busy => "busy",
            ManualCompactionErrorCode::Cancelled => "cancelled",
            ManualCompactionErrorCode::Changed => "changed",
            ManualCompactionErrorCode::Summary => "summary",
            ManualCompactionErrorCode::Commit => "commit",
            ManualCompactionErrorCode::Persistence => "persistence",
        }
    }

    /// Human-facing outcome text (reference command-compact parity).
    pub fn user_message(self) -> &'static str {
        match self {
            ManualCompactionErrorCode::Busy => {
                "Compaction is unavailable because this process has an active compaction, or the agent is not idle."
            }
            ManualCompactionErrorCode::Cancelled => "Compaction cancelled.",
            ManualCompactionErrorCode::Changed => {
                "The history selected for compaction changed before it could be replaced. The attempt is recorded in the session log."
            }
            ManualCompactionErrorCode::Summary => {
                "Compaction could not produce a useful summary. The attempt is recorded in the session log."
            }
            ManualCompactionErrorCode::Commit => {
                "Compaction did not finish cleanly; some session history may have changed. Inspect the current session state before retrying."
            }
            ManualCompactionErrorCode::Persistence => {
                "Compaction finished, but the session could not be saved."
            }
        }
    }
}

impl ManualCompactionError {
    pub fn new(code: ManualCompactionErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            cause: None,
        }
    }

    pub fn with_cause(mut self, cause: impl ToString) -> Self {
        self.cause = Some(cause.to_string());
        self
    }
}

impl fmt::Display for ManualCompactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ManualCompactionError {}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairingError::MissingSeq(seq) => {
                write!(f, "compaction: seq {seq} is not a current surface node")
            }
            PairingError::OrphanResult { seq, call_id } => {
                write!(
                    f,
                    "compaction: tool result at seq {seq} has no matching call ({call_id})"
                )
            }
            PairingError::DuplicateCall(id) => write!(f, "compaction: duplicate tool call id {id}"),
        }
    }
}

impl std::error::Error for PairingError {}

impl fmt::Display for CompactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompactionError::Config(e) => write!(f, "{e}"),
            CompactionError::Manual(e) => write!(f, "{e}"),
            CompactionError::SurfaceChanged(m)
            | CompactionError::Summary(m)
            | CompactionError::Commit(m)
            | CompactionError::Persistence(m)
            | CompactionError::InvalidRegion(m)
            | CompactionError::NoSafeRange(m)
            | CompactionError::StillAboveThreshold(m)
            | CompactionError::Busy(m)
            | CompactionError::PruneConfig(m) => write!(f, "{m}"),
            CompactionError::ImageOffloadRequired { count } => {
                write!(
                    f,
                    "image offload required for {count} retained occurrence(s)"
                )
            }
            CompactionError::Pairing(e) => write!(f, "{e}"),
            CompactionError::Meter(e) => write!(f, "{e}"),
            CompactionError::Cancelled => write!(f, "compaction cancelled"),
        }
    }
}

impl std::error::Error for CompactionError {}

impl From<CompactionConfigError> for CompactionError {
    fn from(e: CompactionConfigError) -> Self {
        CompactionError::Config(e)
    }
}

impl From<MeterError> for CompactionError {
    fn from(e: MeterError) -> Self {
        CompactionError::Meter(e)
    }
}

impl From<PairingError> for CompactionError {
    fn from(e: PairingError) -> Self {
        CompactionError::Pairing(e)
    }
}

impl From<ManualCompactionError> for CompactionError {
    fn from(e: ManualCompactionError) -> Self {
        CompactionError::Manual(e)
    }
}

impl CompactionError {
    pub fn manual_code(&self) -> Option<ManualCompactionErrorCode> {
        match self {
            CompactionError::Manual(e) => Some(e.code),
            _ => None,
        }
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<(), CompactionError> {
        if self.is_cancelled() {
            Err(CompactionError::Cancelled)
        } else {
            Ok(())
        }
    }
}
