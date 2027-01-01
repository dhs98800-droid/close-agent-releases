//! v3.0 R9-H3-2: the data directory has a budget, and going over it is CLEANED.
//!
//! ## The defect this closes
//!
//! Nothing bounded the data directory. Every turn wrote a journal snapshot,
//! every pasted or generated picture stayed forever, sub-agent history grew a
//! line per worker, and the only ceiling anywhere was the 8 MB log rotation.
//! A user who never looks at ~/.local/share/close discovers the problem as a
//! write failure in the middle of a turn.
//!
//! ## What is counted
//!
//! One number, because the question is "how much of my disk does Close use":
//!
//! | part | grows when | kept by |
//! |---|---|---|
//! | close_journal/ | every turn that changes a file | age, then capacity |
//! | attachments/ | every pasted / generated picture | age, then capacity |
//! | logs/ | every run | rotation (8 MB, one generation) |
//! | subagents.jsonl | every finished sub-agent | 200-line cap in spawn_agent |
//! | canvas.json / sidechat.json | every placed card | 256 KB write cap |
//! | close.db.corrupt-*.db / backups/ | every recovered database | count |
//!
//! ## What is deleted, and in what order
//!
//! Age first (a 20-day-old undo snapshot is worth nothing), then, if the total
//! is still over the ceiling, capacity — and always in this order:
//!
//! 1. the OLDEST journal task directories,
//! 2. then the OLDEST attachments,
//! 3. then the OLDEST backups.
//!
//! That order is the value judgement, stated once: an undo snapshot is the most
//! disposable thing here (the code is still on disk; only "roll back this one
//! turn" is lost), a picture is next (the user can paste it again), and a
//! database backup is deleted last because it is the only record of a corrupt
//! database.
//!
//! Never touched: close.db, the live close-app.log, runtime.json, canvas.json,
//! sidechat.json. Deleting any of those is data loss, not housekeeping.
//!
//! ## The report
//!
//! One line in the log and one event in the window, both saying HOW MUCH and
//! WHAT. A silent cleanup is indistinguishable from data loss.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// What one cleanup may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Total bytes allowed across everything in the table above. 0 = no limit.
    pub total_bytes: u64,
    /// Undo journal older than this is deleted regardless of the ceiling.
    pub journal_keep_days: u64,
    /// Attachments older than this are deleted regardless of the ceiling.
    pub attachments_keep_days: u64,
    /// Database backups to keep, newest first.
    pub backups_keep: usize,
}

impl Limits {
    /// From the user's [storage] table.
    pub fn from_config(c: &close_core::config::StorageConfig) -> Self {
        Self {
            total_bytes: c.total_limit_mb.saturating_mul(1024 * 1024),
            journal_keep_days: c.journal_keep_days,
            attachments_keep_days: c.attachments_keep_days,
            backups_keep: c.backups_keep,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::from_config(&close_core::config::StorageConfig::default())
    }
}

/// One deleted item, kept so the report can name what went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    /// journal | attachments | backups
    pub kind: &'static str,
    /// Path relative to the data root, so a log line stays readable.
    pub path: String,
    pub bytes: u64,
}

/// What one cleanup did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub limit: u64,
    pub before: u64,
    pub after: u64,
    pub deleted: Vec<Deleted>,
}

impl Report {
    /// Bytes reclaimed.
    pub fn freed(&self) -> u64 {
        self.before.saturating_sub(self.after)
    }

    /// Whether anything was deleted.
    pub fn is_empty(&self) -> bool {
        self.deleted.is_empty()
    }

    /// The human sentence that goes to the log AND to the window.
    ///
    /// It always states the numbers (before, after, ceiling) and, when items
    /// went, how many of each kind — the three facts that turn "the app deleted
    /// something" into an answerable question.
    pub fn summary(&self) -> String {
        if self.deleted.is_empty() {
            return format!(
                "Data directory {} (limit {}), nothing to clean up this time.",
                human_bytes(self.before),
                human_bytes(self.limit)
            );
        }
        let mut parts = Vec::new();
        for kind in ["journal", "attachments", "backups"] {
            let items: Vec<&Deleted> = self.deleted.iter().filter(|d| d.kind == kind).collect();
            if items.is_empty() {
                continue;
            }
            let bytes: u64 = items.iter().map(|d| d.bytes).sum();
            let label = match kind {
                "journal" => "undo snapshots",
                "attachments" => "attachments",
                _ => "database backups",
            };
            parts.push(format!("{label}: {} items ({})", items.len(), human_bytes(bytes)));
        }
        let oldest = self.deleted.first().map(|d| d.path.clone()).unwrap_or_default();
        format!(
            "Data directory cleanup: {} -> {} (limit {}), deleted {} items, {} total: {}; oldest deleted: {}.",
            human_bytes(self.before),
            human_bytes(self.after),
            human_bytes(self.limit),
            self.deleted.len(),
            human_bytes(self.freed()),
            parts.join(", "),
            oldest
        )
    }
}

