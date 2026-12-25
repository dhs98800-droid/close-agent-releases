//! Task ledger — the cross-conversation view of "what is running right now".
//!
//! Every conversation runs turns. The ledger is an append-only JSONL file that
//! records one line per task transition, so a DIFFERENT conversation (or the
//! CLI, or an agent through the view_task tool) can see:
//!
//!   - which tasks are running and for how many steps,
//!   - what each one is doing (last assistant text, tool count),
//!   - where it is (cwd), on which model, in which session.
//!
//! Why a file and not a SQLite table: the session database belongs to the GUI
//! and already has a migration story; the ledger is read by the CLI and by tools
//! that must work with the app closed. An append-only file with last-wins
//! semantics is enough for a live board, and it cannot corrupt the transcript.
//!
//! The file is compacted (deduped, last 200 tasks kept) whenever it grows past
//! LEDGER_COMPACT_BYTES, so it cannot grow without bound.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Compact after this many bytes.
pub const LEDGER_COMPACT_BYTES: u64 = 1_048_576;
/// Tasks kept after a compaction.
pub const LEDGER_KEEP: usize = 200;

/// One task, as seen from outside its conversation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskRecord {
    pub id: String,
    pub session_id: String,
    pub title: String,
    /// running | done | failed | cancelled | idle
    pub status: String,
    pub cwd: String,
    pub model: String,
    pub provider: String,
    pub started_at: u64,
    pub updated_at: u64,
    pub steps: usize,
    pub tool_calls: usize,
    /// Tail of the last assistant text, already truncated by the writer.
    pub summary: String,
    /// Last tool name, so the board can say what it is doing.
    pub last_tool: String,
}

impl TaskRecord {
    /// A one-line board row. Deliberately stable text: the CLI and the tool both
    /// print this, so a reviewer compares the same sentence.
    pub fn row(&self, now_ms: u64) -> String {
        let age = now_ms.saturating_sub(self.updated_at) / 1000;
        let running = self.status == "running";
        format!(
            "{dot} {id} · {status} · {title} · {model} · {steps} steps · {tools} tools · {age}s ago{cwd}",
            dot = if running { "●" } else { "○" },
            id = short_id(&self.id),
            status = if self.status.is_empty() { "unknown" } else { &self.status },
            title = one_line(&self.title, 70),
            model = if self.model.is_empty() { "-" } else { &self.model },
            steps = self.steps,
            tools = self.tool_calls,
            age = age,
            cwd = if self.cwd.is_empty() {
                String::new()
            } else {
                format!(" · {}", one_line(&self.cwd, 60))
            }
        )
    }
}

fn short_id(id: &str) -> String {
    let s: String = id.chars().take(8).collect();
    if s.is_empty() { "-".to_string() } else { s }
}

fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}…")
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The ledger file.
pub struct TaskLedger {
    path: PathBuf,
}

impl TaskLedger {
    pub fn open(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// <data root>/tasks/ledger.jsonl (macOS/Linux: ~/.local/share/close;
    /// Windows: %LOCALAPPDATA%\Close). NOT the config root.
    pub fn default_ledger() -> Self {
        Self::open(crate::paths::data_root().join("tasks").join("ledger.jsonl"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one transition. Best-effort by design: a full disk must not fail a
    /// turn, but the error is returned so the caller can log it.
    pub fn record(&self, rec: &TaskRecord) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_string(rec).unwrap_or_else(|_| "{}".to_string());
        line.push('\n');
        {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            // ONE write per record. Two write_all calls (json, then newline)
            // let a concurrent appender land between them, producing a line that
            // parses as neither record and is dropped by read_all.
            f.write_all(line.as_bytes())?;
        }
        if std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0) > LEDGER_COMPACT_BYTES {
            let _ = self.compact();
        }
        Ok(())
    }

    /// Every record, or the reason it could not be read.
    ///
    /// v3.0.6 (P1): a read FAILURE is not an empty ledger. `compact` rewrites the
    /// file from what it read, so treating "permission denied" or "is a
    /// directory" as "no tasks" made the next compaction replace the whole
    /// ledger with an empty file -- the one shape of this bug that loses data
    /// instead of merely showing nothing.
    fn read_all_result(&self) -> std::io::Result<Vec<TaskRecord>> {
        let raw = std::fs::read_to_string(&self.path)?;
        Ok(Self::parse(&raw))
    }

    /// The read-only views: an unreadable ledger shows nothing, and says so in
    /// the log. They cannot lose anything because they never write.
    fn read_all(&self) -> Vec<TaskRecord> {
        match self.read_all_result() {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!(path = %self.path.display(), error = %e, "task ledger: unreadable, showing no tasks");
                Vec::new()
            }
        }
    }

    fn parse(raw: &str) -> Vec<TaskRecord> {
        let mut by_id: HashMap<String, TaskRecord> = HashMap::new();
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<TaskRecord>(line) {
                if !rec.id.is_empty() {
                    by_id.insert(rec.id.clone(), rec);
                }
            }
        }
        let mut out: Vec<TaskRecord> = by_id.into_values().collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        out
    }

