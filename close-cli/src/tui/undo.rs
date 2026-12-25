//! Undo support: snapshot the working tree before an agent turn, restore on /undo.
//!
//! A snapshot records the content of small text files under the working dir
//! (excluding target/, node_modules/, .git/). `/undo` restores them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Cap on file size we track (avoid huge/binary files)
const MAX_BYTES: u64 = 1_000_000;
/// Cap on number of files tracked
const MAX_FILES: usize = 200;

/// A captured file state
#[derive(Debug, Clone)]
pub struct FileState {
    pub path: PathBuf,
    pub content: Option<Vec<u8>>, // None = file did not exist
}

/// Full snapshot of the tracked working tree
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub files: Vec<FileState>,
    /// Canonical root the snapshot was taken from. `None` means "only restore
    /// the recorded paths" (for hand-built snapshots); `Some` also lets restore
    /// find files the turn CREATED, which are absent from `files`.
    pub root: Option<PathBuf>,
    /// True only when `collect` visited the WHOLE tracked tree without hitting
    /// `MAX_FILES`. A truncated snapshot cannot tell "created by this turn"
    /// from "existed before, past the cap": every file beyond the cap is absent
    /// from `files`, so treating it as new DELETED pre-existing files. Such a
    /// snapshot therefore never removes unrecorded files.
    pub complete: bool,
}

/// Collect a snapshot of small text files under `base`.
pub fn snapshot(base: &str) -> Snapshot {
    let root = std::fs::canonicalize(base).unwrap_or_else(|_| PathBuf::from(base));
    let mut files = Vec::new();
    let mut truncated = false;
    collect(&mut files, &root.to_string_lossy(), 0, &mut truncated);
    Snapshot { files, root: Some(root), complete: !truncated }
}

/// Tracked files that exist now under the snapshot root but did not exist when
/// the snapshot was taken. These are exactly the files a turn created; restoring
/// a snapshot must remove them.
fn new_paths(snap: &Snapshot) -> Vec<PathBuf> {
    let Some(root) = &snap.root else { return Vec::new() };
    // A snapshot that stopped at MAX_FILES only knows part of the tree: a file
    // missing from `files` may simply be past the cap, not created by the turn.
    // Removing it would delete the user's pre-existing files.
    if !snap.complete {
        return Vec::new();
    }
    let known: HashSet<PathBuf> = snap.files.iter().map(|f| f.path.clone()).collect();
    let mut out = Vec::new();
    collect_new(&mut out, &known, &root.to_string_lossy(), 0);
    out.sort();
    out
}

fn collect_new(out: &mut Vec<PathBuf>, known: &HashSet<PathBuf>, dir: &str, depth: usize) {
    if out.len() >= MAX_FILES || depth > 5 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if out.len() >= MAX_FILES {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            collect_new(out, known, &path.to_string_lossy(), depth + 1);
        } else if path.is_file() {
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if is_tracked_ext(&ext) {
                let meta_ok = std::fs::metadata(&path).map(|m| m.len() <= MAX_BYTES).unwrap_or(false);
                if meta_ok {
                    if let Ok(p) = path.canonicalize() {
                        if !known.contains(&p) && !out.contains(&p) {
                            out.push(p);
                        }
                    }
                }
            }
        }
    }
}

fn collect(files: &mut Vec<FileState>, dir: &str, depth: usize, truncated: &mut bool) {
    if files.len() >= MAX_FILES || depth > 5 {
        if files.len() >= MAX_FILES {
            *truncated = true;
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if files.len() >= MAX_FILES {
            *truncated = true;
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            collect(files, &path.to_string_lossy(), depth + 1, truncated);
        } else if path.is_file() {
            // Only track text-like files (skip by extension)
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if is_tracked_ext(&ext) {
                let meta_ok = std::fs::metadata(&path).map(|m| m.len() <= MAX_BYTES).unwrap_or(false);
                if meta_ok {
                    if let Ok(p) = path.canonicalize() {
                        let content = std::fs::read(&p).ok();
                        files.push(FileState { path: p, content });
                    }
                }
            }
        }
    }
}

/// Which file extensions we track (source/text files)
fn is_tracked_ext(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "toml" | "json" | "md" | "txt" | "py" | "js" | "ts" | "tsx" | "jsx"
            | "html" | "css" | "sh" | "bat" | "yaml" | "yml" | "sql" | "c" | "h" | "cpp"
            | "go" | "java" | "rb" | "php" | "xml" | "ini" | "cfg" | "env"
    )
}

