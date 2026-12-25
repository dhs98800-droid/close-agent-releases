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

    pub fn rename(&self, session_id: &str, title: &str) -> Result<()> {
        let ts = chrono::Utc::now().to_rfc3339();
        self.db.rename_session(session_id, title, &ts)
    }

    pub fn delete(&self, session_id: &str) -> Result<()> {
        self.db.delete_session(session_id)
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
        let long = "把 squircle 的滚动条宽度统一一下然后重新打包四件套，再顺手把文档整理一下";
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

