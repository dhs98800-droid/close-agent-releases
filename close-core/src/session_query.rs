//! Session-history query seam + provider registry.
//!
//! The five model-facing session_* tools (plus list_session / list_workspace)
//! mirror reference packages/experimental/tool-session-query and
//! tool-session-list. Core owns the contract, validation, formatting and
//! authorization shape; the durable SQLite store lives in close-gui, whose
//! DbSessionQuery implements SessionQueryProvider and is installed at startup
//! (so GUI and CLI share the same implementation).

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Metadata filters shared by session_search / session_event_search.
#[derive(Debug, Clone, Default)]
pub struct EventFilter {
    pub seq_from: Option<i64>,
    pub seq_to: Option<i64>,
    pub time_from: Option<String>,
    pub time_to: Option<String>,
    pub event_types: Vec<String>,
    pub session_ids: Vec<String>,
    pub created_at_from: Option<String>,
    pub created_at_to: Option<String>,
}

/// One workspace (in Close: the local workspace, whose sessions share cwd).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceSummary {
    pub path: String,
    pub session_count: usize,
}

/// Session list metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub message_count: usize,
}

/// One search hit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionSearchHit {
    pub session: SessionSummary,
    pub event: EventHit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventHit {
    pub session_id: String,
    pub seq: i64,
    pub role: String,
    pub timestamp: String,
    pub snippet: String,
}

/// A full event row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventFull {
    pub session_id: String,
    pub seq: i64,
    pub role: String,
    pub timestamp: String,
    pub content: String,
    #[serde(default)]
    pub tool_calls: Option<String>,
}

/// A compact neighbouring-event summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventPreview {
    pub seq: i64,
    pub role: String,
    pub timestamp: String,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventWindow {
    pub event: EventFull,
    pub before: Vec<EventPreview>,
    pub after: Vec<EventPreview>,
}

/// Session lineage around one target session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLineage {
    pub target: SessionSummary,
    pub ancestors: Vec<SessionSummary>,
    pub descendants: Vec<SessionSummary>,
    /// False when the lineage walk hit an authorization boundary (in Close's
    /// single-workspace store this stays true unless a row vanished).
    pub complete: bool,
}

/// Direct replacements/relationships of one event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventTrace {
    pub event: EventPreview,
    pub replacement: Option<EventPreview>,
    pub relationships: Vec<String>,
}

/// Durable session-history provider.
pub trait SessionQueryProvider: Send + Sync {
    fn list_sessions(&self, include_archived: bool) -> Result<Vec<SessionSummary>, String>;
    fn list_workspaces(&self) -> Result<Vec<WorkspaceSummary>, String>;
    fn session_exists(&self, session_id: &str) -> Result<Option<SessionSummary>, String>;
    fn search_sessions(
        &self,
        query: &str,
        filter: &EventFilter,
        max_results: usize,
    ) -> Result<Vec<SessionSearchHit>, String>;
    fn search_events(
        &self,
        session_id: &str,
        query: &str,
        filter: &EventFilter,
        max_results: usize,
    ) -> Result<Vec<EventHit>, String>;
    fn read_event(
        &self,
        session_id: &str,
        seq: i64,
        before: usize,
        after: usize,
    ) -> Result<EventWindow, String>;
    fn trace_session(&self, session_id: &str) -> Result<SessionLineage, String>;
    fn trace_event(&self, session_id: &str, seq: i64) -> Result<EventTrace, String>;
}

fn slot() -> &'static RwLock<Option<Arc<dyn SessionQueryProvider>>> {
    static PROVIDER: std::sync::OnceLock<RwLock<Option<Arc<dyn SessionQueryProvider>>>> =
        std::sync::OnceLock::new();
    PROVIDER.get_or_init(|| RwLock::new(None))
}

/// Install the process-wide session-query provider (host startup / tests).
pub fn set_provider(provider: Option<Arc<dyn SessionQueryProvider>>) {
    *slot().write() = provider;
}

/// The installed provider, if any.
pub fn provider() -> Option<Arc<dyn SessionQueryProvider>> {
    slot().read().clone()
}

/// Normalize and validate a search query (reference normalizeQuery).
pub fn normalize_query(raw: &str) -> Result<String, String> {
    let q = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if q.is_empty() {
        return Err("query must contain non-whitespace text".to_string());
    }
    if q.contains('\0') {
        return Err("query must not contain NUL".to_string());
    }
    Ok(q)
}

/// Collapse an event body into a single-line preview capped at max chars.
pub fn preview_of(content: &str, max: usize) -> String {
    let one_line = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let mut out: String = one_line.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
