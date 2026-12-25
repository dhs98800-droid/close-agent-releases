//! Durable SQLite implementation of close_core::session_query::SessionQueryProvider.
//!
//! Backs the seven session_* tools in both the GUI and the CLI (both build the
//! shared registry through close_gui::tool_surface::register_shared_tools).

use std::sync::Arc;

use close_core::session_query::{
    preview_of, EventFilter, EventFull, EventHit, EventPreview, EventTrace, EventWindow,
    SessionLineage, SessionQueryProvider, SessionSearchHit, SessionSummary, WorkspaceSummary,
};
use crate::db::{Db, MessageRow, SessionRow};

pub struct DbSessionQuery {
    db: Arc<Db>,
}

impl DbSessionQuery {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    fn summary(&self, row: &SessionRow) -> SessionSummary {
        let message_count = self.db.list_messages(&row.id).map(|m| m.len()).unwrap_or(0);
        SessionSummary {
            id: row.id.clone(),
            title: row.title.clone(),
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
            kind: row.kind.clone(),
            archived: row.archived,
            message_count,
        }
    }

    fn events(&self, session_id: &str) -> Result<Vec<(i64, String, String, MessageRow)>, String> {
        let rows = self
            .db
            .list_messages(session_id)
            .map_err(|e| format!("cannot read messages for session {session_id}: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let seq = if row.seq > 0 { row.seq } else { row.id };
                let role = row.role.clone();
                let ts = row.created_at.clone();
                (seq, role, ts, row)
            })
            .collect())
    }
}

fn role_matches(types: &[String], role: &str) -> bool {
    if types.is_empty() {
        return true;
    }
    let role_l = role.to_ascii_lowercase();
    types.iter().any(|t| {
        let t = t.to_ascii_lowercase();
        t == role_l
            || t == "message"
            || t == "event"
            || (t == "user_message" && role_l == "user")
            || (t == "assistant_message" && role_l == "assistant")
            || (t == "tool_result" && role_l == "tool")
    })
}

fn in_range(seq: i64, ts: &str, filter: &EventFilter) -> bool {
    if let Some(from) = filter.seq_from {
        if seq < from {
            return false;
        }
    }
    if let Some(to) = filter.seq_to {
        if seq > to {
            return false;
        }
    }
    if let Some(from) = &filter.time_from {
        if ts < from.as_str() {
            return false;
        }
    }
    if let Some(to) = &filter.time_to {
        if ts > to.as_str() {
            return false;
        }
    }
    if !filter.event_types.is_empty() {
        // Caller already filtered by role for events; here we accept any when
        // the filter is not role-oriented (kept by the caller).
    }
    true
}

fn preview_of_message(seq: i64, row: &MessageRow) -> EventPreview {
    EventPreview {
        seq,
        role: row.role.clone(),
        timestamp: row.created_at.clone(),
        preview: preview_of(&row.content, 160),
    }
}

fn full_of(session_id: &str, seq: i64, row: &MessageRow) -> EventFull {
    EventFull {
        session_id: session_id.to_string(),
        seq,
        role: row.role.clone(),
        timestamp: row.created_at.clone(),
        content: row.content.clone(),
        tool_calls: row.tool_calls.as_ref().map(|v| v.to_string()),
    }
}

impl SessionQueryProvider for DbSessionQuery {
    fn list_sessions(&self, include_archived: bool) -> Result<Vec<SessionSummary>, String> {
        let rows = if include_archived {
            self.db.list_sessions_including_archived()
        } else {
            self.db.list_sessions()
        }
        .map_err(|e| format!("cannot list sessions: {e}"))?;
        Ok(rows.iter().map(|r| self.summary(r)).collect())
    }

    fn list_workspaces(&self) -> Result<Vec<WorkspaceSummary>, String> {
        let sessions = self.list_sessions(true)?;
        Ok(vec![WorkspaceSummary {
            path: "local".to_string(),
            session_count: sessions.len(),
        }])
    }

    fn session_exists(&self, session_id: &str) -> Result<Option<SessionSummary>, String> {
        let exists = self
            .db
            .session_exists(session_id)
            .map_err(|e| format!("cannot check session: {e}"))?;
        if !exists {
            return Ok(None);
        }
        let rows = self
            .db
            .list_sessions_including_archived()
            .map_err(|e| format!("cannot read session: {e}"))?;
        Ok(rows.iter().find(|r| r.id == session_id).map(|r| self.summary(r)))
    }