/// What a restore actually did.
///
/// `failed` exists because `/undo` used to print "restored N" whatever happened:
/// a `remove_file` that returned EACCES still incremented the count, so the user
/// was told a file came back that is still modified (CLI-013).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// Files whose content was written back (or removed) successfully.
    pub restored: usize,
    /// `(path, reason)` for every file that could not be restored.
    pub failed: Vec<(PathBuf, String)>,
}

impl RestoreReport {
    /// One line a status bar or log can show.
    pub fn summary(&self) -> String {
        if self.failed.is_empty() {
            format!("restored {} file(s)", self.restored)
        } else {
            format!(
                "restored {} file(s), {} failed: {}",
                self.restored,
                self.failed.len(),
                self.failed
                    .iter()
                    .map(|(p, why)| format!("{} ({why})", p.display()))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

/// Restore the tree to a snapshot, reporting what could not be restored.
pub fn restore(snap: &Snapshot) -> RestoreReport {
    let mut report = RestoreReport::default();
    for f in &snap.files {
        match &f.content {
            Some(bytes) => match std::fs::write(&f.path, bytes) {
                Ok(()) => report.restored += 1,
                Err(e) => report.failed.push((f.path.clone(), format!("write failed: {e}"))),
            },
            None => {
                // File didn't exist at snapshot -> remove it if it exists now.
                if f.path.exists() {
                    match std::fs::remove_file(&f.path) {
                        Ok(()) => report.restored += 1,
                        Err(e) => report
                            .failed
                            .push((f.path.clone(), format!("remove failed: {e}"))),
                    }
                }
            }
        }
    }
    // Files created since the snapshot: remove each one so /undo actually
    // undoes a turn that only added files.
    for path in new_paths(snap) {
        if path.exists() {
            match std::fs::remove_file(&path) {
                Ok(()) => report.restored += 1,
                Err(e) => report
                    .failed
                    .push((path, format!("remove failed: {e}"))),
            }
        }
    }
    report
}

/// Diff a snapshot against the current tree; returns the files that differ.
/// Used for a smarter /undo (only restore changed files).
pub fn diff(snap: &Snapshot) -> Vec<FileState> {
    let mut changed = Vec::new();
    let now: HashMap<PathBuf, Option<Vec<u8>>> = snap
        .files
        .iter()
        .map(|f| {
            let current = if f.path.exists() { std::fs::read(&f.path).ok() } else { None };
            (f.path.clone(), current)
        })
        .collect();
    for f in &snap.files {
        let cur = now.get(&f.path).and_then(|c| c.clone());
        if cur != f.content {
            changed.push(f.clone());
        }
    }
    // A file the turn created is a change too; otherwise /undo reports
    // "Nothing changed" and never reaches restore.
    for path in new_paths(snap) {
        changed.push(FileState { path, content: None });
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_then_restore() {
        let dir = std::env::temp_dir().join(format!("close_undo_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, "original").unwrap();

        let snap = snapshot(&dir.to_string_lossy());

        // modify the file
        std::fs::write(&f, "changed").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "changed");

        let changed = diff(&snap);
        assert_eq!(changed.len(), 1);

        let report = restore(&snap);
        assert!(report.restored >= 1);
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "original");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// CLI-013: a target that cannot be removed is reported, not counted.
    #[test]
    fn a_failed_restore_is_reported_not_counted() {
        let dir = std::env::temp_dir().join(format!("close_undo3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The snapshot says this path did not exist, so restore must remove it.
        let victim = dir.join("now_a_dir");
        std::fs::create_dir_all(&victim).unwrap();
        let snap = Snapshot {
            files: vec![FileState { path: victim.clone(), content: None }],
            ..Default::default()
        };
        let report = restore(&snap);
        assert_eq!(report.restored, 0, "nothing was restored: {report:?}");
        assert_eq!(report.failed.len(), 1, "the failure must be visible: {report:?}");
        assert_eq!(report.failed[0].0, victim);
        assert!(report.failed[0].1.contains("remove failed"), "{report:?}");
        assert!(report.summary().contains("1 failed"), "{}", report.summary());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn snapshot_restores_deleted() {
        let dir = std::env::temp_dir().join(format!("close_undo2_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("b.rs");
        std::fs::write(&f, "fn main(){}").unwrap();
        let snap = snapshot(&dir.to_string_lossy());
        std::fs::remove_file(&f).unwrap();
        let report = restore(&snap);
        assert!(report.restored >= 1);
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(f.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod v311_clip1_regressions {
    use super::*;

    /// A7: a turn that only CREATES files must be detected by diff and removed
    /// by restore. The old snapshot never recorded "did not exist", so /undo
    /// said "nothing changed" and the new files stayed on disk.
    #[test]
    fn undo_removes_files_the_turn_created() {
        let dir = std::env::temp_dir().join(format!("close_undo_created_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let keep = dir.join("existing.txt");
        std::fs::write(&keep, "keep").unwrap();

        let snap = snapshot(&dir.to_string_lossy());

        // The "turn" creates a top-level file and a nested one.
        let created = dir.join("created.txt");
        std::fs::write(&created, "new file").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let nested = dir.join("sub/added.rs");
        std::fs::write(&nested, "fn added() {}").unwrap();

        let changed = diff(&snap);
        assert!(
            changed.iter().any(|f| f.path.ends_with("created.txt") && f.content.is_none()),
            "diff must report a created file as a change: {changed:?}"
        );
        assert!(
            changed.iter().any(|f| f.path.ends_with("sub/added.rs") && f.content.is_none()),
            "diff must report a nested created file as a change: {changed:?}"
        );

        let report = restore(&snap);
        assert!(report.failed.is_empty(), "restore reported failures: {report:?}");
        assert!(!created.exists(), "the created file must be deleted by undo");
        assert!(!nested.exists(), "the nested created file must be deleted by undo");
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "keep", "existing files stay");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v3.1.1: a snapshot stops recording at MAX_FILES (200), but restore used
    /// to treat EVERY file absent from the (truncated) snapshot as "created by
    /// this turn" and delete it. A normal project with more than 200 tracked
    /// extensions therefore lost every file past the cap on /undo, even when
    /// the turn changed nothing.
    #[test]
    fn undo_never_deletes_pre_existing_files_past_the_snapshot_cap() {
        let dir = std::env::temp_dir().join(format!(
            "close_undo_cap_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // More tracked-ext files than the snapshot cap.
        let total = MAX_FILES + 50;
        for i in 0..total {
            std::fs::write(dir.join(format!("file_{i:03}.txt")), format!("body {i}")).unwrap();
        }

        let snap = snapshot(&dir.to_string_lossy());
        let report = restore(&snap);
        assert!(report.failed.is_empty(), "restore reported failures: {report:?}");
        let missing: Vec<String> = (0..total)
            .filter(|i| !dir.join(format!("file_{i:03}.txt")).exists())
            .map(|i| format!("file_{i:03}.txt"))
            .collect();
        assert!(
            missing.is_empty(),
            "restore deleted pre-existing files that were simply past the snapshot cap: {missing:?}"
        );
        assert!(diff(&snap).is_empty(), "nothing changed, so nothing differs");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