    /// Newest first.
    pub fn list(&self, limit: usize) -> Vec<TaskRecord> {
        let mut all = self.read_all();
        all.truncate(limit.max(1));
        all
    }

    /// Exact id, else a UNIQUE prefix. An ambiguous prefix returns None: the
    /// tool schema says "unique prefix", and silently picking the newest match
    /// would show one task while the user asked about another.
    pub fn get(&self, id: &str) -> Option<TaskRecord> {
        let want = id.trim();
        if want.is_empty() {
            return None;
        }
        let all = self.read_all();
        if let Some(exact) = all.iter().find(|r| r.id == want) {
            return Some(exact.clone());
        }
        let mut matches = all.into_iter().filter(|r| r.id.starts_with(want));
        let first = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(first)
    }

    /// True when the prefix matches more than one task (for a precise CLI error).
    pub fn is_ambiguous(&self, id: &str) -> bool {
        let want = id.trim();
        if want.is_empty() {
            return false;
        }
        let all = self.read_all();
        if all.iter().any(|r| r.id == want) {
            return false;
        }
        all.iter().filter(|r| r.id.starts_with(want)).count() > 1
    }

    /// Tasks a human would call "in flight".
    pub fn active(&self) -> Vec<TaskRecord> {
        self.read_all()
            .into_iter()
            .filter(|r| r.status == "running")
            .collect()
    }