    fn search_sessions(
        &self,
        query: &str,
        filter: &EventFilter,
        max_results: usize,
    ) -> Result<Vec<SessionSearchHit>, String> {
        let query_l = query.to_lowercase();
        let rows = self
            .db
            .list_sessions_including_archived()
            .map_err(|e| format!("cannot list sessions: {e}"))?;
        let mut out = Vec::new();
        for row in &rows {
            if !filter.session_ids.is_empty() && !filter.session_ids.contains(&row.id) {
                continue;
            }
            if let Some(from) = &filter.created_at_from {
                if row.created_at.as_str() < from.as_str() {
                    continue;
                }
            }
            if let Some(to) = &filter.created_at_to {
                if row.created_at.as_str() > to.as_str() {
                    continue;
                }
            }
            let events = match self.events(&row.id) {
                Ok(e) => e,
                Err(_) => continue,
            };
            for (seq, role, ts, msg) in &events {
                if !role_matches(&filter.event_types, role) {
                    continue;
                }
                if !in_range(*seq, ts, filter) {
                    continue;
                }
                if msg.content.to_lowercase().contains(&query_l) {
                    out.push(SessionSearchHit {
                        session: self.summary(row),
                        event: EventHit {
                            session_id: row.id.clone(),
                            seq: *seq,
                            role: role.clone(),
                            timestamp: ts.clone(),
                            snippet: preview_of(&msg.content, 220),
                        },
                    });
                    break;
                }
            }
            if out.len() >= max_results {
                break;
            }
        }
        Ok(out)
    }

    fn search_events(
        &self,
        session_id: &str,
        query: &str,
        filter: &EventFilter,
        max_results: usize,
    ) -> Result<Vec<EventHit>, String> {
        let query_l = query.to_lowercase();
        let events = self.events(session_id)?;
        let mut out = Vec::new();
        for (seq, role, ts, msg) in &events {
            if !role_matches(&filter.event_types, role) {
                continue;
            }
            if !in_range(*seq, ts, filter) {
                continue;
            }
            if msg.content.to_lowercase().contains(&query_l) {
                out.push(EventHit {
                    session_id: session_id.to_string(),
                    seq: *seq,
                    role: role.clone(),
                    timestamp: ts.clone(),
                    snippet: preview_of(&msg.content, 220),
                });
                if out.len() >= max_results {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn read_event(
        &self,
        session_id: &str,
        seq: i64,
        before: usize,
        after: usize,
    ) -> Result<EventWindow, String> {
        let events = self.events(session_id)?;
        let idx = events
            .iter()
            .position(|(s, _, _, _)| *s == seq)
            .ok_or_else(|| format!("unknown event seq {seq} in session {session_id}"))?;
        let (_, _, _, msg) = &events[idx];
        let begin = idx.saturating_sub(before);
        let end = (idx + 1 + after).min(events.len());
        Ok(EventWindow {
            event: full_of(session_id, seq, msg),
            before: events[begin..idx]
                .iter()
                .map(|(s, _, _, m)| preview_of_message(*s, m))
                .collect(),
            after: events[idx + 1..end]
                .iter()
                .map(|(s, _, _, m)| preview_of_message(*s, m))
                .collect(),
        })
    }

    fn trace_session(&self, session_id: &str) -> Result<SessionLineage, String> {
        let target = self
            .session_exists(session_id)?
            .ok_or_else(|| format!("unknown session {session_id}"))?;
        // Close stores conversations flat (no parent-session column); forks are
        // independent copies, so the honest lineage is the target alone.
        Ok(SessionLineage {
            target,
            ancestors: Vec::new(),
            descendants: Vec::new(),
            complete: true,
        })
    }

    fn trace_event(&self, session_id: &str, seq: i64) -> Result<EventTrace, String> {
        let events = self.events(session_id)?;
        let idx = events
            .iter()
            .position(|(s, _, _, _)| *s == seq)
            .ok_or_else(|| format!("unknown event seq {seq} in session {session_id}"))?;
        let (_, _, _, msg) = &events[idx];
        let mut relationships = Vec::new();
        if msg.role == "assistant" {
            if let Some(tc) = &msg.tool_calls {
                relationships.push(format!("tool_calls: {}", preview_of(&tc.to_string(), 200)));
            }
        }
        if msg.role == "tool" {
            relationships.push("tool_result".to_string());
        }
        if msg.role == "system" {
            relationships.push("compaction_summary".to_string());
        }
        // A later system message (compaction summary) supersedes earlier events.
        let replacement = events[idx + 1..]
            .iter()
            .find(|(_, role, _, _)| role == "system")
            .map(|(s, _, _, m)| preview_of_message(*s, m));
        Ok(EventTrace {
            event: preview_of_message(seq, msg),
            replacement,
            relationships,
        })
    }
}
