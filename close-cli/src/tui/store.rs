//! Sessions shared with the desktop app.
//!
//! Until v1.1.12 the TUI kept its own JSON files under `~/.close-code/sessions`,
//! which meant two things were broken at once: a conversation started in the
//! app was invisible in the terminal, and `/load` restored a transcript that
//! the model had never seen — the screen looked resumed while the agent's
//! context was empty. Both now read and write the same `sessions` / `messages`
//! rows as the app's sidebar.

use anyhow::Result;
use close_gui::db::{Db, MessageRow, SessionRow};

/// Thin wrapper: only the operations the terminal needs, so the TUI does not
/// grow a second copy of the app's session rules.
pub struct Store {
    db: Db,
}

/// Title shown in both sidebars. First line, trimmed, CJK-safe (chars, not
/// bytes: 30 chars of Chinese is a title, 30 bytes is three characters).
pub fn title_for(first_message: &str) -> String {
    let line = first_message.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        return "New chat".to_string();
    }
    let mut out: String = line.chars().take(30).collect();
    if line.chars().count() > 30 {
        out.push('…');
    }
    out
}

impl Store {
    pub fn open() -> Result<Self> {
        Ok(Self { db: Db::open()? })
    }

    /// Explicit path, for tests (never the live database).
    pub fn open_at(path: &std::path::PathBuf) -> Result<Self> {
        Ok(Self { db: Db::open_at(path)? })
    }

    pub fn list(&self) -> Vec<SessionRow> {
        self.db.list_sessions().unwrap_or_default()
    }

    pub fn messages(&self, id: &str) -> Vec<MessageRow> {
        self.db.list_messages(id).unwrap_or_default()
    }

    pub fn create(&self, title: &str) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let ts = chrono::Utc::now().to_rfc3339();
        self.db.create_session(&id, title, &ts)?;
        Ok(id)
    }

    pub fn append(&self, session_id: &str, role: &str, content: &str) -> Result<()> {
        let ts = chrono::Utc::now().to_rfc3339();
        self.db.add_message(session_id, role, content, None, &ts)?;
        self.db.touch_session(session_id, &ts)?;
        Ok(())
    }

    /// Record a Plan-mode answer as the conversation's active plan.
    ///
    /// `close plan` reads `plans`, and until v1.1.13 only the app wrote there
    /// (`runtime.rs:1914`), so the command was empty no matter what the
    /// terminal did. Marking earlier plans superseded is the app's rule
    /// (`db.rs:1276`), kept in `Db::save_plan`.
    pub fn save_plan(&self, session_id: &str, content: &str) -> Result<()> {
        let ts = chrono::Utc::now().to_rfc3339();
        self.db.save_plan(session_id, content, &ts)
    }

    /// The plan `close plan` would print for this conversation.
    pub fn active_plan(&self, session_id: &str) -> Option<String> {
        self.db.active_plan(session_id).ok().flatten()
    }

    /// v5.3.1: Cruise Mode flag persisted on the shared session row.
    pub fn session_cruise(&self, session_id: &str) -> bool {
        self.db.session_cruise(session_id).unwrap_or(false)
    }

    pub fn set_session_cruise(&self, session_id: &str, on: bool) -> Result<()> {
        self.db.set_session_cruise(session_id, on)?;
        Ok(())
    }

    /// v5.3.1: the persisted Cruise chain record (state, counters, last note).
    /// It lives in the shared SQLite cruise_chains table, so a chain paused in
    /// the desktop app is the same record the terminal reopens.
    pub fn cruise_chain(&self, session_id: &str) -> Option<close_core::cruise::CruiseChainRecord> {
        if session_id.is_empty() {
            return None;
        }
        self.db
            .cruise_chain(session_id)
            .ok()
            .flatten()
            .map(cruise_record_from_row)
    }

    /// v5.3.1: write the chain record for one conversation.
    pub fn save_cruise_chain(
        &self,
        session_id: &str,
        record: &close_core::cruise::CruiseChainRecord,
    ) -> Result<()> {
        if session_id.is_empty() {
            return Ok(());
        }
        self.db
            .set_cruise_chain(session_id, &cruise_row_from_record(record))?;
        Ok(())
    }

    /// v5.3.1: forget the chain record (Cruise switched off).
    pub fn clear_cruise_chain(&self, session_id: &str) -> Result<()> {
        if session_id.is_empty() {
            return Ok(());
        }
        self.db.clear_cruise_chain(session_id)?;
        Ok(())
    }

    pub fn rename(&self, session_id: &str, title: &str) -> Result<()> {
        let ts = chrono::Utc::now().to_rfc3339();
        self.db.rename_session(session_id, title, &ts)
    }

    pub fn delete(&self, session_id: &str) -> Result<()> {
        self.db.delete_session(session_id)
    }
    /// Archive or unarchive one conversation.
    ///
    /// v5.3.1: the desktop app archives a conversation and can bring it back;
    /// the terminal could only delete one. Both write the same column of the
    /// same row, so the two front ends see the same state.
    pub fn set_archived(&self, session_id: &str, archived: bool) -> Result<()> {
        self.db.set_session_archived(session_id, archived)
    }

    // ---- v3.1.1 (G07): real backends for the expanded slash commands ----

    /// Search conversations by title and archived message content (FTS5).
    /// Returns (title matches, message hits). A malformed FTS query degrades to
    /// title matches instead of failing the whole command.
    pub fn search(
        &self,
        query: &str,
    ) -> Result<(Vec<SessionRow>, Vec<close_gui::db::RecallHit>)> {
        let sessions = self.db.search_sessions(query, true)?;
        let hits = self.db.recall_cross_session(query, 12).unwrap_or_default();
        Ok((sessions, hits))
    }

    /// Background jobs, newest first. `session = None` lists every conversation
    /// (same as `close jobs`); `Some(id)` scopes to that conversation.
    pub fn bg_jobs(&self, session: Option<&str>) -> Result<Vec<close_gui::db::BgJobRow>> {
        self.db.bg_list(session.unwrap_or(""), None)
    }

    /// One background job by id (exact or unique prefix).
    pub fn bg_job(&self, id: &str) -> Result<Option<close_gui::db::BgJobRow>> {
        let id = id.trim();
        if id.is_empty() {
            return Ok(None);
        }
        if let Some(row) = self.db.bg_get(id)? {
            return Ok(Some(row));
        }
        let hits: Vec<_> = self
            .db
            .bg_list("", None)?
            .into_iter()
            .filter(|r| r.id.starts_with(id))
            .collect();
        Ok(if hits.len() == 1 { hits.into_iter().next() } else { None })
    }

    /// Export one conversation to a string (the same bundle `close export` prints).
    pub fn export_text(&self, session: &str, format: &str) -> Result<String> {
        let bundle = close_gui::export::export_session(&self.db, session)?;
        close_gui::export::render(&bundle, format)
    }

    /// The local token ledger rows the app and `close usage` show.
    pub fn usage_summary(&self, days: u32) -> Result<serde_json::Value> {
        self.db.usage_summary(days)
    }
}

