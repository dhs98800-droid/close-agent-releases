use super::*;

use close_core::subagent_registry::{SendOutcome, WaitOutcome};

/// How long POST /api/agents/wait waits when the caller names no timeout.
const DEFAULT_AGENT_WAIT_SECS: u64 = 30;

/// The longest wait the route accepts, so a request can never hang forever.
const MAX_AGENT_WAIT_SECS: u64 = 300;

/// v5.3.1: handles for the sub-agents THIS process is running.
///
/// The registry is in memory inside the GUI server process, so what this
/// route lists are exactly the children the server itself dispatched. There
/// is no durable history here: a handle belongs to a running process.

/// The body of POST /api/agents/send.
#[derive(Deserialize, Default)]
pub(super) struct AgentSendBody {
    /// The short public id of the child (or its full task id).
    #[serde(default)]
    pub agent: String,
    /// The message to hand to the child.
    #[serde(default)]
    pub message: String,
}

/// The body of POST /api/agents/wait.
#[derive(Deserialize, Default)]
pub(super) struct AgentWaitBody {
    /// The short public id of the child (or its full task id).
    #[serde(default)]
    pub agent: String,
    /// How long to wait for the child, in seconds.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// The body of POST /api/agents/interrupt.
#[derive(Deserialize, Default)]
pub(super) struct AgentInterruptBody {
    /// The short public id of the child (or its full task id).
    #[serde(default)]
    pub agent: String,
}

/// GET /api/agents - the sub-agents this process is running right now.
pub(super) async fn api_agents_list() -> Response {
    let agents: Vec<serde_json::Value> = close_core::subagent_registry::list()
        .into_iter()
        .map(|view| {
            serde_json::json!({
                "id": view.id,
                "task": view.task,
                "status": view.status,
                "elapsed_ms": view.elapsed_ms,
                "messages_sent": view.messages_sent,
                "replies_pending": view.replies_pending,
                "summary": view.summary,
            })
        })
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "agents": agents,
        "count": agents.len(),
    }))
    .into_response()
}

/// POST /api/agents/send - hand a message to a running child.
///
/// A running child takes the message at its next step boundary; a child that
/// already finished starts a new round with the message.
pub(super) async fn api_agents_send(BomJson(req): BomJson<AgentSendBody>) -> Response {
    let id = req.agent.trim().to_string();
    if id.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_agent",
            "the agent id is required",
        );
    }
    match close_core::subagent_registry::send(&id, &req.message) {
        Ok(SendOutcome::Steered) => Json(serde_json::json!({
            "ok": true,
            "agent": id,
            "outcome": "steered",
        }))
        .into_response(),
        Ok(SendOutcome::Restarted) => Json(serde_json::json!({
            "ok": true,
            "agent": id,
            "outcome": "restarted",
        }))
        .into_response(),
        Err(err) => {
            tracing::warn!(agent = %id, error = %err, "refused to message a sub-agent");
            error_response(
                StatusCode::NOT_FOUND,
                "unknown_agent",
                &ascii_message(&err),
            )
        }
    }
}

/// POST /api/agents/wait - wait for the child's next message or result.
///
/// The wait is bounded so a request can never hang forever; the answer says
/// which of the three things happened.
pub(super) async fn api_agents_wait(BomJson(req): BomJson<AgentWaitBody>) -> Response {
    let id = req.agent.trim().to_string();
    if id.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_agent",
            "the agent id is required",
        );
    }
    let secs = req.timeout_secs.unwrap_or(DEFAULT_AGENT_WAIT_SECS).min(MAX_AGENT_WAIT_SECS);
    let timeout = Duration::from_secs(secs.max(1));
    // The registry wait blocks on a condition variable, so it must not run
    // on a runtime worker thread.
    let waited = tokio::task::spawn_blocking(move || {
        close_core::subagent_registry::wait(&id, timeout)
    })
    .await;
    match waited {
        Ok(Ok(WaitOutcome::Message(text))) => Json(serde_json::json!({
            "ok": true,
            "outcome": "message",
            "text": text,
        }))
        .into_response(),
        Ok(Ok(WaitOutcome::Finished(text))) => Json(serde_json::json!({
            "ok": true,
            "outcome": "finished",
            "text": text,
        }))
        .into_response(),
        Ok(Ok(WaitOutcome::Timeout)) => Json(serde_json::json!({
            "ok": true,
            "outcome": "timeout",
            "text": "",
        }))
        .into_response(),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "refused to wait for an unknown sub-agent");
            error_response(
                StatusCode::NOT_FOUND,
                "unknown_agent",
                &ascii_message(&err),
            )
        }
        Err(err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "wait_failed",
            &ascii_message(&err.to_string()),
        ),
    }
}

/// POST /api/agents/interrupt - ask a child to stop.
///
/// The stop is cooperative: the child winds down on its own, so the answer
/// says what was asked for, not what is already done.
pub(super) async fn api_agents_interrupt(BomJson(req): BomJson<AgentInterruptBody>) -> Response {
    let id = req.agent.trim().to_string();
    if id.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_agent",
            "the agent id is required",
        );
    }
    match close_core::subagent_registry::interrupt(&id) {
        Ok(message) => Json(serde_json::json!({
            "ok": true,
            "agent": id,
            "message": ascii_message(&message),
        }))
        .into_response(),
        Err(err) => {
            tracing::warn!(agent = %id, error = %err, "refused to interrupt an unknown sub-agent");
            error_response(
                StatusCode::NOT_FOUND,
                "unknown_agent",
                &ascii_message(&err),
            )
        }
    }
}