/// 1536 -> "1.5 KB". Binary units, the ones a disk pane shows.
pub fn human_bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    let f = n as f64;
    if f < KB {
        format!("{n} B")
    } else if f < KB * KB {
        format!("{:.1} KB", f / KB)
    } else if f < KB * KB * KB {
        format!("{:.1} MB", f / (KB * KB))
    } else {
        format!("{:.2} GB", f / (KB * KB * KB))
    }
}

const JOURNAL_DIR: &str = "close_journal";
const ATTACHMENTS_DIR: &str = "attachments";
const LOGS_DIR: &str = "logs";
const SUBAGENT_FILE: &str = "subagents.jsonl";
const CANVAS_FILE: &str = "canvas.json";
const SIDECHAT_FILE: &str = "sidechat.json";
const BACKUPS_DIR: &str = "backups";
/// Background task output (v3.0.6, I-47): written by every proc job.
const BGJOBS_DIR: &str = "bgjobs";

/// Bytes of one file (0 when it cannot be read: a missing file is not an error
/// in a scan, and a permission error must not abort the cleanup).
fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Bytes of a directory tree, without following symlinks (a link is not a copy).
pub fn dir_bytes(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            total = total.saturating_add(dir_bytes(&entry.path()));
        } else if ft.is_file() {
            total = total.saturating_add(file_bytes(&entry.path()));
        }
    }
    total
}

/// Every accounted part, as (bytes, path). Used by measure and by the tests.
fn parts(root: &Path) -> Vec<(u64, PathBuf)> {
    vec![
        (dir_bytes(&root.join(JOURNAL_DIR)), root.join(JOURNAL_DIR)),
        (dir_bytes(&root.join(ATTACHMENTS_DIR)), root.join(ATTACHMENTS_DIR)),
        (dir_bytes(&root.join(LOGS_DIR)), root.join(LOGS_DIR)),
        (file_bytes(&root.join(SUBAGENT_FILE)), root.join(SUBAGENT_FILE)),
        (file_bytes(&root.join(CANVAS_FILE)), root.join(CANVAS_FILE)),
        (file_bytes(&root.join(SIDECHAT_FILE)), root.join(SIDECHAT_FILE)),
        (dir_bytes(&root.join(BACKUPS_DIR)), root.join(BACKUPS_DIR)),
        // v3.0.6 (I-47): every bg_start{kind:"proc"} writes its full output to
        // <data>/bgjobs/<id>.log. That directory was in neither the budget nor
        // any cleanup pass, so a long-running background command could fill the
        // disk while the storage panel reported a healthy total.
        (dir_bytes(&root.join(BGJOBS_DIR)), root.join(BGJOBS_DIR)),
        (backup_files_bytes(root), root.join("close.db.corrupt-*.db")),
    ]
}

/// Total bytes of the accounted parts.
pub fn measure(root: &Path) -> u64 {
    parts(root).iter().map(|(bytes, _)| *bytes).sum()
}


/// Damaged-database backups beside the database, oldest name first.
///
/// v3.1.2 (audit P2 #21): db.rs names a backup `close.db.corrupt-<stamp>.db`
/// and its WAL/SHM copies carry the same prefix with a `-wal`/`-shm` suffix.
/// Old databases produced the legacy `close.corrupt-<stamp>.db` spelling; both
/// are recognised so nothing accumulates uncounted/unpruned.
fn backup_files(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("close.db.corrupt-") {
                return true;
            }
            name.starts_with("close.corrupt-")
                && (name.ends_with(".db")
                    || name.ends_with(".db-wal")
                    || name.ends_with(".db-shm"))
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

fn backup_files_bytes(root: &Path) -> u64 {
    backup_files(root).iter().map(|p| file_bytes(p)).sum()
}

/// When the CONTENT of a path last changed.
///
/// For a file that is its mtime. For a task directory it is the NEWEST file
/// inside it, not the directory's own mtime: creating a directory stamps it
/// now, and a directory whose only content is three weeks old is three weeks
/// old — the directory's own stamp would make every task look fresh.
fn content_mtime(path: &Path) -> Option<SystemTime> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_dir() {
        return meta.modified().ok();
    }
    let mut newest = None;
    let Ok(entries) = std::fs::read_dir(path) else {
        return meta.modified().ok();
    };
    for entry in entries.flatten() {
        if let Some(t) = content_mtime(&entry.path()) {
            newest = Some(match newest {
                Some(current) if current > t => current,
                _ => t,
            });
        }
    }
    newest.or_else(|| meta.modified().ok())
}

/// Age of a path's content, zero when its mtime is unreadable (treated as brand
/// new, so an unreadable timestamp can never delete something).
fn age(path: &Path, now: SystemTime) -> Duration {
    match content_mtime(path) {
        Some(t) => now.duration_since(t).unwrap_or(Duration::ZERO),
        None => Duration::ZERO,
    }
}

/// Entries of a directory, oldest first.
fn entries_oldest_first(dir: &Path, now: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| (content_mtime(&e.path()).unwrap_or(now), e.path()))
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    items.into_iter().map(|(_, p)| p).collect()
}

