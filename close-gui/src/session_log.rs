//! Append-only session event log, format migration chain, derived projection,
//! durability checkpoints and crash recovery.
//!
//! This is Close's counterpart to Agent Runtime's session persistence seam
//! (reference packages/core/session, packages/session/session-persistence-sqlite,
//! session-checkpoint-policy and session-format-v0-to-v1..v4):
//!
//! * session_events is the append-only source of truth. SQLite triggers
//!   refuse UPDATE and DELETE on it; only an explicit session deletion (or an
//!   in-place format upgrade) may purge a session's rows through the
//!   session_events_purge gate table.
//! * messages is a materialized projection of the event log. derive_messages
//!   folds committed events exactly like reference's deriveMessages(): the LLM /
//!   transcript view is produced from the log, never authored directly.
//! * Legacy databases (v0: the 3.1.1 messages table) migrate losslessly
//!   through an adjacent migration chain v0 -> v1 -> v2 -> v3 -> v4. A log
//!   written by a newer build is refused with a typed SESSION_FORMAT error.
//! * Durability checkpoints are recorded as checkpoint events and committed
//!   with PRAGMA synchronous=FULL at the semantic barriers: before a model
//!   request and before a top-level tool body. Callers fail closed: a
//!   checkpoint error prevents the model call / tool body from running.
//! * Crash recovery closes an interrupted tail turn with synthetic events. A
//!   recorded tool/call whose result never landed becomes an unknown outcome
//!   (TOOL_OUTCOME_UNKNOWN); it is never automatically retried. An approval
//!   that was still waiting becomes invalidated (never executed).
//! * Fork, truncate (rewind), compaction and telemetry are all derived from the
//!   same event log.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Current session log format version written by this build.
pub const SESSION_FORMAT_VERSION: u32 = 4;

/// Recovery code for a recorded tool call whose completed outcome was not durably recorded.
pub const TOOL_OUTCOME_UNKNOWN: &str = "TOOL_OUTCOME_UNKNOWN";
/// Recovery code for an assistant tool request that never reached a recorded call start.
pub const TOOL_NOT_STARTED: &str = "TOOL_NOT_STARTED";

/// Model-visible wording of the synthetic error tool results (mirrors reference
/// packages/core/session/src/repair.ts CLOSER_TEXT).
pub const CLOSER_TEXT_INTERRUPTED_STARTED: &str = "The tool call was interrupted after it was recorded, but no result was durably recorded. Its outcome is unknown. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";
pub const CLOSER_TEXT_INTERRUPTED_NOT_STARTED: &str = "The tool call was interrupted before the harness recorded it as started. Retry it if it is still needed.";
pub const CLOSER_TEXT_FORKED_STARTED: &str = "The history inherited by this branch records this tool call starting but does not include its result. The parent session may have completed it after the fork point. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";
pub const CLOSER_TEXT_FORKED_NOT_STARTED: &str = "The history inherited by this branch has no record of this tool call starting. The parent session may have executed it after the fork point. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";

/// The approval-invalidated text the 3.1.1 build already wrote into tool rows.
pub const APPROVAL_INVALIDATED_TEXT: &str =
    "[invalidated] The app restarted, so this authorization expired and the call was not executed. Ask the model to request it again.";

/// Every event type this build understands. Unknown types are refused at
/// append time and by the migration chain target validation.
pub const KNOWN_EVENT_TYPES: &[&str] = &[
    "session/created",
    "session/end-seed",
    "session/truncated",
    "turn/start",
    "turn/end",
    "step/start",
    "step/end",
    "request/header",
    "request/context",
    "checkpoint",
    "user/message",
    "assistant/message",
    "assistant/attempt",
    "message/reasoning",
    "system/message",
    "tool/call",
    "tool/result",
    "tool/status",
    "approval/request",
    "approval/decision",
    "compaction/start",
    "compaction/summary",
    "compaction/end",
];

pub fn is_known_event_type(t: &str) -> bool {
    KNOWN_EVENT_TYPES.iter().any(|k| *k == t)
}

/// One committed log entry. id is the store-wide event_no (row id); seq is
/// the per-session, contiguous, zero-based sequence number.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionEvent {
    #[serde(default)]
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub ts: String,
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_op: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_seqs: Option<Value>,
}

/// Per-session header: the format version and fork/lineage metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionHeader {
    pub session_id: String,
    pub format_version: u32,
    #[serde(default)]
    pub parent_session: String,
    #[serde(default = "default_origin")]
    pub origin: String,
    #[serde(default)]
    pub inherited_count: i64,
    #[serde(default)]
    pub fork_seq: Option<i64>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

fn default_origin() -> String {
    "new".to_string()
}

/// One projected transcript message (the Close equivalent of a reference derived
/// model-visible message).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectedMessage {
    pub key: String,
    /// Creation event sequence (zero-based). Materialized rows keep it in
    /// messages.event_seq so a replay can be reconciled without changing ids.
    pub event_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    pub ts: String,
    #[serde(default)]
    pub attachments: Vec<crate::dto::AttachmentRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

/// Telemetry folded from the event log (never authored separately).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SessionTelemetry {
    pub session_id: String,
    pub format_version: u32,
    pub parent_session: String,
    pub origin: String,
    pub inherited_count: i64,
    pub event_count: u64,
    pub first_ts: String,
    pub last_ts: String,
    pub turns_started: u64,
    pub turns_ended: u64,
    pub turns_completed: u64,
    pub turns_cancelled: u64,
    pub turns_failed: u64,
    pub turns_interrupted: u64,
    pub turns_forked: u64,
    pub steps_started: u64,
    pub steps_ended: u64,
    pub llm_requests: u64,
    pub assistant_attempts: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub tool_calls: u64,
    pub tool_results: u64,
    pub tool_errors: u64,
    pub tool_cancelled: u64,
    pub tool_invalidated: u64,
    pub tool_unknown_outcomes: u64,
    pub approvals_requested: u64,
    pub approvals_decided: u64,
    pub approvals_invalidated: u64,
    pub compactions: u64,
    pub compactions_cleared: u64,
    pub rewind_count: u64,
    pub forks_marked: u64,
    pub checkpoints: u64,
    pub checkpoints_by_kind: BTreeMap<String, u64>,
    pub messages_visible: u64,
    pub user_messages: u64,
    pub assistant_messages: u64,
    pub system_messages: u64,
    pub tool_messages: u64,
}

/// Result of a projection replay (POST /api/sessions/{id}/replay).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayReport {
    pub session_id: String,
    pub format_version: u32,
    pub event_count: usize,
    pub message_count: usize,
    pub repaired: bool,
    pub events_by_type: BTreeMap<String, u64>,
    pub telemetry: SessionTelemetry,
}

/// Outcome of opening a database's session logs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenReport {
    pub migrated_sessions: usize,
    pub recovered_sessions: usize,
    pub synthetic_events: usize,
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

fn table_has_column(conn: &Connection, table: &str, needle: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|c| c.ok())
        .collect();
    Ok(cols.iter().any(|c| c == needle))
}

/// Create the event-log tables, triggers and projection columns. Idempotent.
pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS session_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            type TEXT NOT NULL,
            ts TEXT NOT NULL,
            data TEXT NOT NULL,
            surface_op TEXT,
            source_seqs TEXT,
            UNIQUE(session_id, seq)
        );
        CREATE INDEX IF NOT EXISTS idx_session_events_session ON session_events(session_id, seq);

        CREATE TABLE IF NOT EXISTS session_events_purge (
            session_id TEXT PRIMARY KEY
        );

        -- v4.0.0 (P2-2): cached projection signature. list_messages compares the
        -- cheap counters below with the live tables and skips the write
        -- transaction + full projection replay when nothing changed.
        CREATE TABLE IF NOT EXISTS session_projection_state (
            session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
            events_count INTEGER NOT NULL,
            events_max_seq INTEGER NOT NULL,
            messages_count INTEGER NOT NULL,
            messages_max_id INTEGER NOT NULL,
            messages_max_seq INTEGER NOT NULL
        );

        CREATE TRIGGER IF NOT EXISTS session_events_append_only_update
        BEFORE UPDATE ON session_events
        BEGIN
            SELECT RAISE(ABORT, 'session_events are append-only');
        END;

        CREATE TRIGGER IF NOT EXISTS session_events_append_only_delete
        BEFORE DELETE ON session_events
        WHEN NOT EXISTS (SELECT 1 FROM session_events_purge WHERE session_id = OLD.session_id)
        BEGIN
            SELECT RAISE(ABORT, 'session_events are append-only');
        END;

        CREATE TABLE IF NOT EXISTS session_headers (
            session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
            format_version INTEGER NOT NULL,
            parent_session TEXT NOT NULL DEFAULT '',
            origin TEXT NOT NULL DEFAULT 'new',
            inherited_count INTEGER NOT NULL DEFAULT 0,
            fork_seq INTEGER,
            created_at TEXT NOT NULL DEFAULT '',
            updated_at TEXT NOT NULL DEFAULT ''
        );
        "#,
    )?;
    if !table_has_column(conn, "messages", "event_seq")? {
        conn.execute("ALTER TABLE messages ADD COLUMN event_seq INTEGER", [])?;
    }
    if !table_has_column(conn, "messages", "call_id")? {
        conn.execute("ALTER TABLE messages ADD COLUMN call_id TEXT", [])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Event reading / appending
// ---------------------------------------------------------------------------

fn row_to_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionEvent> {
    let data_str: String = r.get(5)?;
    let data: Value = serde_json::from_str(&data_str).unwrap_or(Value::Null);
    let src_str: Option<String> = r.get(7)?;
    let source_seqs = src_str.and_then(|s| serde_json::from_str(&s).ok());
    Ok(SessionEvent {
        id: r.get(0)?,
        session_id: r.get(1)?,
        seq: r.get(2)?,
        event_type: r.get(3)?,
        ts: r.get(4)?,
        data,
        surface_op: r.get(6)?,
        source_seqs,
    })
}

/// Read every event of a session ordered by seq ascending.
pub fn read_events(conn: &Connection, session_id: &str) -> Result<Vec<SessionEvent>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, seq, type, ts, data, surface_op, source_seqs \
         FROM session_events WHERE session_id = ?1 ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map(params![session_id], row_to_event)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Append one event inside the caller's transaction. Sequence numbers are
/// contiguous per session.
pub fn append_event_in_tx(
    conn: &Connection,
    session_id: &str,
    event_type: &str,
    ts: &str,
    data: Value,
    surface_op: Option<&str>,
    source_seqs: Option<Value>,
) -> Result<SessionEvent> {
    if !is_known_event_type(event_type) {
        bail!("SESSION_FORMAT: unknown session event type {event_type:?}");
    }
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), -1) + 1 FROM session_events WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    insert_event_row(conn, session_id, seq, event_type, ts, &data, surface_op, source_seqs.as_ref())?;
    let id: i64 = conn.query_row(
        "SELECT id FROM session_events WHERE session_id = ?1 AND seq = ?2",
        params![session_id, seq],
        |r| r.get(0),
    )?;
    Ok(SessionEvent {
        id,
        session_id: session_id.to_string(),
        seq,
        event_type: event_type.to_string(),
        ts: ts.to_string(),
        data,
        surface_op: surface_op.map(|s| s.to_string()),
        source_seqs,
    })
}

fn insert_event_row(
    conn: &Connection,
    session_id: &str,
    seq: i64,
    event_type: &str,
    ts: &str,
    data: &Value,
    surface_op: Option<&str>,
    source_seqs: Option<&Value>,
) -> Result<()> {
    let data_str = serde_json::to_string(data)?;
    let src_str = source_seqs.map(|v| v.to_string());
    conn.execute(
        "INSERT INTO session_events (session_id, seq, type, ts, data, surface_op, source_seqs) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![session_id, seq, event_type, ts, data_str, surface_op, src_str],
    )?;
    Ok(())
}