/// Turn stored rows into the history the agent continues from.
///
/// `role = "system"` rows are the app's compaction summaries, not conversation:
/// they are folded into the system prompt instead of appearing as a turn the
/// model then answers out of nowhere. `tool` rows are skipped — the tool
/// results belong to a turn that already finished, and replaying them without
/// their calls would be rejected by the wire.
pub fn resume_history(
    rows: &[MessageRow],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for r in rows {
        match r.role.as_str() {
            // v4.3.1: reasoning-only assistant rows (empty content + reasoning)
            // are display segments, not chat turns; keep them out of history.
            "user" => out.push((r.role.clone(), r.content.clone())),
            "assistant" if !r.content.trim().is_empty() => {
                out.push((r.role.clone(), r.content.clone()))
            }
            _ => {}
        }
    }
    out
}

/// Compaction summaries found in the same rows, in order.
pub fn summaries(rows: &[MessageRow]) -> Vec<String> {
    rows.iter()
        .filter(|r| r.role == "system")
        .map(|r| r.content.clone())
        .filter(|c| !c.trim().is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_survives_a_reopen_and_keeps_its_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let s = Store::open_at(&path).unwrap();
            let id = s.create("first").unwrap();
            s.append(&id, "user", "hello").unwrap();
            s.append(&id, "assistant", "hi there").unwrap();
        }
        let s = Store::open_at(&path).unwrap();
        let all = s.list();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "first");
        let rows = s.messages(&all[0].id);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[1].content, "hi there");
    }

    fn row(role: &str, content: &str) -> MessageRow {
        // Built through serde on purpose: `MessageRow` grows fields as the app
        // does (`attachments`, `reasoning`), and a struct literal here would
        // break on every such change for no benefit to this test.
        serde_json::from_value(serde_json::json!({
            "id": 0,
            "session_id": "s",
            "role": role,
            "content": content,
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .expect("a row")
    }

    #[test]
    fn resume_keeps_user_and_assistant_and_skips_tool_rows() {
        let rows = vec![row("user", "do it"), row("tool", "ok"), row("assistant", "done")];
        assert_eq!(
            resume_history(&rows),
            vec![
                ("user".to_string(), "do it".to_string()),
                ("assistant".to_string(), "done".to_string()),
            ]
        );
    }

    #[test]
    fn a_compaction_summary_is_reported_separately() {
        let rows = vec![row("system", "earlier: we shipped 1.1.11"), row("user", "continue")];
        assert_eq!(summaries(&rows), vec!["earlier: we shipped 1.1.11".to_string()]);
        assert_eq!(resume_history(&rows).len(), 1, "the summary is not a turn");
    }

    #[test]
    fn the_title_is_cut_by_characters_not_bytes() {
        let long = "\u{628a} squircle \u{7684}\u{6eda}\u{52a8}\u{6761}\u{5bbd}\u{5ea6}\u{7edf}\u{4e00}\u{4e00}\u{4e0b}\u{7136}\u{540e}\u{91cd}\u{65b0}\u{6253}\u{5305}\u{56db}\u{4ef6}\u{5957}\u{ff0c}\u{518d}\u{987a}\u{624b}\u{628a}\u{6587}\u{6863}\u{6574}\u{7406}\u{4e00}\u{4e0b}";
        let t = title_for(long);
        assert!(t.chars().count() <= 31, "got {t:?}");
        assert!(t.ends_with('…'));
        // A pure-ASCII message keeps its own words, first line only.
        assert_eq!(title_for("fix the parser\nsecond line"), "fix the parser");
    }
}

#[cfg(test)]
mod v431_reasoning_rows {
    use super::*;

    #[test]
    fn resume_history_skips_reasoning_only_assistant_rows() {
        let mk = |role: &str, content: &str, reasoning: Option<&str>| -> MessageRow {
            let mut v = serde_json::json!({
                "id": 0, "session_id": "s", "role": role, "content": content,
                "created_at": "2026-01-01T00:00:00Z"
            });
            if let Some(r) = reasoning {
                v["reasoning"] = serde_json::json!(r);
            }
            serde_json::from_value(v).unwrap()
        };
        let rows = vec![
            mk("user", "do it", None),
            mk("assistant", "", Some("step one")),
            mk("tool", "run_shell ok", None),
            mk("assistant", "done", Some("step two")),
        ];
        assert_eq!(
            resume_history(&rows),
            vec![
                ("user".to_string(), "do it".to_string()),
                ("assistant".to_string(), "done".to_string()),
            ],
            "reasoning-only rows are display segments, not chat turns"
        );
    }
}

// ---------------------------------------------------------------------------
// v5.3.1: Cruise chain persistence (state, counters, last note).
//
// The session on/off flag lives on the shared sessions table and the chain
// record lives in the same close.db cruise_chains table the desktop app
// writes. One conversation therefore has ONE paused/running record, counters
// and reason no matter which front end opened it last. There is no second
// JSON store under the data root.
// ---------------------------------------------------------------------------

use close_core::cruise::{CruiseChainRecord, CruiseChainState, CruiseGuard, CruiseStopReason};
use close_gui::db::CruiseChainRow;

/// Convert a persisted row into the core chain record.
///
/// GUI-only environment codes (worker_unavailable, busy, turned_off) are not
/// core stop reasons: the state and counters still travel, the code falls back
/// to None while the English note is preserved.
fn cruise_record_from_row(row: CruiseChainRow) -> CruiseChainRecord {
    let state = match row.state.as_str() {
        "running" => CruiseChainState::Running,
        "paused" => CruiseChainState::Paused,
        _ => CruiseChainState::Idle,
    };
    let stop_reason = row.stop_code.as_deref().and_then(|code| {
        serde_json::from_value::<CruiseStopReason>(serde_json::Value::String(code.to_string())).ok()
    });
    CruiseChainRecord {
        state,
        stop_reason,
        guard: CruiseGuard {
            continuations: row.round,
            stalls: row.stalls,
            tokens_used: row.tokens_used,
            elapsed_ms: row.elapsed_ms,
        },
        note: row.stop_message.unwrap_or_default(),
    }
}

/// Convert the core chain record into the persisted row.
fn cruise_row_from_record(record: &CruiseChainRecord) -> CruiseChainRow {
    CruiseChainRow {
        state: record.state.as_wire().to_string(),
        stop_code: record.stop_reason.map(|r| r.as_wire().to_string()),
        stop_message: if record.note.trim().is_empty() {
            None
        } else {
            Some(record.note.clone())
        },
        round: record.guard.continuations,
        stalls: record.guard.stalls,
        tokens_used: record.guard.tokens_used,
        elapsed_ms: record.guard.elapsed_ms,
    }
}

/// Load the persisted chain record for a conversation, if any. Opens the
/// shared database for callers that do not hold a Store (the worker).
pub fn load_cruise_chain(session_id: &str) -> Option<CruiseChainRecord> {
    if session_id.is_empty() {
        return None;
    }
    let db = Db::open().ok()?;
    db.cruise_chain(session_id).ok().flatten().map(cruise_record_from_row)
}

/// Persist the chain record for a conversation into the shared database.
pub fn save_cruise_chain(session_id: &str, record: &CruiseChainRecord) -> Result<()> {
    if session_id.is_empty() {
        return Ok(());
    }
    let db = Db::open()?;
    db.set_cruise_chain(session_id, &cruise_row_from_record(record))?;
    Ok(())
}

/// Remove the chain record for a conversation (Cruise switched off).
pub fn clear_cruise_chain(session_id: &str) -> Result<()> {
    if session_id.is_empty() {
        return Ok(());
    }
    let db = Db::open()?;
    db.clear_cruise_chain(session_id)?;
    Ok(())
}

#[cfg(test)]
mod v531_cruise_store_tests {
    use super::*;
    use close_core::cruise::{CruiseChainRecord, CruiseChainState, CruiseStopReason};

    #[test]
    fn a_chain_record_round_trips_through_the_store() {
        let _lock = crate::tui::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "close-tui-cruise-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("CLOSE_CODE_DATA_DIR");
        std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
        let session = "session/with spaces";
        assert!(load_cruise_chain(session).is_none(), "nothing stored yet");
        let mut rec = CruiseChainRecord::default();
        rec.state = CruiseChainState::Paused;
        rec.stop_reason = Some(CruiseStopReason::AwaitingUser);
        rec.guard.continuations = 3;
        rec.guard.tokens_used = 4242;
        rec.guard.elapsed_ms = 9000;
        rec.note = "Cruise paused: the model ended its turn and is waiting for you.".into();
        save_cruise_chain(session, &rec).expect("save");
        assert_eq!(load_cruise_chain(session), Some(rec.clone()));
        // The record lives in the shared SQLite table the desktop app reads.
        let db = Db::open().expect("shared db");
        let row = db
            .cruise_chain(session)
            .expect("query row")
            .expect("row in cruise_chains");
        assert_eq!(row.state, "paused");
        assert_eq!(row.stop_code.as_deref(), Some("awaiting_user"));
        assert_eq!(row.round, 3);
        assert_eq!(row.tokens_used, 4242);
        assert_eq!(row.elapsed_ms, 9000);
        // A row written by the desktop runtime (GUI stop codes included) is
        // read back as the same chain with its counters and reason.
        let gui_row = CruiseChainRow {
            state: "paused".into(),
            stop_code: Some("no_progress".into()),
            stop_message: Some("Cruise paused: no progress for 3 consecutive rounds.".into()),
            round: 2,
            stalls: 3,
            tokens_used: 77,
            elapsed_ms: 500,
        };
        db.set_cruise_chain(session, &gui_row).expect("seed gui row");
        let back = load_cruise_chain(session).expect("gui row loads");
        assert_eq!(back.state, CruiseChainState::Paused);
        assert_eq!(back.stop_reason, Some(CruiseStopReason::NoProgress));
        assert_eq!(back.guard.continuations, 2);
        assert_eq!(back.guard.stalls, 3);
        assert_eq!(back.guard.tokens_used, 77);
        assert_eq!(back.guard.elapsed_ms, 500);
        assert!(back.note.contains("no progress"));
        // The GUI environment codes stay readable as a paused chain note.
        let env_row = CruiseChainRow {
            state: "paused".into(),
            stop_code: Some("busy".into()),
            stop_message: Some("Cruise paused: the conversation was busy. Resume to continue.".into()),
            ..CruiseChainRow::default()
        };
        db.set_cruise_chain(session, &env_row).expect("seed env row");
        let env = load_cruise_chain(session).expect("env row loads");
        assert_eq!(env.state, CruiseChainState::Paused);
        assert_eq!(env.stop_reason, None, "environment code is not a core reason");
        assert!(env.note.contains("busy"));
        // Restore the core record for the clear check below.
        save_cruise_chain(session, &rec).expect("save again");
        // A second conversation keeps its own record.
        assert!(load_cruise_chain("other").is_none());
        clear_cruise_chain(session).expect("clear");
        assert!(load_cruise_chain(session).is_none());
        clear_cruise_chain(session).expect("clear is idempotent");
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

