//! T1-5: structured, offline-replayable session export.
//!
//! `close export --format json|md --session <id>` serialises everything needed
//! to reconstruct or replay a session with **no external service**:
//! session metadata, every message (incl. tool-call JSON), session-scoped
//! attachment references, journal references (task dirs mentioning the session),
//! and the FTS5 retrieval rows.

use serde::{Deserialize, Serialize};

use crate::db::Db;

/// Export wire-format identifier (bump on breaking changes).
pub const EXPORT_SCHEMA: &str = "close.session-export/1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub mode: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub gist: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExportMessage {
    pub id: i64,
    #[serde(default)]
    pub seq: i64,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<serde_json::Value>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileRef {
    pub name: String,
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JournalRef {
    pub task_id: String,
    pub dir: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FtsRef {
    pub role: String,
    pub ts: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExportBundle {
    pub schema: String,
    pub session: SessionMeta,
    pub messages: Vec<ExportMessage>,
    pub attachments: Vec<FileRef>,
    pub journal_refs: Vec<JournalRef>,
    pub fts5: Vec<FtsRef>,
}

/// A session id that is safe to join onto a directory: one normal path
/// component, no separators/parent refs/NUL.
pub(crate) fn is_safe_session_component(session: &str) -> bool {
    if session.is_empty() || session.contains('\0') {
        return false;
    }
    if session.contains('/') || session.contains('\\') {
        return false;
    }
    if session == "." || session == ".." {
        return false;
    }
    let mut comps = std::path::Path::new(session).components();
    matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
}

/// The longest run of backticks in the text (v3.0.6, I-48).
fn longest_backtick_run(s: &str) -> usize {
    let mut best = 0usize;
    let mut run = 0usize;
    for c in s.chars() {
        if c == '\u{0060}' {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// Build the export bundle for one session. Errors if the session is unknown.
pub fn export_session(db: &Db, session: &str) -> anyhow::Result<ExportBundle> {
    // v3.1.2 (audit P2 #27): the user-supplied session id becomes a path
    // component below. Only a single normal component may touch the
    // attachments directory — no separators, no "..", no rooted path.
    anyhow::ensure!(
        is_safe_session_component(session),
        "invalid session id: {session:?}"
    );
    // v3.0.6 (I-48): list_sessions() excludes ARCHIVED conversations, so
    // exporting one answered "session not found" — which reads as "it is gone",
    // not "it is archived". An archived conversation is exactly the kind a user
    // exports.
    let row = db
        .list_sessions_including_archived()?
        .into_iter()
        .find(|s| s.id == session)
        .ok_or_else(|| anyhow::anyhow!("session '{session}' not found"))?;

    let messages: Vec<ExportMessage> = db
        .list_messages(session)?
        .into_iter()
        .map(|m| ExportMessage {
            id: m.id,
            seq: m.seq,
            role: m.role,
            content: m.content,
            tool_calls: m.tool_calls,
            created_at: m.created_at,
        })
        .collect();

    let attachments = list_files(&close_core::journal::attachments_dir().join(session));
    let journal_refs = journal_refs_for(session);
    let fts5 = db
        .fts_rows(session)?
        .into_iter()
        .map(|h| FtsRef {
            role: h.role,
            ts: h.ts,
            content: h.snippet,
        })
        .collect();

    // v3.1.2 (audit P2 #27): the model/profile is recorded PER SESSION in the
    // usage ledger (what actually ran). The global active profile at export
    // time is NOT this conversation's model: labelling a historical export with
    // today's active profile misstated what produced it. No record → "unknown".
    let exported_profile = db
        .session_recorded_profile(&row.id)?
        .unwrap_or_else(|| "unknown".to_string());
    let session_meta = SessionMeta {
        id: row.id,
        title: row.title,
        category: row.category,
        profile: exported_profile,
        // DB errors are failures, not "do"/"" defaults.
        mode: db.session_mode(session)?,
        created_at: row.created_at,
        updated_at: row.updated_at,
        gist: db.get_gist(session)?,
    };

    Ok(ExportBundle {
        schema: EXPORT_SCHEMA.to_string(),
        session: session_meta,
        messages,
        attachments,
        journal_refs,
        fts5,
    })
}

/// Render the bundle as `json` (pretty) or `md`.
pub fn render(bundle: &ExportBundle, format: &str) -> anyhow::Result<String> {
    match format {
        "json" => Ok(serde_json::to_string_pretty(bundle)?),
        "md" => Ok(render_md(bundle)),
        other => anyhow::bail!("unsupported format '{other}' (expected json|md)"),
    }
}

fn list_files(dir: &std::path::Path) -> Vec<FileRef> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(md) = e.metadata() {
                if md.is_file() {
                    out.push(FileRef {
                        name: e.file_name().to_string_lossy().to_string(),
                        path: e.path().to_string_lossy().to_string(),
                        size: md.len(),
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Journal task dirs whose files mention this session id (the journal records
/// the session/task linkage in its manifest).
fn journal_refs_for(session: &str) -> Vec<JournalRef> {
    let root = close_core::journal::data_root().join("close_journal");
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            let dir = e.path();
            if !dir.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            let mut mentions = false;
            if let Ok(files_rd) = std::fs::read_dir(&dir) {
                for f in files_rd.flatten() {
                    let p = f.path();
                    if p.is_file() {
                        files.push(f.file_name().to_string_lossy().to_string());
                        if let Ok(text) = std::fs::read_to_string(&p) {
                            if text.contains(session) {
                                mentions = true;
                            }
                        }
                    }
                }
            }
            if mentions {
                files.sort();
                out.push(JournalRef {
                    task_id: e.file_name().to_string_lossy().to_string(),
                    dir: dir.to_string_lossy().to_string(),
                    files,
                });
            }
        }
    }
    out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    out
}

fn render_md(b: &ExportBundle) -> String {
    let mut s = String::new();
    s.push_str(&format!("# Session export — {}\n\n", b.session.title));
    s.push_str(&format!("- schema: {}\n", b.schema));
    s.push_str(&format!("- id: {}\n", b.session.id));
    s.push_str(&format!("- category: {}\n", b.session.category));
    s.push_str(&format!("- profile: {}\n", b.session.profile));
    s.push_str(&format!("- mode: {}\n", b.session.mode));
    s.push_str(&format!("- created: {}\n", b.session.created_at));
    s.push_str(&format!("- updated: {}\n", b.session.updated_at));
    if !b.session.gist.is_empty() {
        s.push_str(&format!("- gist: {}\n", b.session.gist));
    }
    s.push_str("\n## Messages\n\n");
    for m in &b.messages {
        s.push_str(&format!("### #{} {} ({})\n\n", m.seq, m.role, m.created_at));
        // v3.0.6 (I-48): the fence must be longer than any backtick run in the
        // body. A message that discusses Markdown (very many of them do)
        // contains a triple-backtick of its own, which closed the fence early and
        // turned the rest of the export into prose.
        let fence = "`".repeat(longest_backtick_run(&m.content).max(2) + 1);
        s.push_str(&format!("{fence}\n{}\n{fence}\n\n", m.content));
        if let Some(tc) = &m.tool_calls {
            s.push_str(&format!("tool_calls: `{}`\n\n", tc));
        }
    }
    s.push_str("## Attachments\n\n");
    for a in &b.attachments {
        s.push_str(&format!("- {} ({} bytes) — {}\n", a.name, a.size, a.path));
    }
    s.push_str("\n## Journal references\n\n");
    for j in &b.journal_refs {
        s.push_str(&format!("- {} — {} [{}]\n", j.task_id, j.dir, j.files.join(", ")));
    }
    s.push_str("\n## FTS5 rows\n\n");
    for f in &b.fts5 {
        s.push_str(&format!("- [{}] {}: {}\n", f.role, f.ts, f.content));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db(tag: &str) -> Db {
        let dir = std::env::temp_dir().join(format!("close_export_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join("close.db"));
        Db::open_at(&dir.join("close.db")).unwrap()
    }

    #[test]
    fn export_round_trip_is_stable_and_complete() {
        let db = tmp_db("rt");
        db.create_session("s1", "My plan", "2026-01-01T00:00:00Z").unwrap();
        db.add_message("s1", "user", "hello world", None, "2026-01-01T00:00:01Z").unwrap();
        let tcs = serde_json::json!([{ "name": "read_file", "status": "ok", "output_truncated": "args={} | 3ms" }]);
        db.add_message("s1", "assistant", "hi there", Some(&tcs), "2026-01-01T00:00:02Z").unwrap();

        let b = export_session(&db, "s1").unwrap();
        assert_eq!(b.schema, EXPORT_SCHEMA);
        assert_eq!(b.messages.len(), 2, "both messages exported");
        assert_eq!(b.messages[1].role, "assistant");
        assert!(b.messages[1].tool_calls.is_some(), "tool calls exported");
        assert!(!b.fts5.is_empty(), "FTS5 rows exported");

        // JSON round-trip: parse back and re-serialize must be identical.
        let js = render(&b, "json").unwrap();
        let b2: ExportBundle = serde_json::from_str(&js).unwrap();
        assert_eq!(b, b2, "json round-trip is lossless");

        // md renders the payload.
        let md = render(&b, "md").unwrap();
        assert!(md.contains("hello world") && md.contains("assistant") && md.contains("read_file"));
    }

    #[test]
    fn unknown_session_errors() {
        let db = tmp_db("missing");
        assert!(export_session(&db, "nope").is_err());
    }

    #[test]
    fn bad_format_errors() {
        let db = tmp_db("fmt");
        db.create_session("s", "t", "2026-01-01T00:00:00Z").unwrap();
        let b = export_session(&db, "s").unwrap();
        assert!(render(&b, "yaml").is_err());
    }
}