fn remove_path(path: &Path) -> u64 {
    let bytes = if path.is_dir() { dir_bytes(path) } else { file_bytes(path) };
    let ok = if path.is_dir() {
        std::fs::remove_dir_all(path).is_ok()
    } else {
        std::fs::remove_file(path).is_ok()
    };
    if ok {
        bytes
    } else {
        0
    }
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

/// Enforce the budget, oldest-disposable-first.
///
/// now is a parameter so a test can age a fixture without sleeping.
pub fn enforce(root: &Path, limits: &Limits, now: SystemTime) -> Report {
    let before = measure(root);
    let mut report = Report {
        limit: limits.total_bytes,
        before,
        after: before,
        deleted: Vec::new(),
    };

    // ── 1. Age pass: disposable by definition once old enough ───────────────
    let journal_dir = root.join(JOURNAL_DIR);
    let journal_cutoff = Duration::from_secs(limits.journal_keep_days.saturating_mul(86_400));
    if limits.journal_keep_days > 0 {
        for entry in entries_oldest_first(&journal_dir, now) {
            if age(&entry, now) < journal_cutoff {
                break;
            }
            let bytes = remove_path(&entry);
            report.deleted.push(Deleted {
                kind: "journal",
                path: rel(root, &entry),
                bytes,
            });
        }
    }
    let attach_dir = root.join(ATTACHMENTS_DIR);
    let attach_cutoff = Duration::from_secs(limits.attachments_keep_days.saturating_mul(86_400));
    if limits.attachments_keep_days > 0 {
        for entry in entries_oldest_first(&attach_dir, now) {
            if age(&entry, now) < attach_cutoff {
                break;
            }
            let bytes = remove_path(&entry);
            report.deleted.push(Deleted {
                kind: "attachments",
                path: rel(root, &entry),
                bytes,
            });
        }
    }
    // Backups: keep the newest backups_keep across both spellings (the
    // directory and the corrupt-* files beside the database).
    let mut backups: Vec<PathBuf> = backup_files(root);
    backups.extend(entries_oldest_first(&root.join(BACKUPS_DIR), now));
    backups.sort_by_key(|p| content_mtime(p).unwrap_or(now));
    let keep_from = backups.len().saturating_sub(limits.backups_keep);
    for entry in backups.iter().take(keep_from) {
        let bytes = remove_path(entry);
        report.deleted.push(Deleted {
            kind: "backups",
            path: rel(root, entry),
            bytes,
        });
    }

    report.after = measure(root);

    // ── 2. Capacity pass: still over the ceiling ────────────────────────────
    if limits.total_bytes > 0 {
        if report.after > limits.total_bytes {
            for entry in entries_oldest_first(&journal_dir, now) {
                if report.after <= limits.total_bytes {
                    break;
                }
                let bytes = remove_path(&entry);
                if bytes == 0 {
                    continue;
                }
                report.deleted.push(Deleted {
                    kind: "journal",
                    path: rel(root, &entry),
                    bytes,
                });
                report.after = report.after.saturating_sub(bytes);
            }
        }
        if report.after > limits.total_bytes {
            for entry in entries_oldest_first(&attach_dir, now) {
                if report.after <= limits.total_bytes {
                    break;
                }
                let bytes = remove_path(&entry);
                if bytes == 0 {
                    continue;
                }
                report.deleted.push(Deleted {
                    kind: "attachments",
                    path: rel(root, &entry),
                    bytes,
                });
                report.after = report.after.saturating_sub(bytes);
            }
        }
        if report.after > limits.total_bytes {
            for entry in backup_files(root)
                .into_iter()
                .chain(entries_oldest_first(&root.join(BACKUPS_DIR), now))
            {
                if report.after <= limits.total_bytes {
                    break;
                }
                let bytes = remove_path(&entry);
                if bytes == 0 {
                    continue;
                }
                report.deleted.push(Deleted {
                    kind: "backups",
                    path: rel(root, &entry),
                    bytes,
                });
                report.after = report.after.saturating_sub(bytes);
            }
        }
    }

    // Re-measure once so "after" is the disk's answer, not our arithmetic — a
    // file we failed to delete must show up as the difference.
    report.after = measure(root);
    report.deleted.retain(|d| d.bytes > 0);
    report
}


/// Run the sweep for real: measure, enforce, then say what happened.
///
/// One info line and one Maintenance event, always — including when there was
/// nothing to do, because "the check ran and found nothing" is also an answer,
/// and a user who sees it once will not wonder whether it runs at all.
pub fn sweep_and_report(state: &std::sync::Arc<crate::state::ServerState>) {
    let root = close_core::paths::data_root();
    let cfg = close_core::config::Config::load_auto();
    let limits = Limits::from_config(&cfg.storage);
    let report = enforce(&root, &limits, SystemTime::now());
    let message = report.summary();
    if report.is_empty() {
        tracing::info!(
            root = %root.display(),
            total = report.before,
            limit = report.limit,
            "{message}"
        );
    } else {
        tracing::info!(
            root = %root.display(),
            before = report.before,
            after = report.after,
            freed = report.freed(),
            items = report.deleted.len(),
            "{message}"
        );
    }
    state.broadcast(crate::events::AgentEvent::Maintenance {
        kind: "storage".to_string(),
        message,
    });
}
