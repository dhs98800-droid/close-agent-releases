//! Model-facing session-history tools: session_search, session_event_search,
//! session_trace, session_event_trace, session_event_read, list_session,
//! list_workspace. Contracts follow reference docs/tool-catalog.md
//! (packages/experimental/tool-session-query + tool-session-list).

use crate::session_query::{
    self, EventFilter, EventFull, EventHit, EventPreview, EventTrace, EventWindow, SessionLineage,
    SessionSearchHit, SessionSummary,
};
use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};
use serde_json::Value;

fn need_provider(tool: &str) -> anyhow::Result<std::sync::Arc<dyn session_query::SessionQueryProvider>> {
    session_query::provider().ok_or_else(|| {
        anyhow::anyhow!(
            "{tool}: session history store is unavailable — no session-query provider is connected in this host"
        )
    })
}

fn opt_i64(args: &Value, key: &str, tool: &str) -> anyhow::Result<Option<i64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_i64() {
            Some(n) if n >= 0 => Ok(Some(n)),
            Some(n) => Err(anyhow::anyhow!(
                "{tool}: '{key}' must be a non-negative integer (got {n})"
            )),
            None => Err(anyhow::anyhow!(
                "{tool}: '{key}' must be a non-negative integer"
            )),
        },
    }
}

fn opt_usize(args: &Value, key: &str, tool: &str) -> anyhow::Result<Option<usize>> {
    Ok(opt_i64(args, key, tool)?.map(|n| n as usize))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn str_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn current_session(tool: &str) -> anyhow::Result<String> {
    let ctx = crate::tool_ctx::current_or_default();
    let id = if !ctx.session_id.trim().is_empty() {
        ctx.session_id.clone()
    } else if !ctx.owner_id.trim().is_empty() && ctx.owner_id != "default" {
        ctx.owner_id.clone()
    } else {
        String::new()
    };
    if id.is_empty() {
        return Err(anyhow::anyhow!(
            "{tool}: no session_id given and the calling session has no id"
        ));
    }
    Ok(id)
}

fn target_session(args: &Value, tool: &str) -> anyhow::Result<String> {
    match opt_str(args, "session_id") {
        Some(id) => Ok(id),
        None => current_session(tool),
    }
}

fn build_filter(args: &Value, tool: &str, session_search: bool) -> anyhow::Result<EventFilter> {
    let mut f = EventFilter {
        seq_from: if session_search { opt_i64(args, "event_seq_from", tool)? } else { opt_i64(args, "seq_from", tool)? },
        seq_to: if session_search { opt_i64(args, "event_seq_to", tool)? } else { opt_i64(args, "seq_to", tool)? },
        time_from: if session_search { opt_str(args, "event_time_from") } else { opt_str(args, "time_from") },
        time_to: if session_search { opt_str(args, "event_time_to") } else { opt_str(args, "time_to") },
        event_types: if session_search { str_list(args, "event_types") } else { str_list(args, "event_types") },
        session_ids: str_list(args, "session_ids"),
        created_at_from: opt_str(args, "created_at_from"),
        created_at_to: opt_str(args, "created_at_to"),
    };
    if let (Some(a), Some(b)) = (f.seq_from, f.seq_to) {
        if a > b {
            return Err(anyhow::anyhow!(
                "{tool}: seq_from must be less than or equal to seq_to"
            ));
        }
    }
    if let (Some(a), Some(b)) = (&f.created_at_from, &f.created_at_to) {
        if a > b {
            return Err(anyhow::anyhow!(
                "{tool}: created_at_from must be less than or equal to created_at_to"
            ));
        }
    }
    // Keep clippy quiet about a mutable binding that is returned as-is.
    f.event_types.retain(|s| !s.is_empty());
    Ok(f)
}

fn format_session(hit: &SessionSearchHit) -> String {
    format!(
        "session {} \"{}\" ({} events) seq={} role={} at {}\n  {}",
        hit.session.id,
        hit.session.title,
        hit.session.message_count,
        hit.event.seq,
        hit.event.role,
        hit.event.timestamp,
        hit.event.snippet
    )
}

fn format_preview(p: &EventPreview) -> String {
    format!(
        "  seq={} role={} at {}: {}",
        p.seq,
        p.role,
        p.timestamp,
        p.preview
    )
}

pub struct SessionSearchTool;

impl Tool for SessionSearchTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "session_search".into(),
            description: "Search prior sessions in this workspace for matching events. Returns the strongest matching event from each session.".into(),
            parameters: object_schema(
                vec!["query"],
                serde_json::json!({
                    "query": str_param("Literal full-text query over prior session history."),
                    "session_ids": { "type": "array", "items": { "type": "string" }, "description": "Optional session ids to include." },
                    "created_at_from": str_param("Inclusive ISO 8601 creation-time lower bound."),
                    "created_at_to": str_param("Inclusive ISO 8601 creation-time upper bound."),
                    "event_seq_from": { "type": "integer", "description": "Inclusive event sequence lower bound." },
                    "event_seq_to": { "type": "integer", "description": "Inclusive event sequence upper bound." },
                    "event_time_from": str_param("Inclusive ISO 8601 event-time lower bound."),
                    "event_time_to": str_param("Inclusive ISO 8601 event-time upper bound."),
                    "event_types": { "type": "array", "items": { "type": "string" }, "description": "Event roles/types to include (user, assistant, tool, system)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw_query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("session_search: missing required parameter 'query'"))?;
        let query = session_query::normalize_query(raw_query)
            .map_err(|e| anyhow::anyhow!("session_search: {e}"))?;
        let filter = build_filter(&args, "session_search", true)?;
        let provider = need_provider("session_search")?;
        let caller_session = crate::tool_ctx::current();
        let mut hits = provider
            .search_sessions(&query, &filter, 100)
            .map_err(|e| anyhow::anyhow!("session_search: {e}"))?;
        // reference excludes the calling session from cross-session results.
        if let Some(caller) = caller_session.as_ref().map(|c| c.session_id.clone()) {
            if !caller.is_empty() {
                hits.retain(|h| h.session.id != caller);
            }
        }
        if hits.is_empty() {
            return Ok(format!("No sessions matched \"{query}\"."));
        }
        let mut out = format!("Found {} session(s) matching \"{query}\":\n", hits.len());
        for (i, hit) in hits.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, format_session(hit)));
        }
        Ok(out.trim_end().to_string())
    }
}

