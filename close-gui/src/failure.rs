//! v3.0 R3-B: one failure has ONE exit.
//!
//! Before this module a broken turn took two paths that did not meet: the
//! runtime logged an error and broadcast `Error` + `StatusChanged{failed}`, but
//! no `turn_outcome` was ever emitted, so the transcript's closing line was
//! whatever the last event implied. Meanwhile `terminal_from_loop` turned any
//! ending it did not recognise into `done`.
//!
//! `failure_outcome` is now the single place a failure becomes an event, and it
//! always emits the error-level log and the failed terminal together - a caller
//! cannot produce one without the other.

use close_core::turn_outcome::failure_stage;

use crate::events::{AgentEvent, EvidenceDto};

/// Build the transcript's closing line for a failed turn, and log it once.
///
/// The log is `error!` because a failed turn is not a warning: the stage and
/// the cause are both on the line, so an operator can find it without reading
/// the transcript.
pub fn failure_outcome(task_id: &str, cause: &str) -> AgentEvent {
    let stage = failure_stage(cause);
    tracing::error!(
        task_id = %task_id,
        stage = stage,
        error = %cause,
        "turn failed"
    );
    AgentEvent::TurnOutcome {
        task_id: Some(task_id.to_string()),
        terminal: "failed".to_string(),
        downgrade_reason: None,
        evidence: EvidenceDto {
            files: Vec::new(),
            commands: Vec::new(),
            notes: vec![format!("{stage}: {cause}")],
        },
        stage: Some(stage.to_string()),
        cause: Some(cause.to_string()),
        // v3.0.3 F3: a classified failure is not a wall-clock timeout.
        limit_secs: None,
    }
}