    /// Rewrite the file with one line per task, newest LEDGER_KEEP kept.
    pub fn compact(&self) -> std::io::Result<()> {
        let before_len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        // A ledger that exists but cannot be read is NOT an empty ledger:
        // rewriting it from nothing would destroy every record.
        let mut all = self.read_all_result()?;
        all.truncate(LEDGER_KEEP);
        all.reverse(); // oldest first
        // Unique tmp: two conversations can finish a turn in the same
        // millisecond, and pid+ms is NOT unique enough for that (v3.0.6, P1).
        // The name now carries a per-process counter and is claimed with
        // create_new, so a collision is a retry instead of a truncated file that
        // the other writer's rename then publishes.
        let (tmp, mut f) = self.claim_tmp()?;
        {
            f.flush()?;
            for r in &all {
                let line = serde_json::to_string(r).unwrap_or_else(|_| "{}".to_string());
                writeln!(f, "{line}")?;
            }
        }
        // A concurrent append between the read above and this rename would be
        // lost (it went to the old inode). Detect it and keep the append: the
        // ledger is append-only, so the file growing is not a reason to compact
        // twice in a row.
        let after_len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if after_len != before_len {
            let _ = std::fs::remove_file(&tmp);
            return Ok(());
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Claim a uniquely named temporary file next to the ledger.
    ///
    /// v3.0.6 (P1): the name used to be `jsonl.<pid>.<ms>.tmp`. Two
    /// conversations can compact inside the same millisecond of the same
    /// process, and then `File::create` truncates the other writer's temp file:
    /// whichever rename runs second publishes a TRUNCATED ledger. The name now
    /// carries a counting suffix and the file is claimed with `create_new`, so a
    /// collision is a retry, never a shared file.
    fn claim_tmp(&self) -> std::io::Result<(PathBuf, std::fs::File)> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        for _ in 0..1_000u32 {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("jsonl.{}.{}.{}.tmp", std::process::id(), now_ms(), n);
            let tmp = self.path.with_extension(name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
            {
                Ok(file) => return Ok((tmp, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "no free temporary name for the ledger",
        ))
    }
}

/// Render the board the CLI and the tool share.
pub fn render_board(records: &[TaskRecord], now: u64) -> String {
    if records.is_empty() {
        return "no tasks recorded yet. A task appears here when a conversation starts a turn.".to_string();
    }
    let mut out = String::new();
    for r in records {
        out.push_str(&r.row(now));
        out.push('\n');
        if !r.summary.trim().is_empty() {
            out.push_str(&format!("    {}\n", one_line(&r.summary, 160)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        std::env::temp_dir().join(format!(
            "close_ledger_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ))
    }

    fn rec(id: &str, status: &str, at: u64) -> TaskRecord {
        TaskRecord {
            id: id.into(),
            session_id: "s1".into(),
            title: format!("task {id}"),
            status: status.into(),
            cwd: "/tmp/project".into(),
            model: "MiniMax-M4".into(),
            provider: "minimax".into(),
            started_at: at,
            updated_at: at,
            steps: 3,
            tool_calls: 4,
            summary: "working".into(),
            last_tool: "read_file".into(),
        }
    }

    #[test]
    fn last_write_wins_per_task() {
        let path = tmp();
        let l = TaskLedger::open(&path);
        l.record(&rec("aaa", "running", 10)).unwrap();
        l.record(&rec("bbb", "running", 11)).unwrap();
        let mut done = rec("aaa", "done", 12);
        done.steps = 9;
        l.record(&done).unwrap();
        let all = l.list(10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "aaa", "newest first");
        assert_eq!(all[0].status, "done");
        assert_eq!(all[0].steps, 9);
        assert_eq!(l.active().len(), 1);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn ambiguous_prefix_is_refused_instead_of_picking_one() {
        let path = tmp();
        let l = TaskLedger::open(&path);
        l.record(&rec("abc111", "running", 1)).unwrap();
        l.record(&rec("abc222", "running", 2)).unwrap();
        assert!(l.get("abc").is_none(), "an ambiguous prefix must not resolve");
        assert!(l.is_ambiguous("abc"));
        assert!(l.get("abc111").is_some(), "an exact id still wins");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn corrupt_lines_are_ignored_and_get_matches_prefix() {
        let path = tmp();
        std::fs::write(&path, "not json\n").unwrap();
        let l = TaskLedger::open(&path);
        l.record(&rec("deadbeef-1", "running", 5)).unwrap();
        assert_eq!(l.list(5).len(), 1, "corrupt line must not break the read");
        assert!(l.get("deadbeef").is_some());
        assert!(l.get("nope").is_none());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn compact_dedupes_and_keeps_newest() {
        let path = tmp();
        let l = TaskLedger::open(&path);
        for i in 0..5 {
            l.record(&rec("same", "running", i)).unwrap();
        }
        l.record(&rec("other", "done", 99)).unwrap();
        l.compact().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2, "one line per task after compaction");
        assert!(l.get("same").is_some());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn board_renders_and_explains_an_empty_ledger() {
        let empty = render_board(&[], 0);
        assert!(empty.contains("no tasks"));
        let board = render_board(&[rec("id1", "running", 0)], 1500);
        assert!(board.contains("● id1"));
        assert!(board.contains("running"));
        assert!(board.contains("1s ago"));
    }

    // ---- v3.0.6 P1: a read failure is not an empty ledger ------------------

    /// The data-losing shape: the ledger exists but cannot be READ. `compact`
    /// used to take that as "no tasks", write an empty temp file and rename it
    /// over the real ledger.
    #[test]
    fn compact_refuses_when_the_ledger_cannot_be_read() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ledger.jsonl");
        // A directory where the ledger should be: read_to_string fails with
        // "Is a directory", and nothing about it is empty.
        std::fs::create_dir(&path).unwrap();
        let l = TaskLedger::open(&path);
        let err = l.compact().expect_err("an unreadable ledger must not compact");
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::IsADirectory | std::io::ErrorKind::Other | std::io::ErrorKind::PermissionDenied
            ),
            "unexpected error kind: {err:?}"
        );
        assert!(path.is_dir(), "the unreadable ledger must be left alone");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The read-only views still degrade to "nothing to show", but they log: a
    /// board that silently shows no tasks is a bug report, not data loss.
    #[test]
    fn an_unreadable_ledger_lists_nothing_instead_of_panicking() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ledger.jsonl");
        std::fs::create_dir(&path).unwrap();
        let l = TaskLedger::open(&path);
        assert!(l.list(10).is_empty());
        assert!(l.active().is_empty());
        assert!(l.get("anything").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Two compactions in the same millisecond must not share a temp file.
    #[test]
    fn temporary_names_never_collide() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let l = TaskLedger::open(dir.join("ledger.jsonl"));
        let (a, fa) = l.claim_tmp().expect("first claim");
        let (b, fb) = l.claim_tmp().expect("second claim");
        assert_ne!(a, b, "two writers must never be handed the same temp path");
        drop(fa);
        drop(fb);
        std::fs::remove_dir_all(&dir).ok();
    }
}