pub struct SessionEventSearchTool;

impl Tool for SessionEventSearchTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "session_event_search".into(),
            description: "Search prior events in one authorized session. Omit session_id for the current session.".into(),
            parameters: object_schema(
                vec!["query"],
                serde_json::json!({
                    "session_id": str_param("Target session id. Omit for the current session."),
                    "query": str_param("Literal full-text query over the target session."),
                    "seq_from": { "type": "integer", "description": "Inclusive event sequence lower bound." },
                    "seq_to": { "type": "integer", "description": "Inclusive event sequence upper bound." },
                    "time_from": str_param("Inclusive ISO 8601 event-time lower bound."),
                    "time_to": str_param("Inclusive ISO 8601 event-time upper bound."),
                    "event_types": { "type": "array", "items": { "type": "string" }, "description": "Event roles/types to include." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw_query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("session_event_search: missing required parameter 'query'"))?;
        let query = session_query::normalize_query(raw_query)
            .map_err(|e| anyhow::anyhow!("session_event_search: {e}"))?;
        let session_id = target_session(&args, "session_event_search")?;
        let filter = build_filter(&args, "session_event_search", false)?;
        let provider = need_provider("session_event_search")?;
        let session = provider
            .session_exists(&session_id)
            .map_err(|e| anyhow::anyhow!("session_event_search: {e}"))?
            .ok_or_else(|| anyhow::anyhow!("session_event_search: unknown session {session_id}"))?;
        let hits = provider
            .search_events(&session_id, &query, &filter, 100)
            .map_err(|e| anyhow::anyhow!("session_event_search: {e}"))?;
        if hits.is_empty() {
            return Ok(format!(
                "No events in session {session_id} \"{}\" matched \"{query}\".",
                session.title
            ));
        }
        let mut out = format!(
            "Found {} event(s) in session {session_id} \"{}\" matching \"{query}\":\n",
            hits.len(),
            session.title
        );
        for hit in &hits {
            out.push_str(&format!(
                "seq={} role={} at {}: {}\n",
                hit.seq, hit.role, hit.timestamp, hit.snippet
            ));
        }
        Ok(out.trim_end().to_string())
    }
}

pub struct SessionTraceTool;

impl Tool for SessionTraceTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "session_trace".into(),
            description: "Read the lineage around one session. Includes ancestors and descendants; the session must be authorized.".into(),
            parameters: object_schema(
                vec![],
                serde_json::json!({
                    "session_id": str_param("Target session id. Omit for the current session.")
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session_id = target_session(&args, "session_trace")?;
        let provider = need_provider("session_trace")?;
        let lineage: SessionLineage = provider
            .trace_session(&session_id)
            .map_err(|e| anyhow::anyhow!("session_trace: {e}"))?;
        let fmt = |s: &SessionSummary| {
            format!(
                "{} \"{}\" kind={} messages={} updated={}",
                s.id, s.title, s.kind, s.message_count, s.updated_at
            )
        };
        let mut out = format!("Session lineage for {}\n", fmt(&lineage.target));
        if lineage.ancestors.is_empty() {
            out.push_str("Ancestors: (none)\n");
        } else {
            out.push_str("Ancestors:\n");
            for a in &lineage.ancestors {
                out.push_str(&format!("  - {}\n", fmt(a)));
            }
        }
        if lineage.descendants.is_empty() {
            out.push_str("Descendants: (none)\n");
        } else {
            out.push_str("Descendants:\n");
            for d in &lineage.descendants {
                out.push_str(&format!("  - {}\n", fmt(d)));
            }
        }
        if !lineage.complete {
            out.push_str("(lineage is partial: some related sessions were outside the authorized workspace)\n");
        }
        Ok(out.trim_end().to_string())
    }
}

pub struct SessionEventTraceTool;

impl Tool for SessionEventTraceTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "session_event_trace".into(),
            description: "Read replacements and relationships for one cited event. The session must be authorized.".into(),
            parameters: object_schema(
                vec!["seq"],
                serde_json::json!({
                    "session_id": str_param("Target session id. Omit for the current session."),
                    "seq": { "type": "integer", "description": "Target event sequence number." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let seq = opt_i64(&args, "seq", "session_event_trace")?
            .ok_or_else(|| anyhow::anyhow!("session_event_trace: missing required parameter 'seq'"))?;
        let session_id = target_session(&args, "session_event_trace")?;
        let provider = need_provider("session_event_trace")?;
        let trace: EventTrace = provider
            .trace_event(&session_id, seq)
            .map_err(|e| anyhow::anyhow!("session_event_trace: {e}"))?;
        let mut out = format!(
            "Event trace in session {session_id}\nSource: {}\n",
            format_preview(&trace.event).trim_start()
        );
        match &trace.replacement {
            Some(r) => out.push_str(&format!(
                "Replacement: {}\n",
                format_preview(r).trim_start()
            )),
            None => out.push_str("Replacement: (none)\n"),
        }
        if trace.relationships.is_empty() {
            out.push_str("Relationships: (none)\n");
        } else {
            out.push_str("Relationships:\n");
            for rel in &trace.relationships {
                out.push_str(&format!("  - {rel}\n"));
            }
        }
        Ok(out.trim_end().to_string())
    }
}

pub struct SessionEventReadTool;

impl Tool for SessionEventReadTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "session_event_read".into(),
            description: "Read one full unabridged event with nearby raw-event summaries. The session must be authorized.".into(),
            parameters: object_schema(
                vec!["seq"],
                serde_json::json!({
                    "session_id": str_param("Target session id. Omit for the current session."),
                    "seq": { "type": "integer", "description": "Target event sequence number." },
                    "before": { "type": "integer", "description": "Number of preceding raw events to summarize. Omit for none." },
                    "after": { "type": "integer", "description": "Number of following raw events to summarize. Omit for none." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let seq = opt_i64(&args, "seq", "session_event_read")?
            .ok_or_else(|| anyhow::anyhow!("session_event_read: missing required parameter 'seq'"))?;
        let session_id = target_session(&args, "session_event_read")?;
        let before = opt_usize(&args, "before", "session_event_read")?.unwrap_or(0).min(50);
        let after = opt_usize(&args, "after", "session_event_read")?.unwrap_or(0).min(50);
        let provider = need_provider("session_event_read")?;
        let window: EventWindow = provider
            .read_event(&session_id, seq, before, after)
            .map_err(|e| anyhow::anyhow!("session_event_read: {e}"))?;
        let ev: &EventFull = &window.event;
        let mut out = format!(
            "session={} seq={} role={} at {}\n",
            ev.session_id, ev.seq, ev.role, ev.timestamp
        );
        if let Some(tc) = &ev.tool_calls {
            out.push_str(&format!("tool_calls: {tc}\n"));
        }
        out.push_str(&ev.content);
        if !window.before.is_empty() {
            out.push_str("\n\nBefore:\n");
            for p in &window.before {
                out.push_str(&format!("{}\n", format_preview(p)));
            }
        }
        if !window.after.is_empty() {
            out.push_str("\nAfter:\n");
            for p in &window.after {
                out.push_str(&format!("{}\n", format_preview(p)));
            }
        }
        Ok(out.trim_end().to_string())
    }
}

pub struct ListSessionTool;

impl Tool for ListSessionTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_session".into(),
            description: "List workspace sessions with ids, titles, kinds and message counts. No agent is activated.".into(),
            parameters: object_schema(
                vec![],
                serde_json::json!({
                    "include_archived": { "type": "boolean", "description": "Include archived sessions (default false)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let include_archived = args
            .get("include_archived")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let provider = need_provider("list_session")?;
        let sessions: Vec<SessionSummary> = provider
            .list_sessions(include_archived)
            .map_err(|e| anyhow::anyhow!("list_session: {e}"))?;
        if sessions.is_empty() {
            return Ok("(no sessions)".to_string());
        }
        let lines: Vec<String> = sessions
            .iter()
            .map(|s| {
                format!(
                    "{} \"{}\" kind={} messages={} updated={}{}",
                    s.id,
                    s.title,
                    s.kind,
                    s.message_count,
                    s.updated_at,
                    if s.archived { " archived=true" } else { "" }
                )
            })
            .collect();
        Ok(lines.join("\n"))
    }
}

pub struct ListWorkspaceTool;

impl Tool for ListWorkspaceTool {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_workspace".into(),
            description: "List workspaces known to the runtime with their session counts.".into(),
            parameters: object_schema(Vec::<&str>::new(), serde_json::json!({})),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let provider = need_provider("list_workspace")?;
        let ws = provider
            .list_workspaces()
            .map_err(|e| anyhow::anyhow!("list_workspace: {e}"))?;
        if ws.is_empty() {
            return Ok("(no workspaces)".to_string());
        }
        let lines: Vec<String> = ws
            .iter()
            .map(|w| format!("{} sessions={}", w.path, w.session_count))
            .collect();
        Ok(lines.join("\n"))
    }
}

#[cfg(test)]
pub(crate) mod mock_provider {
    use super::*;
    use crate::session_query::*;
    use std::sync::Mutex;

    pub struct MockProvider {
        pub sessions: Vec<(SessionSummary, Vec<EventFull>)>,
        pub calls: Mutex<Vec<String>>,
    }

    impl SessionQueryProvider for MockProvider {
        fn list_sessions(&self, include_archived: bool) -> Result<Vec<SessionSummary>, String> {
            self.calls.lock().unwrap().push("list_sessions".into());
            Ok(self
                .sessions
                .iter()
                .map(|(s, _)| s.clone())
                .filter(|s| include_archived || !s.archived)
                .collect())
        }
        fn list_workspaces(&self) -> Result<Vec<WorkspaceSummary>, String> {
            Ok(vec![WorkspaceSummary {
                path: "/workspace".into(),
                session_count: self.sessions.len(),
            }])
        }
        fn session_exists(&self, session_id: &str) -> Result<Option<SessionSummary>, String> {
            Ok(self
                .sessions
                .iter()
                .find(|(s, _)| s.id == session_id)
                .map(|(s, _)| s.clone()))
        }
        fn search_sessions(
            &self,
            query: &str,
            filter: &EventFilter,
            max_results: usize,
        ) -> Result<Vec<SessionSearchHit>, String> {
            let mut out = Vec::new();
            for (s, events) in &self.sessions {
                if !filter.session_ids.is_empty() && !filter.session_ids.contains(&s.id) {
                    continue;
                }
                if let Some(hit) = events
                    .iter()
                    .find(|e| e.content.to_lowercase().contains(&query.to_lowercase()))
                {
                    out.push(SessionSearchHit {
                        session: s.clone(),
                        event: EventHit {
                            session_id: s.id.clone(),
                            seq: hit.seq,
                            role: hit.role.clone(),
                            timestamp: hit.timestamp.clone(),
                            snippet: preview_of(&hit.content, 160),
                        },
                    });
                    if out.len() >= max_results {
                        break;
                    }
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
            let Some((_, events)) = self.sessions.iter().find(|(s, _)| s.id == session_id) else {
                return Err(format!("unknown session {session_id}"));
            };
            let out = events
                .iter()
                .filter(|e| {
                    let q_ok = e.content.to_lowercase().contains(&query.to_lowercase());
                    let seq_ok = filter.seq_from.map(|f| e.seq >= f).unwrap_or(true)
                        && filter.seq_to.map(|t| e.seq <= t).unwrap_or(true);
                    let role_ok = filter.event_types.is_empty()
                        || filter.event_types.iter().any(|r| r == &e.role);
                    q_ok && seq_ok && role_ok
                })
                .take(max_results)
                .map(|e| EventHit {
                    session_id: session_id.to_string(),
                    seq: e.seq,
                    role: e.role.clone(),
                    timestamp: e.timestamp.clone(),
                    snippet: preview_of(&e.content, 160),
                })
                .collect();
            Ok(out)
        }
        fn read_event(
            &self,
            session_id: &str,
            seq: i64,
            before: usize,
            after: usize,
        ) -> Result<EventWindow, String> {
            let Some((_, events)) = self.sessions.iter().find(|(s, _)| s.id == session_id) else {
                return Err(format!("unknown session {session_id}"));
            };
            let idx = events
                .iter()
                .position(|e| e.seq == seq)
                .ok_or_else(|| format!("unknown event seq {seq}"))?;
            let preview = |e: &EventFull| EventPreview {
                seq: e.seq,
                role: e.role.clone(),
                timestamp: e.timestamp.clone(),
                preview: preview_of(&e.content, 120),
            };
            let begin = idx.saturating_sub(before);
            Ok(EventWindow {
                event: events[idx].clone(),
                before: events[begin..idx].iter().map(preview).collect(),
                after: events[idx + 1..(idx + 1 + after).min(events.len())]
                    .iter()
                    .map(preview)
                    .collect(),
            })
        }
        fn trace_session(&self, session_id: &str) -> Result<SessionLineage, String> {
            let Some((s, _)) = self.sessions.iter().find(|(s, _)| s.id == session_id) else {
                return Err(format!("unknown session {session_id}"));
            };
            Ok(SessionLineage {
                target: s.clone(),
                ancestors: Vec::new(),
                descendants: Vec::new(),
                complete: true,
            })
        }
        fn trace_event(&self, session_id: &str, seq: i64) -> Result<EventTrace, String> {
            let Some((_, events)) = self.sessions.iter().find(|(s, _)| s.id == session_id) else {
                return Err(format!("unknown session {session_id}"));
            };
            let e = events
                .iter()
                .find(|e| e.seq == seq)
                .ok_or_else(|| format!("unknown event seq {seq}"))?;
            Ok(EventTrace {
                event: EventPreview {
                    seq: e.seq,
                    role: e.role.clone(),
                    timestamp: e.timestamp.clone(),
                    preview: preview_of(&e.content, 120),
                },
                replacement: None,
                relationships: vec!["session-lineage: root".into()],
            })
        }
    }

    pub fn install() -> std::sync::Arc<MockProvider> {
        let p = std::sync::Arc::new(MockProvider {
            sessions: vec![(
                SessionSummary {
                    id: "sess-1".into(),
                    title: "Fix parser".into(),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    updated_at: "2026-01-01T01:00:00Z".into(),
                    kind: "chat".into(),
                    archived: false,
                    message_count: 3,
                },
                vec![
                    EventFull {
                        session_id: "sess-1".into(),
                        seq: 1,
                        role: "user".into(),
                        timestamp: "2026-01-01T00:00:00Z".into(),
                        content: "please fix the parser bug".into(),
                        tool_calls: None,
                    },
                    EventFull {
                        session_id: "sess-1".into(),
                        seq: 2,
                        role: "assistant".into(),
                        timestamp: "2026-01-01T00:01:00Z".into(),
                        content: "found parser bug in lexer".into(),
                        tool_calls: None,
                    },
                    EventFull {
                        session_id: "sess-1".into(),
                        seq: 3,
                        role: "tool".into(),
                        timestamp: "2026-01-01T00:02:00Z".into(),
                        content: "tests passed".into(),
                        tool_calls: None,
                    },
                ],
            )],
            calls: Mutex::new(Vec::new()),
        });
        session_query::set_provider(Some(p.clone()));
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn session_query_tools_search_read_and_trace() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _p = mock_provider::install();
        let out = SessionSearchTool
            .run(json!({"query": "parser"}))
            .expect("session search");
        assert!(out.contains("sess-1") && out.contains("Fix parser"), "{out}");
        assert!(out.contains("seq=1"), "{out}");

        let out = SessionEventSearchTool
            .run(json!({"session_id":"sess-1","query":"lexer"}))
            .expect("event search");
        assert!(out.contains("seq=2"), "{out}");

        let out = SessionEventReadTool
            .run(json!({"session_id":"sess-1","seq":2,"before":1,"after":1}))
            .expect("event read");
        assert!(out.contains("found parser bug in lexer"), "{out}");
        assert!(out.contains("please fix the parser bug"), "{out}");
        assert!(out.contains("tests passed"), "{out}");

        let out = SessionTraceTool
            .run(json!({"session_id":"sess-1"}))
            .expect("session trace");
        assert!(out.contains("Session lineage for sess-1"), "{out}");

        let out = SessionEventTraceTool
            .run(json!({"session_id":"sess-1","seq":2}))
            .expect("event trace");
        assert!(out.contains("Source: seq=2"), "{out}");

        let out = ListSessionTool.run(json!({})).expect("list sessions");
        assert!(out.contains("sess-1"), "{out}");
        let out = ListWorkspaceTool.run(json!({})).expect("list workspaces");
        assert!(out.contains("/workspace"), "{out}");
        session_query::set_provider(None);
    }

    #[test]
    fn invalid_queries_and_missing_seq_are_rejected_actionably() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _p = mock_provider::install();
        let err = SessionSearchTool.run(json!({"query":"   "})).expect_err("empty query");
        assert!(format!("{err}").contains("query"), "{err}");
        let err = SessionEventReadTool
            .run(json!({"session_id":"sess-1"}))
            .expect_err("missing seq");
        assert!(format!("{err}").contains("seq"), "{err}");
        let err = SessionSearchTool.run(json!({})).expect_err("missing query");
        assert!(format!("{err}").contains("query"), "{err}");
        session_query::set_provider(None);
    }
}