/// Transaction helper with explicit rollback on error.
pub fn with_tx<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match f(conn) {
        Ok(v) => {
            conn.execute_batch("COMMIT")?;
            Ok(v)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Durable transaction: upgrades PRAGMA synchronous to FULL for the commit so
/// the checkpoint survives power loss, then restores NORMAL.
fn durable_tx<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("PRAGMA synchronous=FULL;")?;
    let r = with_tx(conn, f);
    let _ = conn.execute_batch("PRAGMA synchronous=NORMAL;");
    r
}

// ---------------------------------------------------------------------------
// Headers
// ---------------------------------------------------------------------------

pub fn read_header(conn: &Connection, session_id: &str) -> Result<Option<SessionHeader>> {
    let row = conn
        .query_row(
            "SELECT session_id, format_version, parent_session, origin, inherited_count, fork_seq, created_at, updated_at \
             FROM session_headers WHERE session_id = ?1",
            params![session_id],
            |r| {
                Ok(SessionHeader {
                    session_id: r.get(0)?,
                    format_version: r.get::<_, i64>(1)? as u32,
                    parent_session: r.get(2)?,
                    origin: r.get(3)?,
                    inherited_count: r.get(4)?,
                    fork_seq: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn write_header(conn: &Connection, header: &SessionHeader) -> Result<()> {
    conn.execute(
        "INSERT INTO session_headers \
         (session_id, format_version, parent_session, origin, inherited_count, fork_seq, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(session_id) DO UPDATE SET \
           format_version = excluded.format_version, \
           parent_session = excluded.parent_session, \
           origin = excluded.origin, \
           inherited_count = excluded.inherited_count, \
           fork_seq = excluded.fork_seq, \
           created_at = excluded.created_at, \
           updated_at = excluded.updated_at",
        params![
            header.session_id,
            header.format_version as i64,
            header.parent_session,
            header.origin,
            header.inherited_count,
            header.fork_seq,
            header.created_at,
            header.updated_at,
        ],
    )?;
    Ok(())
}

/// The session's format version (current when no header row exists yet).
pub fn session_format_version(conn: &Connection, session_id: &str) -> Result<u32> {
    Ok(read_header(conn, session_id)?
        .map(|h| h.format_version)
        .unwrap_or(SESSION_FORMAT_VERSION))
}

/// Record the header + session/created event for a freshly created session.
/// Runs inside the caller's transaction (Db::create_session).
pub fn on_session_created(conn: &Connection, session_id: &str, ts: &str) -> Result<()> {
    write_header(
        conn,
        &SessionHeader {
            session_id: session_id.to_string(),
            format_version: SESSION_FORMAT_VERSION,
            parent_session: String::new(),
            origin: "new".to_string(),
            inherited_count: 0,
            fork_seq: None,
            created_at: ts.to_string(),
            updated_at: ts.to_string(),
        },
    )?;
    if read_events(conn, session_id)?.is_empty() {
        append_event_in_tx(
            conn,
            session_id,
            "session/created",
            ts,
            json!({ "origin": "new" }),
            None,
            None,
        )?;
    }
    Ok(())
}

/// Purge a session's events through the explicit deletion gate. Only called
/// when the whole session is being deleted or upgraded in place.
pub fn purge_events_gated(conn: &Connection, session_id: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO session_events_purge (session_id) VALUES (?1)",
        params![session_id],
    )?;
    conn.execute("DELETE FROM session_events WHERE session_id = ?1", params![session_id])?;
    conn.execute("DELETE FROM session_events_purge WHERE session_id = ?1", params![session_id])?;
    Ok(())
}

/// Called from Db::delete_session inside its transaction.
pub fn delete_session_log(conn: &Connection, session_id: &str) -> Result<()> {
    purge_events_gated(conn, session_id)?;
    conn.execute("DELETE FROM session_headers WHERE session_id = ?1", params![session_id])?;
    conn.execute(
        "DELETE FROM session_projection_state WHERE session_id = ?1",
        params![session_id],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Projection (deriveMessages equivalent)
// ---------------------------------------------------------------------------

fn compact_args_short(args: &str) -> String {
    crate::state::tool_args_short(args)
}

fn meta_status_of(tool_calls: &Option<Value>) -> Option<String> {
    tool_calls
        .as_ref()
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|e| e.get("status"))
        .and_then(|s| s.as_str())
        .map(|s| s.to_string())
}

fn rebuild_call_index(out: &[ProjectedMessage]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (i, m) in out.iter().enumerate() {
        if let Some(cid) = &m.call_id {
            if !cid.is_empty() {
                map.insert(cid.clone(), i);
            }
        }
    }
    map
}

fn build_tool_meta(d: &Value, name: &str, status: &str) -> Value {
    let call_id = d["callId"].as_str().unwrap_or("");
    let args = d["args"].as_str().unwrap_or("");
    let args_short = d["args_short"]
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(|| compact_args_short(args));
    let ms = d["duration_ms"].as_u64().unwrap_or(0);
    let mut obj = json!({
        "name": name,
        "status": status,
        "output_truncated": d["output_truncated"]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("args={} | {}ms", args_short, ms)),
        "call_id": call_id,
        "args": args,
        "result": d.get("result").cloned().unwrap_or(Value::Null),
        "error": d.get("error").cloned().unwrap_or(Value::Null),
    });
    if let Some(o) = d.get("outcome") {
        obj["outcome"] = o.clone();
    }
    if let Some(c) = d.get("error_code") {
        obj["error_code"] = c.clone();
    }
    if let Some(ap) = d.get("approval") {
        obj["approval"] = ap.clone();
    }
    if let Some(ex) = d.get("extra_meta") {
        if let Some(x) = ex.as_object() {
            for (k, v) in x {
                obj[k] = v.clone();
            }
        }
    }
    obj
}

/// Fold committed events into transcript messages. Pure: no database access.
pub fn derive_messages(events: &[SessionEvent]) -> Vec<ProjectedMessage> {
    let mut out: Vec<ProjectedMessage> = Vec::new();
    let mut call_index: HashMap<String, usize> = HashMap::new();

    for ev in events {
        let d = &ev.data;
        match ev.event_type.as_str() {
            "user/message" => {
                let m = &d["message"];
                let content = m["content"].as_str().unwrap_or("").to_string();
                let attachments: Vec<crate::dto::AttachmentRef> = m
                    .get("attachments")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                out.push(ProjectedMessage {
                    key: format!("ev:{}", ev.seq),
                    event_seq: ev.seq,
                    call_id: None,
                    role: "user".to_string(),
                    content,
                    tool_calls: None,
                    ts: ev.ts.clone(),
                    attachments,
                    reasoning: None,
                });
            }
            "assistant/message" => {
                let m = &d["message"];
                let content = m["content"].as_str().unwrap_or("").to_string();
                let tool_calls = m.get("tool_calls").filter(|v| !v.is_null()).cloned();
                let reasoning = m
                    .get("reasoning")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                out.push(ProjectedMessage {
                    key: format!("ev:{}", ev.seq),
                    event_seq: ev.seq,
                    call_id: None,
                    role: "assistant".to_string(),
                    content,
                    tool_calls,
                    ts: ev.ts.clone(),
                    attachments: Vec::new(),
                    reasoning,
                });
            }
            "system/message" => {
                let m = &d["message"];
                let content = m["content"].as_str().unwrap_or("").to_string();
                let role = m["role"].as_str().unwrap_or("system").to_string();
                let tool_calls = d
                    .get("tool_calls")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .or_else(|| m.get("tool_calls").filter(|v| !v.is_null()).cloned());
                out.push(ProjectedMessage {
                    key: format!("ev:{}", ev.seq),
                    event_seq: ev.seq,
                    call_id: None,
                    role,
                    content,
                    tool_calls,
                    ts: ev.ts.clone(),
                    attachments: Vec::new(),
                    reasoning: None,
                });
            }
            "message/reasoning" => {
                let target = d["event_seq"].as_i64();
                let reasoning = d["reasoning"].as_str().unwrap_or("").to_string();
                if let Some(seq) = target {
                    if let Some(m) = out
                        .iter_mut()
                        .find(|m| m.event_seq == seq && m.role == "assistant")
                    {
                        if !reasoning.is_empty() {
                            m.reasoning = Some(reasoning);
                        }
                    }
                }
            }
            "tool/call" => {
                let call_id = d["callId"].as_str().unwrap_or("").to_string();
                let name = d["name"].as_str().unwrap_or("tool").to_string();
                let args = d["arguments"].as_str().unwrap_or("").to_string();
                let legacy = d.get("legacy").filter(|v| v.is_object());
                let (content, tool_calls) = if let Some(l) = legacy {
                    (
                        l["content"].as_str().unwrap_or("").to_string(),
                        l.get("tool_calls").cloned().filter(|v| !v.is_null()),
                    )
                } else {
                    let args_short = d["args_short"]
                        .as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| compact_args_short(&args));
                    (
                        format!("{name} running"),
                        Some(json!([{
                            "name": name,
                            "status": "running",
                            "output_truncated": format!("args={} | 0ms", args_short),
                            "call_id": call_id,
                            "args": args,
                        }])),
                    )
                };
                let idx = out.len();
                out.push(ProjectedMessage {
                    key: if call_id.is_empty() {
                        format!("ev:{}", ev.seq)
                    } else {
                        format!("call:{call_id}")
                    },
                    event_seq: ev.seq,
                    call_id: if call_id.is_empty() { None } else { Some(call_id.clone()) },
                    role: "tool".to_string(),
                    content,
                    tool_calls,
                    ts: ev.ts.clone(),
                    attachments: Vec::new(),
                    reasoning: None,
                });
                if !call_id.is_empty() {
                    call_index.insert(call_id, idx);
                }
            }
            "approval/request" => {
                let call_id = d["callId"].as_str().unwrap_or("").to_string();
                if call_id.is_empty() {
                    continue;
                }
                let idx = match call_index.get(&call_id).copied() {
                    Some(i) if i < out.len() => i,
                    _ => {
                        let name = d["tool"].as_str().unwrap_or("tool").to_string();
                        let idx = out.len();
                        out.push(ProjectedMessage {
                            key: format!("call:{call_id}"),
                            event_seq: ev.seq,
                            call_id: Some(call_id.clone()),
                            role: "tool".to_string(),
                            content: format!("{name} awaiting_approval"),
                            tool_calls: None,
                            ts: ev.ts.clone(),
                            attachments: Vec::new(),
                            reasoning: None,
                        });
                        call_index.insert(call_id.clone(), idx);
                        idx
                    }
                };
                let row = &mut out[idx];
                if let Some(meta) = d.get("meta").filter(|v| v.is_object()) {
                    row.content = d["content"].as_str().unwrap_or(&row.content).to_string();
                    row.tool_calls = Some(json!([meta.clone()]));
                } else {
                    let tool = d["tool"].as_str().unwrap_or("tool").to_string();
                    let args_json = d["args_json"].as_str().unwrap_or("").to_string();
                    let args_short = d["args_short"]
                        .as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| compact_args_short(&args_json));
                    let approval = d.get("approval").cloned().unwrap_or(Value::Null);
                    row.content = format!("{tool} awaiting_approval");
                    row.tool_calls = Some(json!([{
                        "name": tool,
                        "status": "awaiting_approval",
                        "output_truncated": format!("args={} | waiting for approval", args_short),
                        "call_id": call_id,
                        "args": args_json,
                        "approval": approval,
                    }]));
                }
            }
            "approval/decision" => {
                let call_id = d["callId"].as_str().unwrap_or("");
                let decision = d["decision"].as_str().unwrap_or("");
                if let Some(idx) = call_index.get(call_id).copied() {
                    if let Some(row) = out.get_mut(idx) {
                        if let Some(arr) = row.tool_calls.as_mut().and_then(|v| v.as_array_mut()) {
                            if let Some(first) = arr.first_mut() {
                                if first.get("approval").is_some() {
                                    first["approval"]["decision"] = json!(decision);
                                } else {
                                    first["approval_decision"] = json!(decision);
                                }
                            }
                        }
                    }
                }
            }
            "tool/status" => {
                let call_id = d["callId"].as_str().unwrap_or("");
                let status = d["status"].as_str().unwrap_or("");
                let name = d["name"].as_str().unwrap_or("tool");
                if let Some(idx) = call_index.get(call_id).copied() {
                    if let Some(row) = out.get_mut(idx) {
                        row.content = format!("{name} {status}");
                        if let Some(arr) = row.tool_calls.as_mut().and_then(|v| v.as_array_mut()) {
                            if let Some(first) = arr.first_mut() {
                                first["status"] = json!(status);
                            }
                        }
                    }
                }
            }
            "tool/result" => {
                apply_tool_result(&mut out, &mut call_index, ev);
            }
            "compaction/summary" => {
                let content = d["content"].as_str().unwrap_or("").to_string();
                // v4.0.0 (N4): a new checkpoint supersedes every earlier one in
                // the projection. Only the newest system checkpoint participates
                // in history/export; keeping older system rows accumulated one
                // per /compact even though the model only ever read the last.
                out.retain(|m| !is_compaction_checkpoint_projection(m));
                out.push(ProjectedMessage {
                    key: format!("ev:{}", ev.seq),
                    event_seq: ev.seq,
                    call_id: None,
                    role: "system".to_string(),
                    content,
                    tool_calls: Some(json!({ "kind": "compaction" })),
                    ts: ev.ts.clone(),
                    attachments: Vec::new(),
                    reasoning: None,
                });
            }
            "compaction/end" => {
                if d["clear_non_system"].as_bool().unwrap_or(false) {
                    out.retain(|m| m.role == "system");
                    call_index = rebuild_call_index(&out);
                }
                let start = d["shadow_start"].as_i64();
                let end = d["shadow_end"].as_i64();
                if let (Some(s), Some(e)) = (start, end) {
                    out.retain(|m| m.role == "system" || !(m.event_seq >= s && m.event_seq <= e));
                    call_index = rebuild_call_index(&out);
                }
            }
            "session/truncated" => {
                if let Some(cut) = d["cut_event_seq"].as_i64() {
                    out.retain(|m| m.event_seq < cut);
                    call_index = rebuild_call_index(&out);
                }
            }
            _ => {}
        }
    }
    out
}

fn apply_tool_result(
    out: &mut Vec<ProjectedMessage>,
    call_index: &mut HashMap<String, usize>,
    ev: &SessionEvent,
) {
    let d = &ev.data;
    let call_id = d["callId"].as_str().unwrap_or("").to_string();
    let name = d["name"].as_str().unwrap_or("tool").to_string();
    let status = d["status"].as_str().unwrap_or("ok").to_string();

    let existing = if call_id.is_empty() {
        None
    } else {
        call_index.get(&call_id).copied().filter(|i| *i < out.len())
    };
    let idx = match existing {
        Some(i) => i,
        None => {
            let content = d
                .get("legacy")
                .and_then(|l| l.get("content"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| d.get("content").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| format!("{name} {status}"));
            let tool_calls = d
                .get("legacy")
                .and_then(|l| l.get("tool_calls"))
                .cloned()
                .filter(|v| !v.is_null())
                .or_else(|| {
                    d.get("meta")
                        .filter(|v| v.is_object())
                        .map(|m| json!([m.clone()]))
                })
                .or_else(|| Some(json!([build_tool_meta(d, &name, &status)])));
            let idx = out.len();
            out.push(ProjectedMessage {
                key: if call_id.is_empty() {
                    format!("ev:{}", ev.seq)
                } else {
                    format!("call:{call_id}")
                },
                event_seq: ev.seq,
                call_id: if call_id.is_empty() { None } else { Some(call_id.clone()) },
                role: "tool".to_string(),
                content,
                tool_calls,
                ts: ev.ts.clone(),
                attachments: Vec::new(),
                reasoning: None,
            });
            if !call_id.is_empty() {
                call_index.insert(call_id.clone(), idx);
            }
            idx
        }
    };

    let row = &mut out[idx];
    if let Some(legacy) = d.get("legacy").filter(|v| v.is_object()) {
        if let Some(c) = legacy.get("content").and_then(|v| v.as_str()) {
            row.content = c.to_string();
        }
        if legacy.get("tool_calls").is_some() {
            row.tool_calls = legacy.get("tool_calls").cloned().filter(|v| !v.is_null());
        }
        return;
    }
    if let Some(c) = d.get("content").and_then(|v| v.as_str()) {
        row.content = c.to_string();
    } else {
        row.content = format!("{name} {status}");
    }
    if let Some(meta) = d.get("meta").filter(|v| v.is_object()) {
        row.tool_calls = Some(json!([meta.clone()]));
    } else if d.get("finalize").and_then(|v| v.as_bool()).unwrap_or(false) {
        let mut tc = row.tool_calls.clone().unwrap_or_else(|| json!([]));
        if let Some(arr) = tc.as_array_mut() {
            if let Some(first) = arr.first_mut() {
                first["status"] = json!(status);
                if let Some(code) = d.get("error_code") {
                    first["error_code"] = code.clone();
                }
                if let Some(o) = d.get("outcome") {
                    first["outcome"] = o.clone();
                }
            }
        }
        row.tool_calls = Some(tc);
    } else {
        row.tool_calls = Some(json!([build_tool_meta(d, &name, &status)]));
    }
}

/// Derive the transcript visible at a given event sequence (inclusive).
pub fn derive_messages_at(events: &[SessionEvent], at_seq: i64) -> Vec<ProjectedMessage> {
    let prefix: Vec<SessionEvent> = events.iter().filter(|e| e.seq <= at_seq).cloned().collect();
    derive_messages(&prefix)
}

// ---------------------------------------------------------------------------
// Materialization into the messages projection table
// ---------------------------------------------------------------------------

fn derive_tool_info(content: &str, tc: Option<&Value>) -> (String, String, String) {
    if let Some(first) = tc.and_then(|v| v.as_array()).and_then(|a| a.first()) {
        let name = first["name"].as_str().unwrap_or("tool").to_string();
        let status = first["status"].as_str().unwrap_or("ok").to_string();
        let call_id = first["call_id"].as_str().unwrap_or("").to_string();
        return (name, status, call_id);
    }
    let mut tokens = content.split_whitespace();
    let name = tokens.next().unwrap_or("tool").to_string();
    let status = content
        .split_whitespace()
        .last()
        .filter(|t| {
            matches!(
                *t,
                "ok" | "error" | "cancelled" | "denied" | "timed_out" | "running"
                    | "awaiting_approval" | "invalidated" | "unknown"
            )
        })
        .unwrap_or("ok")
        .to_string();
    (name, status, String::new())
}

/// A raw messages row that has not been represented by an event yet. Older
/// Close builds write these rows directly; they are adopted into the log as
/// append-only message events so backward compatibility stays lossless.
fn adopt_unlinked_messages(conn: &Connection, session_id: &str, ts: &str) -> Result<usize> {
    let rows: Vec<(i64, String, String, Option<String>, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, role, content, tool_calls, created_at FROM messages \
             WHERE session_id = ?1 AND event_seq IS NULL ORDER BY seq ASC, id ASC",
        )?;
        let mapped = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut adopted = 0usize;
    for (id, role, content, tc_text, created_at) in rows {
        let tc: Option<Value> = tc_text.as_deref().and_then(|s| serde_json::from_str(s).ok());
        let ev_ts = if created_at.is_empty() { ts } else { &created_at };
        let ev = match role.as_str() {
            "user" => append_event_in_tx(
                conn,
                session_id,
                "user/message",
                ev_ts,
                json!({ "message": { "content": content } }),
                Some("append"),
                None,
            )?,
            "assistant" => append_event_in_tx(
                conn,
                session_id,
                "assistant/message",
                ev_ts,
                json!({ "message": { "content": content, "tool_calls": tc } }),
                Some("append"),
                None,
            )?,
            "system" => append_event_in_tx(
                conn,
                session_id,
                "system/message",
                ev_ts,
                json!({ "message": { "content": content }, "tool_calls": tc }),
                Some("append"),
                None,
            )?,
            "tool" => {
                let (name, status, call_id) = derive_tool_info(&content, tc.as_ref());
                let call_id = if call_id.is_empty() {
                    format!("imported-{id}")
                } else {
                    call_id
                };
                append_event_in_tx(
                    conn,
                    session_id,
                    "tool/result",
                    ev_ts,
                    json!({
                        "callId": call_id,
                        "name": name,
                        "status": status,
                        "legacy": { "content": content, "tool_calls": tc },
                    }),
                    Some("append"),
                    None,
                )?
            }
            _ => append_event_in_tx(
                conn,
                session_id,
                "system/message",
                ev_ts,
                json!({ "message": { "content": content, "role": role }, "tool_calls": tc }),
                Some("append"),
                None,
            )?,
        };
        conn.execute(
            "UPDATE messages SET event_seq = ?1 WHERE id = ?2",
            params![ev.seq, id],
        )?;
        adopted += 1;
    }
    Ok(adopted)
}

/// Reconcile messages (and its FTS rows) with the projection of the log.
/// Returns true when any row differed and had to be written.
fn reconcile_projection(
    conn: &Connection,
    session_id: &str,
    projected: &[ProjectedMessage],
    rebuild_fts: bool,
) -> Result<bool> {
    struct Existing {
        id: i64,
        event_seq: i64,
        role: String,
        content: String,
        tool_calls: Option<String>,
        created_at: String,
        seq: i64,
        attachments: Option<String>,
        reasoning: Option<String>,
        call_id: Option<String>,
    }
    let existing: Vec<Existing> = {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(event_seq, -1), role, content, tool_calls, created_at, seq, attachments, reasoning, call_id \
             FROM messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let mapped = stmt.query_map(params![session_id], |r| {
            Ok(Existing {
                id: r.get(0)?,
                event_seq: r.get(1)?,
                role: r.get(2)?,
                content: r.get(3)?,
                tool_calls: r.get(4)?,
                created_at: r.get(5)?,
                seq: r.get(6)?,
                attachments: r.get(7)?,
                reasoning: r.get(8)?,
                call_id: r.get(9)?,
            })
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut by_event: HashMap<i64, Existing> = HashMap::new();
    for row in existing {
        if row.event_seq >= 0 {
            by_event.insert(row.event_seq, row);
        }
    }
    let mut keep: HashSet<i64> = HashSet::new();
    let mut changed: Vec<(i64, String, String, String, Option<String>)> = Vec::new();
    let mut dirty = false;

    for (ordinal, pm) in projected.iter().enumerate() {
        let tc_json = pm.tool_calls.as_ref().map(|v| v.to_string());
        let att_json = if pm.attachments.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&pm.attachments).unwrap_or_default())
        };
        // Display order sequence matches the legacy messages.seq contract:
        // the first projected message is 1, then monotonic 2, 3, ...
        let row_seq = ordinal as i64 + 1;
        let reasoning = pm.reasoning.clone().filter(|r| !r.trim().is_empty());
        match by_event.remove(&pm.event_seq) {
            Some(ex) => {
                keep.insert(ex.id);
                let same = ex.role == pm.role
                    && ex.content == pm.content
                    && ex.tool_calls == tc_json
                    && ex.created_at == pm.ts
                    && ex.seq == row_seq
                    && ex.attachments == att_json
                    && ex.reasoning == reasoning
                    && ex.call_id == pm.call_id;
                if !same {
                    conn.execute(
                        "UPDATE messages SET role=?1, content=?2, tool_calls=?3, created_at=?4, seq=?5, \
                         attachments=?6, reasoning=?7, call_id=?8 WHERE id=?9",
                        params![
                            pm.role,
                            pm.content,
                            tc_json,
                            pm.ts,
                            row_seq,
                            att_json,
                            reasoning,
                            pm.call_id,
                            ex.id
                        ],
                    )?;
                    changed.push((ex.id, pm.role.clone(), pm.content.clone(), pm.ts.clone(), tc_json));
                    dirty = true;
                }
            }
            None => {
                conn.execute(
                    "INSERT INTO messages (session_id, role, content, tool_calls, created_at, seq, attachments, reasoning, event_seq, call_id) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        session_id,
                        pm.role,
                        pm.content,
                        tc_json,
                        pm.ts,
                        row_seq,
                        att_json,
                        reasoning,
                        pm.event_seq,
                        pm.call_id
                    ],
                )?;
                let id = conn.last_insert_rowid();
                keep.insert(id);
                changed.push((id, pm.role.clone(), pm.content.clone(), pm.ts.clone(), tc_json));
                dirty = true;
            }
        }
    }
    for (_, ex) in by_event {
        if !keep.contains(&ex.id) {
            conn.execute("DELETE FROM messages WHERE id = ?1", params![ex.id])?;
            conn.execute("DELETE FROM message_fts WHERE message_id = ?1", params![ex.id])?;
            dirty = true;
        }
    }
    if rebuild_fts {
        crate::db::rebuild_session_fts(conn, session_id)?;
    } else {
        for (id, role, content, ts, tc) in changed {
            conn.execute("DELETE FROM message_fts WHERE message_id = ?1", params![id])?;
            if let Some(fts_role) = crate::db::fts_role_for(&role, tc.as_deref()) {
                if !content.trim().is_empty() {
                    crate::db::insert_message_fts(conn, id, &content, session_id, fts_role, &ts)?;
                }
            }
        }
    }
    Ok(dirty)
}

/// Derive and materialize the session's projection inside the caller's
/// transaction.
pub fn materialize(conn: &Connection, session_id: &str, ts: &str, rebuild_fts: bool) -> Result<Vec<ProjectedMessage>> {
    adopt_unlinked_messages(conn, session_id, ts)?;
    let events = read_events(conn, session_id)?;
    let projected = derive_messages(&events);
    reconcile_projection(conn, session_id, &projected, rebuild_fts)?;
    record_projection_state(conn, session_id)?;
    Ok(projected)
}

type ProjectionSignature = (i64, i64, i64, i64, i64);

/// Cheap O(log n) signature of what the projection depends on: event count /
/// max seq (the append-only log) and message count / max id / max seq (the
/// materialized rows, including updates that change counts or append rows).
fn projection_signature(conn: &Connection, session_id: &str) -> Result<ProjectionSignature> {
    let (events_count, events_max_seq): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(MAX(seq), -1) FROM session_events WHERE session_id = ?1",
        params![session_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (messages_count, messages_max_id, messages_max_seq): (i64, i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(MAX(id), 0), COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?1",
        params![session_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok((events_count, events_max_seq, messages_count, messages_max_id, messages_max_seq))
}

fn record_projection_state(conn: &Connection, session_id: &str) -> Result<()> {
    let (a, b, c, d, e) = projection_signature(conn, session_id)?;
    conn.execute(
        "INSERT INTO session_projection_state \
            (session_id, events_count, events_max_seq, messages_count, messages_max_id, messages_max_seq) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(session_id) DO UPDATE SET \
            events_count = excluded.events_count, \
            events_max_seq = excluded.events_max_seq, \
            messages_count = excluded.messages_count, \
            messages_max_id = excluded.messages_max_id, \
            messages_max_seq = excluded.messages_max_seq",
        params![session_id, a, b, c, d, e],
    )?;
    Ok(())
}

fn stored_projection_signature(conn: &Connection, session_id: &str) -> Result<Option<ProjectionSignature>> {
    Ok(conn
        .query_row(
            "SELECT events_count, events_max_seq, messages_count, messages_max_id, messages_max_seq \
             FROM session_projection_state WHERE session_id = ?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?)
}

/// List the projected messages of a session (materialized row ids included),
/// identical in shape to the legacy Db::list_messages.
pub fn list_messages(conn: &Connection, session_id: &str) -> Result<Vec<crate::db::MessageRow>> {
    let has_events: i64 = conn.query_row(
        "SELECT COUNT(*) FROM session_events WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    let has_messages: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    if has_events > 0 || has_messages > 0 {
        // v4.0.0 (P2-2): read-heavy path. Compare the cached signature first:
        // an unchanged session is served with SELECTs only (no BEGIN IMMEDIATE,
        // no full event replay). A changed session replays once and records the
        // new signature inside the same transaction.
        let live = projection_signature(conn, session_id)?;
        let stored = stored_projection_signature(conn, session_id)?;
        if stored != Some(live) {
            let ts = crate::now_iso();
            with_tx(conn, |tx| -> Result<()> {
                adopt_unlinked_messages(tx, session_id, &ts)?;
                let events = read_events(tx, session_id)?;
                let projected = derive_messages(&events);
                reconcile_projection(tx, session_id, &projected, false)?;
                record_projection_state(tx, session_id)?;
                Ok(())
            })?;
        }
    }
    crate::db::select_messages_legacy_shape(conn, session_id)
}

// ---------------------------------------------------------------------------
// Format migration chain (v0 -> v1 -> v2 -> v3 -> v4)
// ---------------------------------------------------------------------------

/// Logical artifact header passed through the migration chain.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtifactHeader {
    pub version: u32,
    pub session_id: String,
    pub created_at: String,
    pub parent_session: String,
    pub origin: String,
    pub inherited_count: i64,
}

/// Logical event passed through the migration chain (sequence numbers are
/// assigned by position when the chain writes the target artifact).
#[derive(Debug, Clone)]
pub struct ArtifactEvent {
    pub event_type: String,
    pub ts: String,
    pub data: Value,
    pub surface_op: Option<String>,
    pub source_seqs: Option<Value>,
}

/// One adjacent format migration (from_version + 1 == to_version).
pub trait FormatMigration {
    fn name(&self) -> &'static str;
    fn from_version(&self) -> u32;
    fn to_version(&self) -> u32;
    fn migrate(
        &self,
        header: &mut ArtifactHeader,
        events: Vec<ArtifactEvent>,
    ) -> Result<Vec<ArtifactEvent>>;
    /// Refuse any target artifact the current writer cannot emit.
    fn validate_target(&self, _header: &ArtifactHeader, _events: &[ArtifactEvent]) -> Result<()> {
        Ok(())
    }
}

/// Compiled, complete adjacent migration chain (reference session-format chain.ts).
pub struct FormatChain {
    current_version: u32,
    migrations: Vec<Box<dyn FormatMigration>>,
}

impl FormatChain {
    /// Compile a unique complete adjacent chain. Rejects duplicated edges,
    /// duplicated names, missing edges and edges that do not lead to current.
    pub fn compile(current_version: u32, migrations: Vec<Box<dyn FormatMigration>>) -> Result<Self> {
        let mut by_from: HashMap<u32, Box<dyn FormatMigration>> = HashMap::new();
        let mut names: HashSet<&'static str> = HashSet::new();
        for m in migrations {
            let from = m.from_version();
            let to = m.to_version();
            if m.name().is_empty() {
                bail!("SESSION_FORMAT: session migration name must be non-empty");
            }
            if to != from + 1 {
                bail!(
                    "SESSION_FORMAT: migration {} must declare adjacent v{from}->v{}",
                    m.name(),
                    from + 1
                );
            }
            if by_from.contains_key(&from) {
                bail!("SESSION_FORMAT: session migration v{from}->v{to} is duplicated");
            }
            if !names.insert(m.name()) {
                bail!("SESSION_FORMAT: session migration name {:?} is duplicated", m.name());
            }
            by_from.insert(from, m);
        }
        let mut ordered: Vec<Box<dyn FormatMigration>> = Vec::new();
        for version in 0..current_version {
            let m = by_from.remove(&version).ok_or_else(|| {
                anyhow!("SESSION_FORMAT: session migration v{version}->v{} is missing", version + 1)
            })?;
            ordered.push(m);
        }
        if let Some(extra) = by_from.keys().next().copied() {
            bail!(
                "SESSION_FORMAT: session migration from v{extra} does not lead to current v{current_version}"
            );
        }
        Ok(Self {
            current_version,
            migrations: ordered,
        })
    }

    pub fn current_version(&self) -> u32 {
        self.current_version
    }

    /// Plan the adjacent migrations needed to reach current from from.
    /// A newer stored version is refused (never silently downgraded).
    pub fn plan_len(&self, from: u32) -> Result<usize> {
        if from > self.current_version {
            bail!(
                "SESSION_FORMAT: stored session uses newer format v{from}; this build writes v{}",
                self.current_version
            );
        }
        Ok((self.current_version - from) as usize)
    }

    pub fn migrate(
        &self,
        mut header: ArtifactHeader,
        mut events: Vec<ArtifactEvent>,
    ) -> Result<(ArtifactHeader, Vec<ArtifactEvent>)> {
        let start = header.version;
        if start > self.current_version {
            bail!(
                "SESSION_FORMAT: stored session uses newer format v{start}; this build writes v{}",
                self.current_version
            );
        }
        for (i, m) in self.migrations.iter().skip(start as usize).enumerate() {
            header.version = m.from_version();
            let before = events.len();
            events = m
                .migrate(&mut header, events)
                .map_err(|e| anyhow!("SESSION_FORMAT: migration {} failed: {e}", m.name()))?;
            header.version = m.to_version();
            m.validate_target(&header, &events).map_err(|e| {
                anyhow!(
                    "SESSION_FORMAT: migration {} (stage {}) produced an invalid target: {e}",
                    m.name(),
                    i + 1
                )
            })?;
            tracing::debug!(
                migration = m.name(),
                from = m.from_version(),
                to = m.to_version(),
                events_in = before,
                events_out = events.len(),
                "session format migration stage applied"
            );
        }
        Ok((header, events))
    }
}

fn validate_event_envelopes(events: &[ArtifactEvent]) -> Result<()> {
    for (idx, ev) in events.iter().enumerate() {
        if !is_known_event_type(&ev.event_type) {
            bail!("unknown event type {:?} at position {idx}", ev.event_type);
        }
        if !ev.data.is_object() {
            bail!("event {:?} at position {idx} must carry an object payload", ev.event_type);
        }
    }
    Ok(())
}

fn validate_canonical_events(events: &[ArtifactEvent]) -> Result<()> {
    validate_event_envelopes(events)?;
    for (idx, ev) in events.iter().enumerate() {
        match ev.event_type.as_str() {
            "tool/call" => {
                if ev.data["callId"].as_str().map(|s| s.is_empty()).unwrap_or(true) {
                    bail!("tool/call at position {idx} is missing callId");
                }
            }
            "tool/result" | "approval/request" | "approval/decision" | "tool/status" => {
                if ev.data["callId"].as_str().map(|s| s.is_empty()).unwrap_or(true) {
                    bail!("{} at position {idx} is missing callId", ev.event_type);
                }
            }
            "turn/start" | "turn/end" => {
                if ev.data["turn"].as_u64().is_none() {
                    bail!("{} at position {idx} is missing turn", ev.event_type);
                }
            }
            "step/start" | "step/end" => {
                if ev.data["step"].as_u64().is_none() {
                    bail!("{} at position {idx} is missing step", ev.event_type);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn ts_of(data: &Value, fallback: &str) -> String {
    data["created_at"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn parse_tool_meta(tc: &Option<Value>) -> Option<Value> {
    tc.as_ref()
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .cloned()
        .filter(|v| v.is_object())
}

/// v0 -> v1: legacy raw message rows become canonical message events.
struct V0ToV1;

impl FormatMigration for V0ToV1 {
    fn name(&self) -> &'static str {
        "legacy-messages-to-events"
    }
    fn from_version(&self) -> u32 {
        0
    }
    fn to_version(&self) -> u32 {
        1
    }
    fn migrate(&self, header: &mut ArtifactHeader, events: Vec<ArtifactEvent>) -> Result<Vec<ArtifactEvent>> {
        let mut out = Vec::new();
        out.push(ArtifactEvent {
            event_type: "session/created".to_string(),
            ts: header.created_at.clone(),
            data: json!({ "origin": "migrated-v0" }),
            surface_op: None,
            source_seqs: None,
        });
        for ev in events {
            if ev.event_type != "message" {
                bail!("v0 artifact holds unexpected event type {:?}", ev.event_type);
            }
            let d = &ev.data;
            let role = d["role"].as_str().unwrap_or("system");
            let content = d["content"].as_str().unwrap_or("").to_string();
            let ts = ts_of(d, &ev.ts);
            let attachments = d
                .get("attachments")
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| json!([]));
            let reasoning = d.get("reasoning").cloned().filter(|v| !v.is_null());
            let tool_calls = d.get("tool_calls").cloned().filter(|v| !v.is_null());
            let legacy_id = d.get("id").cloned().unwrap_or(Value::Null);
            let (event_type, data, surface_op) = match role {
                "user" => {
                    let mut message = json!({ "content": content });
                    if attachments.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                        message["attachments"] = attachments;
                    }
                    (
                        "user/message",
                        json!({ "message": message, "legacy_id": legacy_id }),
                        Some("append".to_string()),
                    )
                }
                "assistant" => {
                    let mut message = json!({ "content": content });
                    if let Some(r) = reasoning.filter(|r| r.as_str().map(|s| !s.is_empty()).unwrap_or(false)) {
                        message["reasoning"] = r;
                    }
                    if let Some(tc) = tool_calls {
                        message["tool_calls"] = tc;
                    }
                    (
                        "assistant/message",
                        json!({ "message": message, "legacy_id": legacy_id }),
                        Some("append".to_string()),
                    )
                }
                "system" => {
                    let is_compaction = tool_calls
                        .as_ref()
                        .and_then(|v| v.get("kind"))
                        .and_then(|v| v.as_str())
                        .map(|k| k == "compaction")
                        .unwrap_or(false);
                    let mut data = json!({
                        "message": { "content": content, "role": "system" },
                        "legacy_id": legacy_id,
                    });
                    if is_compaction {
                        data["kind"] = json!("compaction");
                    }
                    if let Some(tc) = tool_calls {
                        data["tool_calls"] = tc;
                    }
                    ("system/message", data, Some("append".to_string()))
                }
                "tool" => (
                    "tool/result",
                    json!({
                        "message": { "content": content, "tool_calls": tool_calls },
                        "legacy_id": legacy_id,
                    }),
                    Some("append".to_string()),
                ),
                other => (
                    "system/message",
                    json!({
                        "message": { "content": content, "role": other },
                        "legacy_id": legacy_id,
                    }),
                    Some("append".to_string()),
                ),
            };
            out.push(ArtifactEvent {
                event_type: event_type.to_string(),
                ts,
                data,
                surface_op,
                source_seqs: None,
            });
        }
        Ok(out)
    }
    fn validate_target(&self, header: &ArtifactHeader, events: &[ArtifactEvent]) -> Result<()> {
        if header.version != 1 {
            bail!("header version {} != 1", header.version);
        }
        // v1 keeps the legacy tool/result envelope (no callId yet); v1 -> v2
        // is the stage that introduces structured tool lifecycle events.
        validate_event_envelopes(events)
    }
}

/// v1 -> v2: split legacy tool rows into tool/call + (approval/request |
/// tool/result) with a structured callId. Non-tool events pass through.
struct V1ToV2;

impl FormatMigration for V1ToV2 {
    fn name(&self) -> &'static str {
        "tool-lifecycle"
    }
    fn from_version(&self) -> u32 {
        1
    }
    fn to_version(&self) -> u32 {
        2
    }
    fn migrate(&self, _header: &mut ArtifactHeader, events: Vec<ArtifactEvent>) -> Result<Vec<ArtifactEvent>> {
        let mut out = Vec::new();
        let mut counter = 0usize;
        for ev in events {
            if ev.event_type != "tool/result" {
                out.push(ev);
                counter += 1;
                continue;
            }
            let d = &ev.data;
            let message = d.get("message").cloned().unwrap_or_else(|| json!({}));
            let content = message["content"].as_str().unwrap_or("").to_string();
            let tc = message.get("tool_calls").cloned().filter(|v| !v.is_null());
            let (derived_name, derived_status, derived_call_id) = derive_tool_info(&content, tc.as_ref());
            let meta = parse_tool_meta(&tc);
            let name = meta
                .as_ref()
                .and_then(|m| m["name"].as_str())
                .unwrap_or(&derived_name)
                .to_string();
            let status = meta
                .as_ref()
                .and_then(|m| m["status"].as_str())
                .unwrap_or(&derived_status)
                .to_string();
            let call_id = meta
                .as_ref()
                .and_then(|m| m["call_id"].as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| {
                    if derived_call_id.is_empty() {
                        None
                    } else {
                        Some(derived_call_id.clone())
                    }
                })
                .unwrap_or_else(|| {
                    format!(
                        "legacy-call-{}",
                        d.get("legacy_id").and_then(|v| v.as_i64()).unwrap_or(counter as i64)
                    )
                });
            let args = meta
                .as_ref()
                .and_then(|m| m["args"].as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "{}".to_string());
            let args_short = compact_args_short(&args);
            let legacy = json!({ "content": content, "tool_calls": tc });
            out.push(ArtifactEvent {
                event_type: "tool/call".to_string(),
                ts: ev.ts.clone(),
                data: json!({
                    "callId": call_id,
                    "name": name,
                    "arguments": args,
                    "args_short": args_short,
                    "legacy": legacy,
                    "migrated": true,
                }),
                surface_op: Some("append".to_string()),
                source_seqs: None,
            });
            if status == "awaiting_approval" {
                let approval = meta
                    .as_ref()
                    .and_then(|m| m.get("approval"))
                    .cloned()
                    .unwrap_or(Value::Null);
                out.push(ArtifactEvent {
                    event_type: "approval/request".to_string(),
                    ts: ev.ts.clone(),
                    data: json!({
                        "callId": call_id,
                        "approval_id": approval["approval_id"].as_str().unwrap_or(""),
                        "tool": name,
                        "args_json": args,
                        "args_short": args_short,
                        "approval": approval,
                        "meta": meta,
                        "content": format!("{name} awaiting_approval"),
                        "migrated": true,
                    }),
                    surface_op: None,
                    source_seqs: None,
                });
            } else if status != "running" {
                let result = meta.as_ref().and_then(|m| m.get("result")).cloned().unwrap_or(Value::Null);
                let error = meta.as_ref().and_then(|m| m.get("error")).cloned().unwrap_or(Value::Null);
                out.push(ArtifactEvent {
                    event_type: "tool/result".to_string(),
                    ts: ev.ts.clone(),
                    data: json!({
                        "callId": call_id,
                        "name": name,
                        "status": status,
                        "duration_ms": 0,
                        "args": args,
                        "args_short": args_short,
                        "result": result,
                        "error": error,
                        "legacy": legacy,
                        "migrated": true,
                    }),
                    surface_op: None,
                    source_seqs: None,
                });
            }
            counter += 1;
        }
        Ok(out)
    }
    fn validate_target(&self, header: &ArtifactHeader, events: &[ArtifactEvent]) -> Result<()> {
        if header.version != 2 {
            bail!("header version {} != 2", header.version);
        }
        validate_canonical_events(events)
    }
}

/// v2 -> v3: wrap message/tool activity in turn and step framing.
struct V2ToV3;

fn close_open_turn(
    out: &mut Vec<ArtifactEvent>,
    open: &mut Option<(u32, u32)>,
    step_has_assistant: &mut bool,
    ts: &str,
) {
    if let Some((turn, step)) = open.take() {
        out.push(ArtifactEvent {
            event_type: "step/end".to_string(),
            ts: ts.to_string(),
            data: json!({ "turn": turn, "step": step }),
            surface_op: None,
            source_seqs: None,
        });
        out.push(ArtifactEvent {
            event_type: "turn/end".to_string(),
            ts: ts.to_string(),
            data: json!({ "turn": turn, "reason": { "kind": "completed" } }),
            surface_op: None,
            source_seqs: None,
        });
    }
    *step_has_assistant = false;
}

fn open_new_step(out: &mut Vec<ArtifactEvent>, open: &mut Option<(u32, u32)>, turn: u32, step: u32, ts: &str) {
    out.push(ArtifactEvent {
        event_type: "step/start".to_string(),
        ts: ts.to_string(),
        data: json!({ "turn": turn, "step": step }),
        surface_op: None,
        source_seqs: None,
    });
    *open = Some((turn, step));
}

impl FormatMigration for V2ToV3 {
    fn name(&self) -> &'static str {
        "turn-framing"
    }
    fn from_version(&self) -> u32 {
        2
    }
    fn to_version(&self) -> u32 {
        3
    }
    fn migrate(&self, _header: &mut ArtifactHeader, events: Vec<ArtifactEvent>) -> Result<Vec<ArtifactEvent>> {
        let mut out: Vec<ArtifactEvent> = Vec::new();
        let mut turn_no: u32 = 0;
        let mut open: Option<(u32, u32)> = None;
        let mut step_has_assistant = false;
        let mut last_ts = String::new();
        // Legacy sessions could end (or be interrupted) with a tool row still
        // running / waiting for approval. Those calls are tracked here so a
        // closed step/turn gets explicit conservative results (unknown outcome
        // or invalidated approval); a dangling tail is left open for
        // crash recovery to close with the same semantics.
        let mut pending: Vec<(String, String)> = Vec::new(); // (callId, name)
        let mut pending_approval: HashSet<String> = HashSet::new();
        fn flush_dangling(
            out: &mut Vec<ArtifactEvent>,
            pending: &mut Vec<(String, String)>,
            pending_approval: &mut HashSet<String>,
            ts: &str,
        ) {
            for (call_id, name) in pending.drain(..) {
                if pending_approval.remove(&call_id) {
                    out.push(ArtifactEvent {
                        event_type: "approval/decision".to_string(),
                        ts: ts.to_string(),
                        data: json!({
                            "callId": call_id,
                            "approval_id": "",
                            "decision": "invalidated",
                            "cause": "interrupted",
                        }),
                        surface_op: None,
                        source_seqs: None,
                    });
                    out.push(ArtifactEvent {
                        event_type: "tool/result".to_string(),
                        ts: ts.to_string(),
                        data: json!({
                            "callId": call_id,
                            "name": name,
                            "status": "invalidated",
                            "error_code": TOOL_NOT_STARTED,
                            "outcome": "invalidated",
                            "result": APPROVAL_INVALIDATED_TEXT,
                            "approval_invalidated": true,
                            "synthetic": true,
                        }),
                        surface_op: None,
                        source_seqs: None,
                    });
                } else {
                    out.push(ArtifactEvent {
                        event_type: "tool/result".to_string(),
                        ts: ts.to_string(),
                        data: json!({
                            "callId": call_id,
                            "name": name,
                            "status": "unknown",
                            "error_code": TOOL_OUTCOME_UNKNOWN,
                            "outcome": "unknown",
                            "result": CLOSER_TEXT_INTERRUPTED_STARTED,
                            "synthetic": true,
                            "cause": "interrupted",
                        }),
                        surface_op: None,
                        source_seqs: None,
                    });
                }
            }
            pending_approval.clear();
        }
        for ev in events {
            if !ev.ts.is_empty() {
                last_ts = ev.ts.clone();
            }
            match ev.event_type.as_str() {
                "session/created" => out.push(ev),
                "user/message" => {
                    if open.is_some() {
                        flush_dangling(&mut out, &mut pending, &mut pending_approval, &ev.ts);
                    }
                    close_open_turn(&mut out, &mut open, &mut step_has_assistant, &ev.ts);
                    turn_no += 1;
                    out.push(ArtifactEvent {
                        event_type: "turn/start".to_string(),
                        ts: ev.ts.clone(),
                        data: json!({ "turn": turn_no }),
                        surface_op: None,
                        source_seqs: None,
                    });
                    open_new_step(&mut out, &mut open, turn_no, 1, &ev.ts);
                    out.push(ev);
                }
                "assistant/message" => {
                    if open.is_none() {
                        turn_no += 1;
                        out.push(ArtifactEvent {
                            event_type: "turn/start".to_string(),
                            ts: ev.ts.clone(),
                            data: json!({ "turn": turn_no }),
                            surface_op: None,
                            source_seqs: None,
                        });
                        open_new_step(&mut out, &mut open, turn_no, 1, &ev.ts);
                        step_has_assistant = false;
                    }
                    if step_has_assistant {
                        flush_dangling(&mut out, &mut pending, &mut pending_approval, &ev.ts);
                        if let Some((t, s)) = open.take() {
                            out.push(ArtifactEvent {
                                event_type: "step/end".to_string(),
                                ts: ev.ts.clone(),
                                data: json!({ "turn": t, "step": s }),
                                surface_op: None,
                                source_seqs: None,
                            });
                            open_new_step(&mut out, &mut open, t, s + 1, &ev.ts);
                        }
                    }
                    out.push(ev);
                    step_has_assistant = true;
                }
                "tool/call" => {
                    if open.is_none() {
                        turn_no += 1;
                        out.push(ArtifactEvent {
                            event_type: "turn/start".to_string(),
                            ts: ev.ts.clone(),
                            data: json!({ "turn": turn_no }),
                            surface_op: None,
                            source_seqs: None,
                        });
                        open_new_step(&mut out, &mut open, turn_no, 1, &ev.ts);
                        step_has_assistant = false;
                    }
                    let call_id = ev.data["callId"].as_str().unwrap_or("").to_string();
                    let name = ev.data["name"].as_str().unwrap_or("tool").to_string();
                    if !call_id.is_empty() {
                        pending.push((call_id, name));
                    }
                    out.push(ev);
                }
                "approval/request" => {
                    if open.is_none() {
                        turn_no += 1;
                        out.push(ArtifactEvent {
                            event_type: "turn/start".to_string(),
                            ts: ev.ts.clone(),
                            data: json!({ "turn": turn_no }),
                            surface_op: None,
                            source_seqs: None,
                        });
                        open_new_step(&mut out, &mut open, turn_no, 1, &ev.ts);
                        step_has_assistant = false;
                    }
                    let call_id = ev.data["callId"].as_str().unwrap_or("").to_string();
                    if !call_id.is_empty() {
                        pending_approval.insert(call_id);
                    }
                    out.push(ev);
                }
                "approval/decision" => {
                    let call_id = ev.data["callId"].as_str().unwrap_or("");
                    let decision = ev.data["decision"].as_str().unwrap_or("");
                    if !call_id.is_empty() && decision != "requested" {
                        pending_approval.remove(call_id);
                    }
                    out.push(ev);
                }
                "tool/result" | "tool/status" => {
                    if open.is_none() {
                        turn_no += 1;
                        out.push(ArtifactEvent {
                            event_type: "turn/start".to_string(),
                            ts: ev.ts.clone(),
                            data: json!({ "turn": turn_no }),
                            surface_op: None,
                            source_seqs: None,
                        });
                        open_new_step(&mut out, &mut open, turn_no, 1, &ev.ts);
                        step_has_assistant = false;
                    }
                    if ev.event_type == "tool/result" {
                        let call_id = ev.data["callId"].as_str().unwrap_or("");
                        pending.retain(|(id, _)| id != call_id);
                        pending_approval.remove(call_id);
                    }
                    out.push(ev);
                }
                "system/message" | "assistant/attempt" | "message/reasoning" => {
                    if open.is_none() {
                        turn_no += 1;
                        out.push(ArtifactEvent {
                            event_type: "turn/start".to_string(),
                            ts: ev.ts.clone(),
                            data: json!({ "turn": turn_no }),
                            surface_op: None,
                            source_seqs: None,
                        });
                        open_new_step(&mut out, &mut open, turn_no, 1, &ev.ts);
                        step_has_assistant = false;
                    }
                    out.push(ev);
                }
                _ => out.push(ev),
            }
        }
        if pending.is_empty() && pending_approval.is_empty() {
            close_open_turn(&mut out, &mut open, &mut step_has_assistant, &last_ts);
        }
        // else: leave the tail turn open; crash recovery closes it with the
        // same conservative unknown / invalidated results.
        Ok(out)
    }
    fn validate_target(&self, header: &ArtifactHeader, events: &[ArtifactEvent]) -> Result<()> {
        if header.version != 3 {
            bail!("header version {} != 3", header.version);
        }
        validate_canonical_events(events)
    }
}

/// v3 -> v4: durability checkpoints. Every step boundary gets a
/// checkpoint{model_request} event and every recorded tool/call gets a
/// checkpoint{tool_dispatch} event, matching the write-ahead barriers the
/// current runtime emits.
struct V3ToV4;

impl FormatMigration for V3ToV4 {
    fn name(&self) -> &'static str {
        "durability-checkpoints"
    }
    fn from_version(&self) -> u32 {
        3
    }
    fn to_version(&self) -> u32 {
        4
    }
    fn migrate(&self, _header: &mut ArtifactHeader, events: Vec<ArtifactEvent>) -> Result<Vec<ArtifactEvent>> {
        let mut out = Vec::new();
        for ev in events {
            match ev.event_type.as_str() {
                "step/start" => {
                    let turn = ev.data["turn"].clone();
                    let step = ev.data["step"].clone();
                    let ts = ev.ts.clone();
                    out.push(ev);
                    out.push(ArtifactEvent {
                        event_type: "checkpoint".to_string(),
                        ts,
                        data: json!({
                            "kind": "model_request",
                            "turn": turn,
                            "step": step,
                            "migrated": true,
                        }),
                        surface_op: None,
                        source_seqs: None,
                    });
                }
                "tool/call" => {
                    let call_id = ev.data["callId"].clone();
                    let ts = ev.ts.clone();
                    out.push(ev);
                    out.push(ArtifactEvent {
                        event_type: "checkpoint".to_string(),
                        ts,
                        data: json!({
                            "kind": "tool_dispatch",
                            "call_id": call_id,
                            "migrated": true,
                        }),
                        surface_op: None,
                        source_seqs: None,
                    });
                }
                _ => out.push(ev),
            }
        }
        Ok(out)
    }
    fn validate_target(&self, header: &ArtifactHeader, events: &[ArtifactEvent]) -> Result<()> {
        if header.version != 4 {
            bail!("header version {} != 4", header.version);
        }
        validate_canonical_events(events)
    }
}

/// The compiled adjacent chain shipped by this build (v0 -> v4).
pub fn default_chain() -> FormatChain {
    FormatChain::compile(
        SESSION_FORMAT_VERSION,
        vec![
            Box::new(V0ToV1),
            Box::new(V1ToV2),
            Box::new(V2ToV3),
            Box::new(V3ToV4),
        ],
    )
    .expect("built-in session migration chain is complete and adjacent")
}

// ---------------------------------------------------------------------------
// Opening / migrating / recovering sessions
// ---------------------------------------------------------------------------

fn load_legacy_v0(conn: &Connection, session_id: &str, created_at: &str) -> Result<(ArtifactHeader, Vec<ArtifactEvent>)> {
    let rows: Vec<(i64, String, String, Option<String>, String, i64, Option<String>, Option<String>)> = {
        let mut stmt = conn.prepare(
            "SELECT id, role, content, tool_calls, created_at, seq, attachments, reasoning \
             FROM messages WHERE session_id = ?1 ORDER BY seq ASC, id ASC",
        )?;
        let mapped = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut events = Vec::new();
    for (id, role, content, tc_text, created_at, seq, att_text, reasoning) in rows {
        let tool_calls: Option<Value> = tc_text.as_deref().and_then(|s| serde_json::from_str(s).ok());
        let attachments: Value = att_text
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_else(|| json!([]));
        events.push(ArtifactEvent {
            event_type: "message".to_string(),
            ts: created_at.clone(),
            data: json!({
                "id": id,
                "role": role,
                "content": content,
                "tool_calls": tool_calls,
                "created_at": created_at,
                "seq": seq,
                "attachments": attachments,
                "reasoning": reasoning,
            }),
            surface_op: None,
            source_seqs: None,
        });
    }
    let header = ArtifactHeader {
        version: 0,
        session_id: session_id.to_string(),
        created_at: created_at.to_string(),
        parent_session: String::new(),
        origin: "migrated-v0".to_string(),
        inherited_count: 0,
    };
    Ok((header, events))
}

fn event_to_artifact(ev: &SessionEvent) -> ArtifactEvent {
    ArtifactEvent {
        event_type: ev.event_type.clone(),
        ts: ev.ts.clone(),
        data: ev.data.clone(),
        surface_op: ev.surface_op.clone(),
        source_seqs: ev.source_seqs.clone(),
    }
}

/// Open-time migration: every session reaches SESSION_FORMAT_VERSION.
/// Legacy v0 sessions are converted losslessly and their existing messages
/// rows are linked to the migrated projection events (ids and contents kept).
pub fn migrate_sessions(conn: &Connection, ts: &str) -> Result<usize> {
    let chain = default_chain();
    with_tx(conn, |tx| -> Result<usize> {
        let ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id FROM sessions ORDER BY rowid ASC")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut count = 0usize;
        for id in ids {
            let existing = read_header(tx, &id)?;
            let version = existing.as_ref().map(|h| h.format_version).unwrap_or(0);
            if version > SESSION_FORMAT_VERSION {
                bail!(
                    "SESSION_FORMAT: session {id} uses newer format v{version}; this build writes v{SESSION_FORMAT_VERSION}"
                );
            }
            if existing.is_none() && version == 0 {
                let legacy_ids: Vec<i64> = {
                    let mut stmt = tx.prepare("SELECT id FROM messages WHERE session_id=?1 ORDER BY seq ASC, id ASC")?;
                    let rows = stmt.query_map(params![id], |r| r.get::<_, i64>(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                let created_at: String = tx
                    .query_row("SELECT created_at FROM sessions WHERE id=?1", params![id], |r| r.get(0))
                    .optional()?
                    .unwrap_or_else(|| ts.to_string());
                let (header, events) = load_legacy_v0(tx, &id, &created_at)?;
                let (new_header, new_events) = chain.migrate(header, events)?;
                let new_events = if legacy_ids.is_empty() {
                    new_events
                        .into_iter()
                        .filter(|e| e.event_type == "session/created")
                        .collect::<Vec<_>>()
                } else {
                    new_events
                };
                purge_events_gated(tx, &id)?;
                for (i, ev) in new_events.iter().enumerate() {
                    insert_event_row(
                        tx,
                        &id,
                        i as i64,
                        &ev.event_type,
                        &ev.ts,
                        &ev.data,
                        ev.surface_op.as_deref(),
                        ev.source_seqs.as_ref(),
                    )?;
                }
                write_header(
                    tx,
                    &SessionHeader {
                        session_id: id.clone(),
                        format_version: new_header.version,
                        parent_session: new_header.parent_session,
                        origin: new_header.origin,
                        inherited_count: new_header.inherited_count,
                        fork_seq: None,
                        created_at: new_header.created_at,
                        updated_at: ts.to_string(),
                    },
                )?;
                if !legacy_ids.is_empty() {
                    let stored = read_events(tx, &id)?;
                    let projected = derive_messages(&stored);
                    let n = legacy_ids.len().min(projected.len());
                    for i in 0..n {
                        tx.execute(
                            "UPDATE messages SET event_seq = ?1, call_id = ?2 WHERE id = ?3",
                            params![projected[i].event_seq, projected[i].call_id, legacy_ids[i]],
                        )?;
                    }
                    if legacy_ids.len() != projected.len() {
                        tracing::warn!(
                            session = %id,
                            legacy_rows = legacy_ids.len(),
                            projected = projected.len(),
                            "legacy message count differs from projected count; reconciling"
                        );
                    }
                    reconcile_projection(tx, &id, &projected, false)?;
                }
                count += 1;
                tracing::info!(
                    session = %id,
                    legacy_messages = legacy_ids.len(),
                    events = new_events.len(),
                    "session log migrated from v0 to v{}",
                    SESSION_FORMAT_VERSION
                );
            } else if version < SESSION_FORMAT_VERSION {
                let existing_header = existing.unwrap();
                let header = ArtifactHeader {
                    version,
                    session_id: id.clone(),
                    created_at: existing_header.created_at.clone(),
                    parent_session: existing_header.parent_session.clone(),
                    origin: existing_header.origin.clone(),
                    inherited_count: existing_header.inherited_count,
                };
                let events: Vec<ArtifactEvent> = read_events(tx, &id)?
                    .iter()
                    .map(event_to_artifact)
                    .collect();
                let (new_header, new_events) = chain.migrate(header, events)?;
                purge_events_gated(tx, &id)?;
                for (i, ev) in new_events.iter().enumerate() {
                    insert_event_row(
                        tx,
                        &id,
                        i as i64,
                        &ev.event_type,
                        &ev.ts,
                        &ev.data,
                        ev.surface_op.as_deref(),
                        ev.source_seqs.as_ref(),
                    )?;
                }
                write_header(
                    tx,
                    &SessionHeader {
                        session_id: id.clone(),
                        format_version: new_header.version,
                        parent_session: new_header.parent_session,
                        origin: new_header.origin,
                        inherited_count: new_header.inherited_count,
                        fork_seq: existing_header.fork_seq,
                        created_at: new_header.created_at,
                        updated_at: ts.to_string(),
                    },
                )?;
                materialize(tx, &id, ts, false)?;
                count += 1;
                tracing::info!(session = %id, from = version, "session log upgraded to v{}", SESSION_FORMAT_VERSION);
            } else if existing.is_none() {
                write_header(
                    tx,
                    &SessionHeader {
                        session_id: id.clone(),
                        format_version: SESSION_FORMAT_VERSION,
                        parent_session: String::new(),
                        origin: "new".to_string(),
                        inherited_count: 0,
                        fork_seq: None,
                        created_at: ts.to_string(),
                        updated_at: ts.to_string(),
                    },
                )?;
            }
        }
        Ok(count)
    })
}

// ---------------------------------------------------------------------------
// Recovery (crash tail / forked cut)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CloseCause {
    Interrupted,
    Forked,
}

fn closer_text(cause: CloseCause, started: bool) -> &'static str {
    match (cause, started) {
        (CloseCause::Interrupted, true) => CLOSER_TEXT_INTERRUPTED_STARTED,
        (CloseCause::Interrupted, false) => CLOSER_TEXT_INTERRUPTED_NOT_STARTED,
        (CloseCause::Forked, true) => CLOSER_TEXT_FORKED_STARTED,
        (CloseCause::Forked, false) => CLOSER_TEXT_FORKED_NOT_STARTED,
    }
}

fn tool_name_for(events: &[SessionEvent], call_id: &str) -> String {
    for ev in events.iter().rev() {
        if ev.event_type == "tool/call" && ev.data["callId"].as_str() == Some(call_id) {
            return ev.data["name"].as_str().unwrap_or("tool").to_string();
        }
    }
    "tool".to_string()
}

fn approval_invalidated_result(events: &[SessionEvent], call_id: &str) -> String {
    for ev in events.iter().rev() {
        if ev.event_type == "approval/request" && ev.data["callId"].as_str() == Some(call_id) {
            if let Some(meta) = ev.data.get("meta") {
                if let Some(r) = meta["result"].as_str() {
                    if r.contains("invalidated") {
                        return r.to_string();
                    }
                }
            }
        }
    }
    APPROVAL_INVALIDATED_TEXT.to_string()
}

/// Scan committed events for an open turn / open step / unanswered tool calls
/// and return the synthetic closer events (in order). Pure and deterministic:
/// timestamps reuse the last real event's timestamp (reference repair.ts).
pub fn open_tail_closers(events: &[SessionEvent], cause: CloseCause) -> Vec<(String, String, Value)> {
    let mut open_turn: Option<u64> = None;
    let mut open_step: Option<(u64, u64)> = None;
    let mut pending: Vec<(String, u64, u64, bool)> = Vec::new();
    let mut pending_approval: HashSet<String> = HashSet::new();

    for ev in events {
        let d = &ev.data;
        match ev.event_type.as_str() {
            "turn/start" => {
                open_turn = d["turn"].as_u64();
                open_step = None;
                pending.clear();
                pending_approval.clear();
            }
            "turn/end" => {
                open_turn = None;
                open_step = None;
                pending.clear();
                pending_approval.clear();
            }
            "step/start" => {
                open_step = Some((
                    d["turn"].as_u64().unwrap_or(0),
                    d["step"].as_u64().unwrap_or(0),
                ));
            }
            "step/end" => {
                open_step = None;
                pending.clear();
                pending_approval.clear();
            }
            "tool/call" => {
                let call_id = d["callId"].as_str().unwrap_or("").to_string();
                if !call_id.is_empty() {
                    let turn = d["turn"].as_u64().or(open_turn).unwrap_or(0);
                    let step = d["step"].as_u64().or(open_step.map(|(_, s)| s)).unwrap_or(0);
                    pending.push((call_id, turn, step, true));
                }
            }
            "approval/request" => {
                let call_id = d["callId"].as_str().unwrap_or("").to_string();
                if !call_id.is_empty() {
                    pending_approval.insert(call_id);
                }
            }
            "approval/decision" => {
                let call_id = d["callId"].as_str().unwrap_or("");
                let decision = d["decision"].as_str().unwrap_or("");
                if !call_id.is_empty() && decision != "requested" {
                    pending_approval.remove(call_id);
                }
            }
            "tool/result" => {
                let call_id = d["callId"].as_str().unwrap_or("");
                pending.retain(|(id, _, _, _)| id != call_id);
                pending_approval.remove(call_id);
            }
            _ => {}
        }
    }

    let last_ts = events.last().map(|e| e.ts.clone()).unwrap_or_default();
    let mut closers: Vec<(String, String, Value)> = Vec::new();
    if open_turn.is_none() && pending.is_empty() {
        return closers;
    }
    let turn = open_turn.unwrap_or(0);
    let step = open_step.map(|(_, s)| s).unwrap_or(1);

    for (call_id, call_turn, call_step, started) in pending {
        if pending_approval.contains(&call_id) {
            closers.push((
                "approval/decision".to_string(),
                last_ts.clone(),
                json!({
                    "callId": call_id,
                    "approval_id": "",
                    "decision": "invalidated",
                    "cause": if cause == CloseCause::Forked { "forked" } else { "interrupted" },
                }),
            ));
            closers.push((
                "tool/result".to_string(),
                last_ts.clone(),
                json!({
                    "callId": call_id,
                    "name": tool_name_for(events, &call_id),
                    "status": "invalidated",
                    "error_code": TOOL_NOT_STARTED,
                    "outcome": "invalidated",
                    "result": approval_invalidated_result(events, &call_id),
                    "approval_invalidated": true,
                    "synthetic": true,
                }),
            ));
        } else {
            let wording = closer_text(cause, started);
            let code = if started { TOOL_OUTCOME_UNKNOWN } else { TOOL_NOT_STARTED };
            closers.push((
                "tool/result".to_string(),
                last_ts.clone(),
                json!({
                    "callId": call_id,
                    "name": tool_name_for(events, &call_id),
                    "status": "unknown",
                    "error_code": code,
                    "outcome": "unknown",
                    "result": wording,
                    "synthetic": true,
                    "cause": if cause == CloseCause::Forked { "forked" } else { "interrupted" },
                    "turn": call_turn,
                    "step": call_step,
                }),
            ));
        }
    }
    if open_step.is_some() {
        closers.push((
            "step/end".to_string(),
            last_ts.clone(),
            json!({ "turn": open_turn.unwrap_or(turn), "step": step }),
        ));
    }
    if let Some(t) = open_turn {
        closers.push((
            "turn/end".to_string(),
            last_ts.clone(),
            json!({
                "turn": t,
                "reason": { "kind": if cause == CloseCause::Forked { "forked" } else { "interrupted" } },
            }),
        ));
    }
    closers
}

/// Determine whether an open tail is owned by another live process. When it
/// is, recovery must not touch it: the sibling process is still running it.
fn open_turn_owner_is_live(events: &[SessionEvent], instance_id: &str) -> bool {
    let mut owner_pid: Option<i64> = None;
    let mut owner_instance: Option<String> = None;
    let mut open = false;
    for ev in events {
        match ev.event_type.as_str() {
            "turn/start" => {
                open = true;
                owner_pid = ev.data["owner_pid"].as_i64();
                owner_instance = ev.data["owner_instance"].as_str().map(|s| s.to_string());
            }
            "turn/end" => {
                open = false;
            }
            "checkpoint" | "tool/call" => {
                if open {
                    if let Some(p) = ev.data["owner_pid"].as_i64() {
                        owner_pid = Some(p);
                    }
                    if let Some(i) = ev.data["owner_instance"].as_str() {
                        owner_instance = Some(i.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    if !open {
        return false;
    }
    if owner_instance.as_deref() == Some(instance_id) {
        return true;
    }
    match owner_pid {
        Some(pid) if pid > 0 && pid != std::process::id() as i64 => {
            crate::process_alive::is_alive(pid as u32)
        }
        _ => false,
    }
}

/// Close a crashed tail of one session (idempotent). Returns appended events.
pub fn recover_session(
    conn: &Connection,
    session_id: &str,
    cause: CloseCause,
    instance_id: &str,
    ts: &str,
) -> Result<Vec<SessionEvent>> {
    let events = read_events(conn, session_id)?;
    if events.is_empty() {
        return Ok(Vec::new());
    }
    if cause == CloseCause::Interrupted && open_turn_owner_is_live(&events, instance_id) {
        return Ok(Vec::new());
    }
    let closers = open_tail_closers(&events, cause);
    if closers.is_empty() {
        return Ok(Vec::new());
    }
    let mut appended = Vec::new();
    for (event_type, ev_ts, data) in closers {
        let use_ts = if ev_ts.is_empty() { ts } else { ev_ts.as_str() };
        let ev = append_event_in_tx(conn, session_id, &event_type, use_ts, data, None, None)?;
        appended.push(ev);
    }
    materialize(conn, session_id, ts, false)?;
    Ok(appended)
}

/// Open-time recovery across every session.
pub fn recover_stale_sessions(conn: &Connection, instance_id: &str, ts: &str) -> Result<(usize, usize)> {
    let ids: Vec<String> = {
        let mut stmt = conn.prepare("SELECT id FROM sessions ORDER BY rowid ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut recovered = 0usize;
    let mut synthetic = 0usize;
    for id in ids {
        let appended = with_tx(conn, |tx| recover_session(tx, &id, CloseCause::Interrupted, instance_id, ts))?;
        if !appended.is_empty() {
            recovered += 1;
            synthetic += appended.len();
            tracing::warn!(
                session = %id,
                closers = appended.len(),
                "recovered interrupted session tail (unknown tool outcomes are not replayed)"
            );
        }
    }
    Ok((recovered, synthetic))
}

/// Run schema ensure + format migration + crash recovery at database open.
pub fn on_open(conn: &Connection, instance_id: &str, ts: &str) -> Result<OpenReport> {
    ensure_schema(conn)?;
    let migrated_sessions = migrate_sessions(conn, ts)?;
    let (recovered_sessions, synthetic_events) = recover_stale_sessions(conn, instance_id, ts)?;
    Ok(OpenReport {
        migrated_sessions,
        recovered_sessions,
        synthetic_events,
    })
}

// ---------------------------------------------------------------------------
// Message / tool mutation APIs (event-sourced)
// ---------------------------------------------------------------------------

/// Append a displayed message through the event log and project it.
pub fn append_message(
    conn: &Connection,
    session_id: &str,
    role: &str,
    content: &str,
    tool_calls: Option<&Value>,
    attachments: &[crate::dto::AttachmentRef],
    ts: &str,
) -> Result<i64> {
    let event = with_tx(conn, |tx| -> Result<SessionEvent> {
        let ev = match role {
            "user" => {
                let mut message = json!({ "content": content });
                if !attachments.is_empty() {
                    message["attachments"] = serde_json::to_value(attachments)?;
                }
                append_event_in_tx(
                    tx,
                    session_id,
                    "user/message",
                    ts,
                    json!({ "message": message }),
                    Some("append"),
                    None,
                )?
            }
            "assistant" => append_event_in_tx(
                tx,
                session_id,
                "assistant/message",
                ts,
                json!({ "message": { "content": content, "tool_calls": tool_calls } }),
                Some("append"),
                None,
            )?,
            "system" => append_event_in_tx(
                tx,
                session_id,
                "system/message",
                ts,
                json!({ "message": { "content": content }, "tool_calls": tool_calls }),
                Some("append"),
                None,
            )?,
            "tool" => {
                let (name, status, call_id) = derive_tool_info(content, tool_calls);
                let call_id = if call_id.is_empty() {
                    format!("row-call-{}", uuid::Uuid::new_v4())
                } else {
                    call_id
                };
                let meta = parse_tool_meta(&tool_calls.cloned());
                if status == "running" || status == "awaiting_approval" {
                    let args = meta
                        .as_ref()
                        .and_then(|m| m["args"].as_str())
                        .unwrap_or("")
                        .to_string();
                    let call_ev = append_event_in_tx(
                        tx,
                        session_id,
                        "tool/call",
                        ts,
                        json!({
                            "callId": call_id,
                            "name": name,
                            "arguments": args,
                            "args_short": compact_args_short(&args),
                            "legacy": { "content": content, "tool_calls": tool_calls },
                        }),
                        Some("append"),
                        None,
                    )?;
                    if status == "awaiting_approval" {
                        let approval = meta
                            .as_ref()
                            .and_then(|m| m.get("approval"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        append_event_in_tx(
                            tx,
                            session_id,
                            "approval/request",
                            ts,
                            json!({
                                "callId": call_id,
                                "approval_id": approval["approval_id"].as_str().unwrap_or(""),
                                "tool": name,
                                "args_json": args,
                                "args_short": compact_args_short(&args),
                                "approval": approval,
                                "meta": meta,
                                "content": content,
                            }),
                            None,
                            None,
                        )?;
                    }
                    call_ev
                } else {
                    append_event_in_tx(
                        tx,
                        session_id,
                        "tool/result",
                        ts,
                        json!({
                            "callId": call_id,
                            "name": name,
                            "status": status,
                            "legacy": { "content": content, "tool_calls": tool_calls },
                        }),
                        Some("append"),
                        None,
                    )?
                }
            }
            other => append_event_in_tx(
                tx,
                session_id,
                "system/message",
                ts,
                json!({ "message": { "content": content, "role": other }, "tool_calls": tool_calls }),
                Some("append"),
                None,
            )?,
        };
        materialize(tx, session_id, ts, false)?;
        Ok(ev)
    })?;
    lookup_message_id(conn, session_id, event.seq)
}

fn lookup_message_id(conn: &Connection, session_id: &str, event_seq: i64) -> Result<i64> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM messages WHERE session_id = ?1 AND event_seq = ?2 ORDER BY id ASC LIMIT 1",
            params![session_id, event_seq],
            |r| r.get(0),
        )
        .optional()?;
    Ok(id.unwrap_or(0))
}

/// Rewrite a tool row through the event log (backward-compatible entry point
/// for Db::update_tool_message). The projection keeps the same row id and
/// transcript position.
pub fn update_tool_message(
    conn: &Connection,
    id: i64,
    content: &str,
    tool_calls: Option<&Value>,
    ts: &str,
) -> Result<()> {
    if id <= 0 {
        return Ok(());
    }
    with_tx(conn, |tx| -> Result<()> {
        let row: Option<(String, String, Option<i64>, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT session_id, role, event_seq, call_id, tool_calls FROM messages WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((session_id, role, _event_seq, call_id, old_tc)) = row else {
            return Ok(());
        };
        if role != "tool" {
            return Ok(());
        }
        let (name, status, meta_call_id) = derive_tool_info(content, tool_calls);
        let call_id = call_id
            .filter(|s| !s.is_empty())
            .or_else(|| if meta_call_id.is_empty() { None } else { Some(meta_call_id) })
            .unwrap_or_else(|| format!("row-{id}"));
        let old_meta = old_tc
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let new_meta = parse_tool_meta(&tool_calls.cloned());
        let args = new_meta
            .as_ref()
            .and_then(|m| m["args"].as_str())
            .or_else(|| {
                old_meta
                    .as_ref()
                    .and_then(|m| m.as_array())
                    .and_then(|a| a.first())
                    .and_then(|f| f["args"].as_str())
            })
            .unwrap_or("")
            .to_string();
        if status == "awaiting_approval" {
            let meta = new_meta.unwrap_or(Value::Null);
            let approval = meta.get("approval").cloned().unwrap_or(Value::Null);
            append_event_in_tx(
                tx,
                &session_id,
                "approval/request",
                ts,
                json!({
                    "callId": call_id,
                    "approval_id": approval["approval_id"].as_str().unwrap_or(""),
                    "tool": meta["name"].as_str().unwrap_or(&name),
                    "args_json": args,
                    "args_short": compact_args_short(&args),
                    "approval": approval,
                    "meta": meta,
                    "content": content,
                }),
                None,
                None,
            )?;
        } else {
            let outcome = new_meta
                .as_ref()
                .and_then(|m| m.get("outcome"))
                .and_then(|v| v.as_str())
                .unwrap_or(status.as_str())
                .to_string();
            let meta_result = new_meta
                .as_ref()
                .and_then(|m| m.get("result"))
                .cloned()
                .unwrap_or(Value::Null);
            let meta_error = new_meta
                .as_ref()
                .and_then(|m| m.get("error"))
                .cloned()
                .unwrap_or(Value::Null);
            append_event_in_tx(
                tx,
                &session_id,
                "tool/result",
                ts,
                json!({
                    "callId": call_id,
                    "name": name,
                    "status": status,
                    "outcome": outcome,
                    "result": meta_result,
                    "error": meta_error,
                    "args": args,
                    "args_short": compact_args_short(&args),
                    "content": content,
                    "meta": new_meta,
                }),
                None,
                None,
            )?;
        }
        materialize(tx, &session_id, ts, false)?;
        Ok(())
    })
}

/// Attach assistant reasoning through an append-only message/reasoning event.
pub fn set_message_reasoning(conn: &Connection, id: i64, reasoning: &str, ts: &str) -> Result<()> {
    if id <= 0 || reasoning.trim().is_empty() {
        return Ok(());
    }
    with_tx(conn, |tx| -> Result<()> {
        let row: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT session_id, event_seq FROM messages WHERE id = ?1",
                params![id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)),
            )
            .optional()?;
        let Some((session_id, event_seq)) = row else {
            return Ok(());
        };
        let Some(seq) = event_seq else {
            return Ok(());
        };
        append_event_in_tx(
            tx,
            &session_id,
            "message/reasoning",
            ts,
            json!({ "event_seq": seq, "reasoning": reasoning }),
            None,
            None,
        )?;
        materialize(tx, &session_id, ts, false)?;
        Ok(())
    })
}

/// Close every still-running tool row of a session with status. A running
/// tool body may already have had a side effect, so the persisted outcome is
/// marked unknown (error_code=TOOL_OUTCOME_UNKNOWN); the tool is never
/// replayed automatically.
pub fn finalize_running_tool_rows(conn: &Connection, session_id: &str, status: &str, ts: &str) -> Result<usize> {
    with_tx(conn, |tx| -> Result<usize> {
        let events = read_events(tx, session_id)?;
        let projected = derive_messages(&events);
        let mut count = 0usize;
        for m in &projected {
            if m.role != "tool" || meta_status_of(&m.tool_calls).as_deref() != Some("running") {
                continue;
            }
            let call_id = m
                .call_id
                .clone()
                .or_else(|| {
                    m.tool_calls
                        .as_ref()
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|f| f["call_id"].as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| format!("row-{}", m.event_seq));
            let name = m
                .tool_calls
                .as_ref()
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f["name"].as_str())
                .unwrap_or("tool")
                .to_string();
            let mut data = json!({
                "callId": call_id,
                "name": name,
                "status": status,
                "finalize": true,
            });
            if status == "cancelled" {
                data["outcome"] = json!("unknown");
                data["error_code"] = json!(TOOL_OUTCOME_UNKNOWN);
            }
            if let Some(step) = open_step_of(&events) {
                data["turn"] = json!(step.0);
                data["step"] = json!(step.1);
            }
            append_event_in_tx(tx, session_id, "tool/result", ts, data, None, None)?;
            count += 1;
        }
        if count > 0 {
            materialize(tx, session_id, ts, false)?;
        }
        Ok(count)
    })
}

fn open_step_of(events: &[SessionEvent]) -> Option<(u64, u64)> {
    let mut open: Option<(u64, u64)> = None;
    for ev in events {
        match ev.event_type.as_str() {
            "step/start" => {
                open = Some((ev.data["turn"].as_u64().unwrap_or(0), ev.data["step"].as_u64().unwrap_or(0)));
            }
            "step/end" | "turn/end" => open = None,
            _ => {}
        }
    }
    open
}

/// Invalidate every waiting approval across all sessions (restart semantics:
/// the waiting thread lived in the previous process). Event-sourced: appends
/// approval/decision{invalidated} + tool/result{invalidated}. Returns the
/// number of invalidated approvals.
pub fn invalidate_stale_approvals(conn: &Connection, ts: &str) -> Result<usize> {
    let session_ids: Vec<String> = {
        let mut stmt = conn.prepare("SELECT id FROM sessions ORDER BY rowid ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut total = 0usize;
    for session_id in session_ids {
        total += with_tx(conn, |tx| -> Result<usize> {
            let events = read_events(tx, &session_id)?;
            if events.is_empty() {
                return Ok(0);
            }
            let projected = derive_messages(&events);
            let mut count = 0usize;
            for m in &projected {
                if m.role != "tool" || meta_status_of(&m.tool_calls).as_deref() != Some("awaiting_approval") {
                    continue;
                }
                let Some(meta) = m
                    .tool_calls
                    .as_ref()
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .cloned()
                else {
                    continue;
                };
                let call_id = m
                    .call_id
                    .clone()
                    .or_else(|| meta["call_id"].as_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| format!("row-{}", m.event_seq));
                let name = meta["name"].as_str().unwrap_or("tool").to_string();
                let approval_id = meta["approval"]["approval_id"].as_str().unwrap_or("").to_string();
                let mut new_meta = meta.clone();
                new_meta["status"] = json!("invalidated");
                new_meta["result"] = json!(APPROVAL_INVALIDATED_TEXT);
                new_meta["error"] = Value::Null;
                new_meta["error_code"] = json!(TOOL_NOT_STARTED);
                new_meta["outcome"] = json!("invalidated");
                append_event_in_tx(
                    tx,
                    &session_id,
                    "approval/decision",
                    ts,
                    json!({
                        "callId": call_id,
                        "approval_id": approval_id,
                        "decision": "invalidated",
                    }),
                    None,
                    None,
                )?;
                append_event_in_tx(
                    tx,
                    &session_id,
                    "tool/result",
                    ts,
                    json!({
                        "callId": call_id,
                        "name": name,
                        "status": "invalidated",
                        "content": format!("{name} invalidated"),
                        "meta": new_meta,
                    }),
                    None,
                    None,
                )?;
                count += 1;
            }
            if count > 0 {
                materialize(tx, &session_id, ts, false)?;
            }
            Ok(count)
        })?;
    }
    Ok(total)
}

/// v4.0.0 (N2): consistent snapshot for /compact — the projected rows and the
/// highest event seq at the same instant. The summary is built from these rows
/// and the boundary travels to add_compaction_replacement_until so messages
/// appended later (while the model summarizer runs) are never shadowed.
pub fn compaction_snapshot(
    conn: &Connection,
    session_id: &str,
    ts: &str,
) -> Result<(Vec<crate::db::MessageRow>, i64)> {
    with_tx(conn, |tx| -> Result<(Vec<crate::db::MessageRow>, i64)> {
        adopt_unlinked_messages(tx, session_id, ts)?;
        let events = read_events(tx, session_id)?;
        let boundary = events.iter().map(|e| e.seq).max().unwrap_or(-1);
        let projected = derive_messages(&events);
        reconcile_projection(tx, session_id, &projected, false)?;
        record_projection_state(tx, session_id)?;
        let rows = crate::db::select_messages_legacy_shape(tx, session_id)?;
        Ok((rows, boundary))
    })
}

/// v4.0.0 (N4): a system row that is a compaction checkpoint (as opposed to a
/// user-authored system message or a turn-outcome note).
fn is_compaction_checkpoint_projection(m: &ProjectedMessage) -> bool {
    m.role == "system"
        && m.tool_calls
            .as_ref()
            .and_then(|tc| tc.get("kind"))
            .and_then(|k| k.as_str())
            == Some("compaction")
}

/// Append a compaction summary (event-sourced). Returns the projected system
/// message row id.
pub fn add_compaction_summary(conn: &Connection, session_id: &str, content: &str, ts: &str) -> Result<i64> {
    let summary_seq = with_tx(conn, |tx| -> Result<i64> {
        append_event_in_tx(
            tx,
            session_id,
            "compaction/start",
            ts,
            json!({ "kind": "summary" }),
            None,
            None,
        )?;
        let summary = append_event_in_tx(
            tx,
            session_id,
            "compaction/summary",
            ts,
            json!({ "content": content, "kind": "summary" }),
            Some("append"),
            None,
        )?;
        append_event_in_tx(
            tx,
            session_id,
            "compaction/end",
            ts,
            json!({ "kind": "summary" }),
            None,
            None,
        )?;
        materialize(tx, session_id, ts, false)?;
        Ok(summary.seq)
    })?;
    lookup_message_id(conn, session_id, summary_seq)
}

/// v4.0.0 (P1-1): append a manual /compact checkpoint AND actually fold the
/// non-system history out of the projection. The log keeps every original
/// event (append-only); the compaction/end event's shadow range hides the old
/// non-system messages from derive_messages, so later list_messages / model
/// requests see the checkpoint plus only newer turns.
pub fn add_compaction_replacement(
    conn: &Connection,
    session_id: &str,
    content: &str,
    ts: &str,
) -> Result<i64> {
    add_compaction_replacement_until(conn, session_id, content, ts, None)
}

/// v4.0.0 (N2): /compact folds only the history that existed when the model
/// summary started. Any turn that wrote new messages while the summarizer was
/// running has event_seq > boundary_seq and MUST stay visible after the
/// compaction/end shadow range is written.
pub fn add_compaction_replacement_until(
    conn: &Connection,
    session_id: &str,
    content: &str,
    ts: &str,
    boundary_seq: Option<i64>,
) -> Result<i64> {
    let summary_seq = with_tx(conn, |tx| -> Result<i64> {
        // Adopt any directly-inserted message rows into the log first so their
        // event_seq values are inside the shadow range.
        adopt_unlinked_messages(tx, session_id, ts)?;
        let events = read_events(tx, session_id)?;
        let projected = derive_messages(&events);
        let mut seqs: Vec<i64> = projected
            .iter()
            .filter(|m| {
                m.role != "system"
                    && boundary_seq.map(|b| m.event_seq <= b).unwrap_or(true)
            })
            .map(|m| m.event_seq)
            .collect();
        seqs.sort_unstable();
        let range = match (seqs.first().copied(), seqs.last().copied()) {
            (Some(s), Some(e)) => Some((s, e)),
            _ => None,
        };
        append_event_in_tx(
            tx,
            session_id,
            "compaction/start",
            ts,
            json!({ "kind": "replace" }),
            None,
            None,
        )?;
        let summary = append_event_in_tx(
            tx,
            session_id,
            "compaction/summary",
            ts,
            json!({ "content": content, "kind": "replace" }),
            Some("append"),
            None,
        )?;
        let mut end_data = json!({ "kind": "replace", "clear_non_system": false });
        if let Some((start, end)) = range {
            end_data["shadow_start"] = json!(start);
            end_data["shadow_end"] = json!(end);
        }
        append_event_in_tx(
            tx,
            session_id,
            "compaction/end",
            ts,
            end_data,
            None,
            None,
        )?;
        materialize(tx, session_id, ts, true)?;
        Ok(summary.seq)
    })?;
    lookup_message_id(conn, session_id, summary_seq)
}

/// Rewind a session to before the message with row id from_id: append-only
/// session/truncated event + reproject (the old events stay in the log).
/// Runs in one transaction so an FTS rebuild failure rolls the event back too.
pub fn truncate_from_message(conn: &Connection, session_id: &str, from_id: i64, ts: &str) -> Result<usize> {
    with_tx(conn, |tx| -> Result<usize> {
        let cut_event_seq: Option<i64> = tx
            .query_row(
                "SELECT event_seq FROM messages WHERE session_id = ?1 AND id = ?2",
                params![session_id, from_id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten();
        let cut = match cut_event_seq {
            Some(seq) => seq,
            None => {
                let min_seq: Option<Option<i64>> = tx
                    .query_row(
                        "SELECT MIN(event_seq) FROM messages WHERE session_id = ?1 AND id >= ?2",
                        params![session_id, from_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                match min_seq.flatten() {
                    Some(seq) => seq,
                    None => return Ok(0),
                }
            }
        };
        let events = read_events(tx, session_id)?;
        let projected = derive_messages(&events);
        let removed = projected.iter().filter(|m| m.event_seq >= cut).count();
        if removed == 0 {
            return Ok(0);
        }
        append_event_in_tx(
            tx,
            session_id,
            "session/truncated",
            ts,
            json!({ "cut_event_seq": cut, "cut_message_id": from_id, "removed": removed }),
            None,
            None,
        )?;
        materialize(tx, session_id, ts, true)?;
        Ok(removed)
    })
}

/// Clear every non-system message (context clearing) as an event-sourced
/// surface replacement: compaction/start + compaction/end{clear_non_system}.
pub fn clear_non_system(conn: &Connection, session_id: &str, ts: &str) -> Result<usize> {
    with_tx(conn, |tx| -> Result<usize> {
        let events = read_events(tx, session_id)?;
        let projected = derive_messages(&events);
        let removed = projected.iter().filter(|m| m.role != "system").count();
        append_event_in_tx(
            tx,
            session_id,
            "compaction/start",
            ts,
            json!({ "kind": "clear" }),
            None,
            None,
        )?;
        append_event_in_tx(
            tx,
            session_id,
            "compaction/end",
            ts,
            json!({ "kind": "clear", "clear_non_system": true }),
            None,
            None,
        )?;
        materialize(tx, session_id, ts, true)?;
        Ok(removed)
    })
}

// ---------------------------------------------------------------------------
// Turn / step / request / checkpoint lifecycle
// ---------------------------------------------------------------------------

fn open_turn_of(events: &[SessionEvent]) -> Option<u64> {
    let mut open: Option<u64> = None;
    for ev in events {
        match ev.event_type.as_str() {
            "turn/start" => open = ev.data["turn"].as_u64(),
            "turn/end" => open = None,
            _ => {}
        }
    }
    open
}

fn max_turn_of(events: &[SessionEvent]) -> u64 {
    events
        .iter()
        .filter(|e| e.event_type == "turn/start")
        .filter_map(|e| e.data["turn"].as_u64())
        .max()
        .unwrap_or(0)
}

fn open_turn_and_step(events: &[SessionEvent]) -> (Option<u64>, Option<u64>) {
    let mut open_turn: Option<u64> = None;
    let mut open_step: Option<u64> = None;
    for ev in events {
        match ev.event_type.as_str() {
            "turn/start" => {
                open_turn = ev.data["turn"].as_u64();
                open_step = None;
            }
            "turn/end" => {
                open_turn = None;
                open_step = None;
            }
            "step/start" => {
                open_step = ev.data["step"].as_u64();
            }
            "step/end" => {
                open_step = None;
            }
            _ => {}
        }
    }
    (open_turn, open_step)
}

/// Begin a turn: appends turn/start{turn} and returns the turn number.
pub fn begin_turn(conn: &Connection, session_id: &str, instance_id: &str, ts: &str) -> Result<u64> {
    with_tx(conn, |tx| -> Result<u64> {
        let events = read_events(tx, session_id)?;
        if let Some(open) = open_turn_of(&events) {
            return Ok(open);
        }
        let turn = max_turn_of(&events) + 1;
        append_event_in_tx(
            tx,
            session_id,
            "turn/start",
            ts,
            json!({
                "turn": turn,
                "owner_pid": std::process::id() as i64,
                "owner_instance": instance_id,
            }),
            None,
            None,
        )?;
        Ok(turn)
    })
}

/// End the open turn: closes an open step and appends turn/end{reason} plus
/// optional usage accounting on the step/end event.
pub fn end_turn(
    conn: &Connection,
    session_id: &str,
    reason: &str,
    usage: Option<Value>,
    ts: &str,
) -> Result<bool> {
    with_tx(conn, |tx| -> Result<bool> {
        let events = read_events(tx, session_id)?;
        let (open_turn, open_step) = open_turn_and_step(&events);
        let Some(turn) = open_turn else {
            return Ok(false);
        };
        let mut usage = usage;
        if let Some(step) = open_step {
            let mut data = json!({ "turn": turn, "step": step });
            if let Some(u) = usage.take() {
                data["usage"] = u;
            }
            append_event_in_tx(tx, session_id, "step/end", ts, data, None, None)?;
        }
        let mut data = json!({
            "turn": turn,
            "reason": { "kind": reason },
        });
        // Usage is recorded once (on step/end when a step is open) so telemetry
        // does not double-count the same turn.
        if let Some(u) = usage {
            data["usage"] = u;
        }
        append_event_in_tx(tx, session_id, "turn/end", ts, data, None, None)?;
        Ok(true)
    })
}

fn last_request_header(events: &[SessionEvent]) -> Option<Value> {
    events
        .iter()
        .rev()
        .find(|e| e.event_type == "request/header")
        .map(|e| e.data["header"].clone())
}

/// Durability checkpoint before a model request (fail-closed). If step
/// differs from the open step, closes the previous step and opens the new one;
/// appends request/header when the request envelope changed and
/// checkpoint{model_request}, committed with synchronous=FULL.
pub fn checkpoint_before_request(
    conn: &Connection,
    session_id: &str,
    instance_id: &str,
    step: u64,
    header: Option<Value>,
    ts: &str,
) -> Result<SessionEvent> {
    durable_tx(conn, |tx| -> Result<SessionEvent> {
        let events = read_events(tx, session_id)?;
        let (open_turn, open_step) = open_turn_and_step(&events);
        let turn = match open_turn {
            Some(t) => t,
            None => {
                let turn = max_turn_of(&events) + 1;
                append_event_in_tx(
                    tx,
                    session_id,
                    "turn/start",
                    ts,
                    json!({
                        "turn": turn,
                        "owner_pid": std::process::id() as i64,
                        "owner_instance": instance_id,
                    }),
                    None,
                    None,
                )?;
                turn
            }
        };
        let step = if step == 0 { 1 } else { step };
        if open_step != Some(step) {
            if let Some(prev) = open_step {
                append_event_in_tx(
                    tx,
                    session_id,
                    "step/end",
                    ts,
                    json!({ "turn": turn, "step": prev }),
                    None,
                    None,
                )?;
            }
            append_event_in_tx(
                tx,
                session_id,
                "step/start",
                ts,
                json!({ "turn": turn, "step": step }),
                None,
                None,
            )?;
        }
        if let Some(h) = header {
            let prev = last_request_header(&events);
            if prev.as_ref() != Some(&h) {
                let reason = if prev.is_none() { "initial" } else { "change" };
                append_event_in_tx(
                    tx,
                    session_id,
                    "request/header",
                    ts,
                    json!({ "header": h, "reason": reason }),
                    None,
                    None,
                )?;
            }
        }
        append_event_in_tx(
            tx,
            session_id,
            "checkpoint",
            ts,
            json!({
                "kind": "model_request",
                "turn": turn,
                "step": step,
                "owner_pid": std::process::id() as i64,
                "owner_instance": instance_id,
            }),
            None,
            None,
        )
    })
}

/// Durability checkpoint before a top-level tool body runs (fail-closed).
pub fn checkpoint_before_tool(
    conn: &Connection,
    session_id: &str,
    call_id: &str,
    name: &str,
    args: &str,
    ts: &str,
) -> Result<SessionEvent> {
    let args_short = compact_args_short(args);
    durable_tx(conn, |tx| -> Result<SessionEvent> {
        let events = read_events(tx, session_id)?;
        let recorded = events
            .iter()
            .any(|e| e.event_type == "tool/call" && e.data["callId"].as_str() == Some(call_id));
        let (open_turn, open_step) = open_turn_and_step(&events);
        if !recorded {
            let mut data = json!({
                "callId": call_id,
                "name": name,
                "arguments": args,
                "args_short": args_short,
            });
            if let Some(t) = open_turn {
                data["turn"] = json!(t);
            }
            if let Some(s) = open_step {
                data["step"] = json!(s);
            }
            append_event_in_tx(tx, session_id, "tool/call", ts, data, Some("append"), None)?;
        }
        let mut data = json!({
            "kind": "tool_dispatch",
            "call_id": call_id,
            "name": name,
            "owner_pid": std::process::id() as i64,
        });
        if let Some(t) = open_turn {
            data["turn"] = json!(t);
        }
        if let Some(s) = open_step {
            data["step"] = json!(s);
        }
        let ev = append_event_in_tx(tx, session_id, "checkpoint", ts, data, None, None)?;
        materialize(tx, session_id, ts, false)?;
        Ok(ev)
    })
}

/// Record a settled failed/retried model attempt (no model-visible message).
pub fn append_assistant_attempt(conn: &Connection, session_id: &str, attempt: u64, max: u64, ts: &str) -> Result<()> {
    with_tx(conn, |tx| -> Result<()> {
        let events = read_events(tx, session_id)?;
        let (open_turn, open_step) = open_turn_and_step(&events);
        append_event_in_tx(
            tx,
            session_id,
            "assistant/attempt",
            ts,
            json!({
                "attempt": attempt,
                "max": max,
                "turn": open_turn,
                "step": open_step,
                "reason": "retry",
            }),
            None,
            None,
        )?;
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Fork / replay / telemetry
// ---------------------------------------------------------------------------

/// Fork a session at a message boundary from its event log. Copies the prefix
/// events up to the cut into the new session, appends the inherited-seed marker
/// plus forked-cause closers for an open tail (reference buildForkSeed), and
/// materializes the child's projection. Returns the number of projected
/// messages in the child.
pub fn fork_session(
    conn: &Connection,
    from: &str,
    at_message_id: Option<i64>,
    new_id: &str,
    ts: &str,
) -> Result<usize> {
    with_tx(conn, |tx| -> Result<usize> {
        let title: String = tx
            .query_row(
                "SELECT title FROM sessions WHERE id = ?1",
                params![from],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        if title.is_empty() {
            bail!("no conversation with id {from}");
        }
        let fork_title = format!("{title} (fork)");
        let inserted = tx.execute(
            "INSERT INTO sessions (id, title, created_at, updated_at, kind, category, folder_id, pinned) \
             SELECT ?1, ?2, ?3, ?3, kind, category, folder_id, 0 FROM sessions WHERE id = ?4",
            params![new_id, fork_title, ts, from],
        )?;
        if inserted == 0 {
            bail!("no conversation with id {from}");
        }
        let events = read_events(tx, from)?;
        let cut_seq: Option<i64> = match at_message_id {
            None => events.last().map(|e| e.seq),
            Some(mid) => {
                let exact: Option<Option<i64>> = tx
                    .query_row(
                        "SELECT event_seq FROM messages WHERE session_id = ?1 AND id = ?2",
                        params![from, mid],
                        |r| r.get::<_, Option<i64>>(0),
                    )
                    .optional()?;
                match exact.flatten() {
                    Some(seq) => Some(seq),
                    None => {
                        let max_seq: Option<Option<i64>> = tx
                            .query_row(
                                "SELECT MAX(event_seq) FROM messages WHERE session_id = ?1 AND id <= ?2",
                                params![from, mid],
                                |r| r.get(0),
                            )
                            .optional()?;
                        max_seq.flatten()
                    }
                }
            }
        };
        let prefix: Vec<&SessionEvent> = match cut_seq {
            Some(cut) => events.iter().filter(|e| e.seq <= cut).collect(),
            None => Vec::new(),
        };
        let prefix_len = prefix.len();
        for (i, ev) in prefix.iter().enumerate() {
            insert_event_row(
                tx,
                new_id,
                i as i64,
                &ev.event_type,
                &ev.ts,
                &ev.data,
                ev.surface_op.as_deref(),
                ev.source_seqs.as_ref(),
            )?;
        }
        write_header(
            tx,
            &SessionHeader {
                session_id: new_id.to_string(),
                format_version: SESSION_FORMAT_VERSION,
                parent_session: from.to_string(),
                origin: "fork".to_string(),
                inherited_count: prefix_len as i64,
                fork_seq: cut_seq,
                created_at: ts.to_string(),
                updated_at: ts.to_string(),
            },
        )?;
        let copied: Vec<SessionEvent> = read_events(tx, new_id)?;
        append_event_in_tx(
            tx,
            new_id,
            "session/end-seed",
            ts,
            json!({
                "inherited": true,
                "parent_session": from,
                "cut_seq": cut_seq,
                "inherited_count": prefix_len,
            }),
            None,
            None,
        )?;
        let closers = open_tail_closers(&copied, CloseCause::Forked);
        for (event_type, ev_ts, data) in closers {
            let use_ts = if ev_ts.is_empty() { ts } else { ev_ts.as_str() };
            append_event_in_tx(tx, new_id, &event_type, use_ts, data, None, None)?;
        }
        let projected = materialize(tx, new_id, ts, true)?;
        tracing::info!(
            from = %from,
            new_session = %new_id,
            inherited_events = prefix_len,
            messages = projected.len(),
            "conversation forked from event log"
        );
        Ok(projected.len())
    })
}

/// Replay: re-derive the projection from the event log, reconcile messages
/// and rebuild the FTS index. Returns whether anything needed repair.
pub fn replay_session(conn: &Connection, session_id: &str, ts: &str) -> Result<ReplayReport> {
    let (header, event_count, events_by_type, projected, repaired, telemetry) =
        with_tx(conn, |tx| -> Result<(SessionHeader, usize, BTreeMap<String, u64>, Vec<ProjectedMessage>, bool, SessionTelemetry)> {
            adopt_unlinked_messages(tx, session_id, ts)?;
            let events = read_events(tx, session_id)?;
            let projected = derive_messages(&events);
            let existing = crate::db::select_messages_legacy_shape(tx, session_id)?;
            let repaired = existing.len() != projected.len()
                || existing.iter().zip(projected.iter()).any(|(row, pm)| {
                    row.role != pm.role
                        || row.content != pm.content
                        || row.reasoning != pm.reasoning
                        || row.attachments.len() != pm.attachments.len()
                        || row.tool_calls.as_ref().map(|v| v.to_string())
                            != pm.tool_calls.as_ref().map(|v| v.to_string())
                });
            reconcile_projection(tx, session_id, &projected, true)?;
            let mut by_type: BTreeMap<String, u64> = BTreeMap::new();
            for ev in &events {
                *by_type.entry(ev.event_type.clone()).or_insert(0) += 1;
            }
            let header = read_header(tx, session_id)?.unwrap_or(SessionHeader {
                session_id: session_id.to_string(),
                format_version: SESSION_FORMAT_VERSION,
                parent_session: String::new(),
                origin: "new".to_string(),
                inherited_count: 0,
                fork_seq: None,
                created_at: ts.to_string(),
                updated_at: ts.to_string(),
            });
            let telemetry = telemetry_for(session_id, &header, &events, &projected);
            Ok((header, events.len(), by_type, projected, repaired, telemetry))
        })?;
    Ok(ReplayReport {
        session_id: session_id.to_string(),
        format_version: header.format_version,
        event_count,
        message_count: projected.len(),
        repaired,
        events_by_type,
        telemetry,
    })
}

fn usage_u64(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(|x| x.as_u64()).unwrap_or(0)
}

/// Fold telemetry from committed events and the derived projection.
pub fn telemetry_for(
    session_id: &str,
    header: &SessionHeader,
    events: &[SessionEvent],
    projected: &[ProjectedMessage],
) -> SessionTelemetry {
    let mut t = SessionTelemetry {
        session_id: session_id.to_string(),
        format_version: header.format_version,
        parent_session: header.parent_session.clone(),
        origin: header.origin.clone(),
        inherited_count: header.inherited_count,
        event_count: events.len() as u64,
        first_ts: events.first().map(|e| e.ts.clone()).unwrap_or_default(),
        last_ts: events.last().map(|e| e.ts.clone()).unwrap_or_default(),
        ..Default::default()
    };
    for ev in events {
        let d = &ev.data;
        match ev.event_type.as_str() {
            "turn/start" => t.turns_started += 1,
            "turn/end" => {
                t.turns_ended += 1;
                let kind = d["reason"]["kind"].as_str().unwrap_or("");
                match kind {
                    "completed" => t.turns_completed += 1,
                    "cancelled" => t.turns_cancelled += 1,
                    "failed" | "error" => t.turns_failed += 1,
                    "interrupted" => t.turns_interrupted += 1,
                    "forked" => t.turns_forked += 1,
                    _ => {}
                }
                if let Some(u) = d.get("usage").filter(|u| u.is_object()) {
                    t.input_tokens += usage_u64(u, "prompt_tokens") + usage_u64(u, "input_tokens");
                    t.output_tokens += usage_u64(u, "completion_tokens") + usage_u64(u, "output_tokens");
                    t.cache_read_tokens += usage_u64(u, "cache_read_tokens");
                    t.cache_write_tokens += usage_u64(u, "cache_creation_tokens") + usage_u64(u, "cache_write_tokens");
                    t.reasoning_tokens += usage_u64(u, "reasoning_tokens");
                }
            }
            "step/start" => t.steps_started += 1,
            "step/end" => {
                t.steps_ended += 1;
                if let Some(u) = d.get("usage").filter(|u| u.is_object()) {
                    t.input_tokens += usage_u64(u, "prompt_tokens") + usage_u64(u, "input_tokens");
                    t.output_tokens += usage_u64(u, "completion_tokens") + usage_u64(u, "output_tokens");
                    t.cache_read_tokens += usage_u64(u, "cache_read_tokens");
                    t.cache_write_tokens += usage_u64(u, "cache_creation_tokens") + usage_u64(u, "cache_write_tokens");
                    t.reasoning_tokens += usage_u64(u, "reasoning_tokens");
                }
            }
            "assistant/attempt" => t.assistant_attempts += 1,
            "tool/call" => t.tool_calls += 1,
            "tool/result" => {
                t.tool_results += 1;
                let status = d["status"].as_str().unwrap_or("");
                let outcome = d["outcome"].as_str().unwrap_or("");
                let code = d["error_code"].as_str().unwrap_or("");
                if status == "error" || status == "denied" || status == "timed_out" {
                    t.tool_errors += 1;
                }
                if status == "cancelled" {
                    t.tool_cancelled += 1;
                }
                if status == "invalidated" || outcome == "invalidated" {
                    t.tool_invalidated += 1;
                }
                if status == "unknown" || outcome == "unknown" || code == TOOL_OUTCOME_UNKNOWN {
                    t.tool_unknown_outcomes += 1;
                }
            }
            "approval/request" => t.approvals_requested += 1,
            "approval/decision" => {
                t.approvals_decided += 1;
                if d["decision"].as_str() == Some("invalidated") {
                    t.approvals_invalidated += 1;
                }
            }
            "compaction/summary" => t.compactions += 1,
            "compaction/end" => {
                if d["clear_non_system"].as_bool().unwrap_or(false) {
                    t.compactions_cleared += 1;
                }
            }
            "session/truncated" => t.rewind_count += 1,
            "session/end-seed" => {
                if d["inherited"].as_bool().unwrap_or(false) {
                    t.forks_marked += 1;
                }
            }
            "checkpoint" => {
                t.checkpoints += 1;
                let kind = d["kind"].as_str().unwrap_or("unknown").to_string();
                *t.checkpoints_by_kind.entry(kind).or_insert(0) += 1;
            }
            _ => {}
        }
    }
    t.llm_requests = *t.checkpoints_by_kind.get("model_request").unwrap_or(&0);
    t.messages_visible = projected.len() as u64;
    for m in projected {
        match m.role.as_str() {
            "user" => t.user_messages += 1,
            "assistant" => t.assistant_messages += 1,
            "tool" => t.tool_messages += 1,
            _ => t.system_messages += 1,
        }
    }
    t
}

/// Compute telemetry for a session from its event log.
pub fn session_telemetry(conn: &Connection, session_id: &str) -> Result<SessionTelemetry> {
    let events = read_events(conn, session_id)?;
    let header = read_header(conn, session_id)?.unwrap_or(SessionHeader {
        session_id: session_id.to_string(),
        format_version: SESSION_FORMAT_VERSION,
        parent_session: String::new(),
        origin: "new".to_string(),
        inherited_count: 0,
        fork_seq: None,
        created_at: String::new(),
        updated_at: String::new(),
    });
    let projected = derive_messages(&events);
    Ok(telemetry_for(session_id, &header, &events, &projected))
}

/// Read events with optional type / after-seq / limit filters.
pub fn query_events(
    conn: &Connection,
    session_id: &str,
    type_filter: Option<&str>,
    after_seq: Option<i64>,
    limit: Option<usize>,
) -> Result<Vec<SessionEvent>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, seq, type, ts, data, surface_op, source_seqs \
         FROM session_events WHERE session_id = ?1 \
         AND (?2 IS NULL OR type = ?2) AND (?3 IS NULL OR seq > ?3) \
         ORDER BY seq ASC LIMIT ?4",
    )?;
    let lim = limit.map(|n| n as i64).unwrap_or(-1);
    let rows = stmt.query_map(params![session_id, type_filter, after_seq, lim], row_to_event)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_with_base() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT 'S', \
             created_at TEXT NOT NULL, updated_at TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'chat', \
             category TEXT NOT NULL DEFAULT 'Other', folder_id TEXT NOT NULL DEFAULT 'default', \
             pinned INTEGER NOT NULL DEFAULT 0); \
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, \
             session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, \
             role TEXT NOT NULL, content TEXT NOT NULL, tool_calls TEXT, created_at TEXT NOT NULL, \
             seq INTEGER NOT NULL DEFAULT 0, attachments TEXT, reasoning TEXT); \
             CREATE VIRTUAL TABLE message_fts USING fts5(content, session_id UNINDEXED, \
             role UNINDEXED, ts UNINDEXED, message_id UNINDEXED, tokenize='trigram');",
        )
        .unwrap();
        ensure_schema(&conn).unwrap();
        conn
    }

    fn draft(ty: &str, data: Value) -> ArtifactEvent {
        ArtifactEvent {
            event_type: ty.to_string(),
            ts: "2026-01-01T00:00:00Z".to_string(),
            data,
            surface_op: None,
            source_seqs: None,
        }
    }

    #[test]
    fn chain_compiles_and_plans() {
        let chain = default_chain();
        assert_eq!(chain.current_version(), 4);
        assert_eq!(chain.plan_len(0).unwrap(), 4);
        assert_eq!(chain.plan_len(4).unwrap(), 0);
        let err = chain.plan_len(5).unwrap_err().to_string();
        assert!(err.contains("SESSION_FORMAT"), "{err}");
    }

    #[test]
    fn chain_rejects_missing_or_duplicated_edges() {
        let missing = FormatChain::compile(2, vec![Box::new(V0ToV1)]);
        assert!(missing.is_err());
        let dup = FormatChain::compile(
            2,
            vec![Box::new(V0ToV1), Box::new(V0ToV1), Box::new(V1ToV2)],
        );
        assert!(dup.is_err());
    }

    #[test]
    fn v0_to_v4_migration_frames_turns_and_tools() {
        let chain = default_chain();
        let header = ArtifactHeader {
            version: 0,
            session_id: "s".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_session: String::new(),
            origin: "migrated-v0".to_string(),
            inherited_count: 0,
        };
        let events = vec![
            draft("message", json!({"role":"user","content":"hi","created_at":"t1"})),
            draft("message", json!({"role":"assistant","content":"running","tool_calls":[{"name":"run_shell","status":"running","call_id":"c1","args":"{}"}]})),
            draft("message", json!({"role":"tool","content":"run_shell ok","tool_calls":[{"name":"run_shell","status":"ok","call_id":"c1","args":"{}","result":"done"}],"created_at":"t2"})),
            draft("message", json!({"role":"assistant","content":"bye","created_at":"t3"})),
        ];
        let (h, out) = chain.migrate(header, events).unwrap();
        assert_eq!(h.version, 4);
        let types: Vec<&str> = out.iter().map(|e| e.event_type.as_str()).collect();
        assert_eq!(types[0], "session/created");
        assert!(types.contains(&"turn/start"));
        assert!(types.contains(&"step/start"));
        assert!(types.contains(&"tool/call"));
        assert!(types.contains(&"tool/result"));
        // Two step boundaries (step 1, step 2) + one tool dispatch.
        assert_eq!(types.iter().filter(|t| **t == "checkpoint").count(), 3);
        assert_eq!(out.last().unwrap().event_type, "turn/end");
    }

    #[test]
    fn telemetry_and_projection_from_events() {
        let conn = mem_with_base();
        conn.execute(
            "INSERT INTO sessions (id,title,created_at,updated_at) VALUES ('s','S','t0','t0')",
            [],
        )
        .unwrap();
        with_tx(&conn, |tx| {
            append_event_in_tx(tx, "s", "session/created", "t0", json!({"origin":"new"}), None, None)?;
            append_event_in_tx(tx, "s", "turn/start", "t0", json!({"turn":1}), None, None)?;
            append_event_in_tx(tx, "s", "step/start", "t0", json!({"turn":1,"step":1}), None, None)?;
            append_event_in_tx(tx, "s", "user/message", "t0", json!({"message":{"content":"hi"}}), Some("append"), None)?;
            append_event_in_tx(tx, "s", "tool/call", "t0", json!({"callId":"c1","name":"run_shell","arguments":"{}"}), Some("append"), None)?;
            append_event_in_tx(tx, "s", "checkpoint", "t0", json!({"kind":"tool_dispatch","call_id":"c1"}), None, None)?;
            append_event_in_tx(tx, "s", "tool/result", "t0", json!({"callId":"c1","name":"run_shell","status":"ok","result":"done","error":null}), None, None)?;
            append_event_in_tx(tx, "s", "step/end", "t0", json!({"turn":1,"step":1,"usage":{"prompt_tokens":10,"completion_tokens":5}}), None, None)?;
            append_event_in_tx(tx, "s", "turn/end", "t0", json!({"turn":1,"reason":{"kind":"completed"}}), None, None)?;
            Ok(())
        })
        .unwrap();
        let msgs = materialize(&conn, "s", "t0", true).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].content, "run_shell ok");
        let t = session_telemetry(&conn, "s").unwrap();
        assert_eq!(t.turns_completed, 1);
        assert_eq!(t.tool_calls, 1);
        assert_eq!(t.tool_results, 1);
        assert_eq!(t.input_tokens, 10);
        assert_eq!(t.output_tokens, 5);
        assert_eq!(t.checkpoints_by_kind.get("tool_dispatch"), Some(&1));
    }
}
