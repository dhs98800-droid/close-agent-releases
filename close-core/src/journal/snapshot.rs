use super::*;

impl FileChange {
    /// The effective provenance. An entry written before 3.0.6 has no `origin`;
    /// it was produced by a declared writer or by the legacy diff, and both of
    /// those deleted on undo. Keeping that meaning is what lets old manifests
    /// (and the pinned tests that build them by hand) behave unchanged.
    pub fn provenance(&self) -> &str {
        match self.origin.as_str() {
            "" => "declared",
            other => other,
        }
    }
}

/// v3.0.3 B-01: (added, removed) lines between two texts.
///
/// The common prefix and suffix are trimmed first (an edit is usually one
/// contiguous hunk), then the remaining blocks are aligned with an LCS so two
/// separate hunks in one file are still counted once each rather than as a full
/// rewrite. `O(a*b)` is bounded by [`DIFF_MAX_BYTES`] at the call site; past
/// 4 M cell comparisons the middle is counted as a full replacement, which can
/// only OVER-state the change, never under-state it.
pub fn line_counts(before: &str, after: &str) -> (usize, usize) {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let mut start = 0usize;
    while start < a.len() && start < b.len() && a[start] == b[start] {
        start += 1;
    }
    let mut end = 0usize;
    while end < a.len().saturating_sub(start)
        && end < b.len().saturating_sub(start)
        && a[a.len() - 1 - end] == b[b.len() - 1 - end]
    {
        end += 1;
    }
    let am = &a[start..a.len() - end];
    let bm = &b[start..b.len() - end];
    if am.is_empty() && bm.is_empty() {
        return (0, 0);
    }
    let shared = lcs_len(am, bm);
    (bm.len() - shared, am.len() - shared)
}

/// Length of the longest common subsequence of two line slices.
pub(super) fn lcs_len(a: &[&str], b: &[&str]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    if a.len().saturating_mul(b.len()) > 4_000_000 {
        return 0;
    }
    let mut row = vec![0usize; b.len() + 1];
    for line in a {
        let mut diagonal = 0usize;
        for j in 1..=b.len() {
            let above = row[j];
            if *line == b[j - 1] {
                row[j] = diagonal + 1;
            } else if row[j - 1] > row[j] {
                row[j] = row[j - 1];
            }
            diagonal = above;
        }
    }
    row[b.len()]
}

/// v3.0.3 B-01: measure one change from the content on disk.
///
/// The before-image is the journal's own backup (the file as it was before the
/// call), the after-image is the file now. Both are read as text; a binary or
/// oversized pair is refused with a sentence rather than a guessed number.
pub fn fill_line_counts(change: &mut FileChange) {
    use std::fs;
    // A file this module refuses to diff still has a knowable shape: a new
    // file's added lines and a deleted file's removed ones come from ONE file.
    let read = |path: &std::path::Path| -> Result<String, String> {
        let meta = fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > DIFF_MAX_BYTES {
            return Err(format!(
                "The file is {} bytes, over the {} line-diff limit; line counts were not computed",
                meta.len(),
                DIFF_MAX_BYTES
            ));
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        String::from_utf8(bytes).map_err(|_| "not UTF-8 text; no line diff was computed".to_string())
    };
    match change.kind.as_str() {
        "created" => match read(&change.path) {
            Ok(text) => {
                change.added = Some(text.lines().count());
                change.removed = Some(0);
                change.diff_note.clear();
            }
            Err(why) => change.diff_note = format!("could not read the new file: {why}"),
        },
        "deleted" => match change.backup_path.as_deref() {
            Some(backup) => match read(backup) {
                Ok(text) => {
                    change.added = Some(0);
                    change.removed = Some(text.lines().count());
                    change.diff_note.clear();
                }
                Err(why) => change.diff_note = format!("could not read the pre-delete backup: {why}"),
            },
            None => change.diff_note = "no pre-delete backup exists; line counts were not computed".to_string(),
        },
        _ => {
            let Some(backup) = change.backup_path.clone() else {
                change.diff_note = match change.backup_status.as_str() {
                    "new_file" => "new file".to_string(),
                    "" | "backup_missing" => "no pre-write backup; cannot read the line count before the change".to_string(),
                    other => format!("no pre-write backup ({other}); cannot read the line count before the change"),
                };
                return;
            };
            let before = match read(&backup) {
                Ok(t) => t,
                Err(why) => {
                    change.diff_note = format!("could not read the pre-write backup: {why}");
                    return;
                }
            };
            let after = match read(&change.path) {
                Ok(t) => t,
                Err(why) => {
                    change.diff_note = format!("could not read the file after writing: {why}");
                    return;
                }
            };
            let (added, removed) = line_counts(&before, &after);
            change.added = Some(added);
            change.removed = Some(removed);
            change.diff_note.clear();
        }
    }
}

impl UndoManifest {
    pub fn create(task_id: &str) -> Self {
        Self {
            task_id: task_id.to_string(),
            ..Default::default()
        }
    }
}

/// P10 task 7: collect the parent directories of `path` / `paths` fields in a
/// tool call's JSON args, so the journal snapshot also watches where the tool
/// writes (union of workspace + these parents).
pub fn arg_parent_dirs(args: &serde_json::Value) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_path = |p: &str| {
        let pb = PathBuf::from(p);
        if let Some(parent) = pb.parent() {
            if !parent.as_os_str().is_empty() && parent.is_dir() {
                dirs.push(parent.to_path_buf());
            }
        }
    };
    if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
        push_path(p);
    }
    if let Some(arr) = args.get("paths").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str() {
                push_path(s);
            }
        }
    }
    // Deduplicate while preserving order.
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

/// Snapshot the immediate files of a directory (recursive=false), METADATA ONLY.
///
/// IMPORTANT: this no longer copies file contents. Bulk-copying every file of a
/// directory into the journal (once per tool call) was the cause of run-away
/// disk usage (a single chat once produced ~70 GB by repeatedly copying a system
/// directory). Only the specific files a tool targets are backed up, via
/// `backup_paths`.
pub fn snapshot_dir(dir: &Path) -> DirSnapshot {
    snapshot_dirs(&[dir.to_path_buf()])
}

/// P10 task 7: snapshot a set of directories (workspace + any tool-arg parent
/// dirs), unioning the file maps so changes in referenced locations are caught.
/// Metadata only — see `snapshot_dir`.
pub fn snapshot_dirs(dirs: &[PathBuf]) -> DirSnapshot {
    let mut snap = DirSnapshot::default();
    let mut count = 0usize;
    let snap_cap = max_snapshot_files();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if count >= snap_cap {
                snap.truncated = true;
                break;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let path = entry.path();
            let size = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            snap.files.insert(
                path.clone(),
                FileMeta {
                    path,
                    size,
                    mtime_ms: mtime,
                },
            );
            count += 1;
        }
    }
    snap
}

/// The concrete file paths a tool is about to modify (from `path`/`paths`
/// args). We back up ONLY these, never the whole directory.
pub fn arg_target_files(args: &serde_json::Value) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |p: &str| {
        let pb = PathBuf::from(p);
        if !pb.as_os_str().is_empty() {
            out.push(pb);
        }
    };
    if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
        push(p);
    }
    if let Some(arr) = args.get("paths").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str() {
                push(s);
            }
        }
    }
    out
}

/// Paths that must never enter the journal: OS / program directories (huge and
/// not something undo should touch) and our own data dir.
pub(super) fn is_excluded_path(path: &Path) -> bool {
    let s = path.to_string_lossy().to_lowercase().replace('/', "\\");
    if s.contains("\\windows\\") || s.ends_with("\\windows") {
        return true;
    }
    if s.contains("\\program files\\")
        || s.contains("\\program files (x86)\\")
        || s.contains("\\programdata\\")
    {
        return true;
    }
    let dr = data_root()
        .to_string_lossy()
        .to_lowercase()
        .replace('/', "\\");
    if !dr.is_empty() && s.starts_with(&dr) {
        return true;
    }
    false
}

/// Large / binary extensions we never back up (undo of these is not useful and
/// they dominate the size).
pub(super) fn is_excluded_ext(path: &Path) -> bool {
    const SKIP: &[&str] = &[
        "dll",
        "exe",
        "sys",
        "nls",
        "pdb",
        "so",
        "dylib",
        "node",
        "msi",
        "cab",
        "zip",
        "7z",
        "rar",
        "iso",
        "img",
        "bin",
        "pak",
        "gguf",
        "onnx",
        "pt",
        "safetensors",
        "mp4",
        "mov",
        "mkv",
        "webm",
        "woff",
        "woff2",
        "ttf",
        "otf",
    ];
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| SKIP.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Deterministic backup filename for an original path within a task, so the
/// SAME file is copied at most ONCE per task (the FIRST pre-image wins and is
/// reused for every later edit). This is the core of "only keep version A" —
/// no per-snapshot duplicates.
pub(super) fn backup_name_for(path: &Path) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // Identity follows the PLATFORM's case rules: on a case-sensitive
    // filesystem `Foo.rs` and `foo.rs` are different files and must not share
    // one backup slot (audit B-11).
    crate::path_policy::identity_key(path).hash(&mut h);
    let base = path.file_name()?.to_string_lossy();
    let safe: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-' || *c == '_')
        .take(60)
        .collect();
    Some(format!("f_{:016x}_{}", h.finish(), safe))
}

/// Back up the specific files a tool will modify, de-duplicated within the task.
/// Returns (original, backup) for every target that has a backing copy (new or
/// previously created), so the caller can attach it to detected changes.
pub fn backup_paths(paths: &[PathBuf], journal: &Path) -> Vec<(PathBuf, PathBuf)> {
    backup_paths_report(paths, journal).0
}

/// Like [`backup_paths`], but also reports every existing target that could
/// NOT be backed up (too large, excluded, or copy failure). Those paths go into
/// `UndoManifest::unprotected` so undo never pretends they are recoverable.
pub fn backup_paths_report(
    paths: &[PathBuf],
    journal: &Path,
) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) {
    let report = backup_paths_report_detailed(paths, journal);
    (
        report.backups,
        report.unprotected.into_iter().map(|(p, _)| p).collect(),
    )
}

/// v1.0.62: detailed version of [`backup_paths_report`].
pub fn backup_paths_report_detailed(paths: &[PathBuf], journal: &Path) -> ProtectionReport {
    let mut backups = Vec::new();
    let mut unprotected = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in paths {
        if !seen.insert(p.clone()) {
            continue;
        }
        // A missing target is a new file; there is no pre-image to protect.
        if !p.exists() {
            continue;
        }
        if !p.is_file() || is_excluded_path(p) || is_excluded_ext(p) {
            unprotected.push((p.clone(), "excluded".to_string()));
            continue;
        }
        let Ok(meta) = std::fs::metadata(p) else {
            unprotected.push((p.clone(), "metadata_failed".to_string()));
            continue;
        };
        if meta.len() > max_journal_file_bytes() {
            unprotected.push((p.clone(), "too_large".to_string()));
            continue;
        }
        match backup_file_once(p, journal) {
            Some(bk) => backups.push((p.clone(), bk)),
            None => unprotected.push((p.clone(), "copy_failed".to_string())),
        }
    }
    ProtectionReport {
        backups,
        unprotected,
    }
}

impl PreImage {
    /// True when every existing target was protected.
    pub fn is_clean(&self) -> bool {
        self.unprotected.is_empty()
    }

    /// A one-line warning suitable for appending to a tool's output, or `None`
    /// when nothing needs to be reported.
    pub fn warning(&self) -> Option<String> {
        if self.unprotected.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for (p, why) in &self.unprotected {
            parts.push(format!("{} ({why})", p.display()));
        }
        Some(format!(
            "warning: not undoable — no pre-image could be taken for: {}",
            parts.join(", ")
        ))
    }

    /// The backup path for `target`, if one was taken.
    pub fn backup_of(&self, target: &Path) -> Option<&PathBuf> {
        self.backups
            .iter()
            .find(|(orig, _)| crate::path_policy::same_file(orig, target))
            .map(|(_, b)| b)
    }
}

/// Write-ahead journal for the CURRENT task.
///
/// See [`pre_image_for_task`].
pub fn pre_image(targets: &[PathBuf]) -> PreImage {
    pre_image_for_task(&current_task(), targets)
}

/// Back up `targets` BEFORE the caller writes them, and register the undo
/// entries in `task_id`'s manifest.
///
/// This is the entry point for every tool that performs its own
/// `std::fs::write` instead of going through `write_file`/`edit_file`. The
/// ordering is the whole point: the bytes land in the undo store first, the
/// caller writes second. A crash in between leaves an extra backup (harmless),
/// never an unbacked change.
///
/// When `task_id` is empty (no agent scope, e.g. a bare tool invocation) no
/// manifest can be written; every existing target is then reported as
/// `no_task_scope` so the caller cannot pretend the write is undoable.
pub fn pre_image_for_task(task_id: &str, targets: &[PathBuf]) -> PreImage {
    pre_image_at(task_id, targets, &journal_dir(task_id))
}

/// [`pre_image_for_task`] against an explicit undo directory.
///
/// Public so tests and future embedders can use the undo store without touching
/// `CLOSE_CODE_DATA_DIR`.
pub fn pre_image_at(task_id: &str, targets: &[PathBuf], dir: &Path) -> PreImage {
    let mut report = PreImage {
        task_id: task_id.to_string(),
        ..Default::default()
    };
    if targets.is_empty() {
        return report;
    }
    let has_scope = !task_id.is_empty();
    let cap = max_journal_file_bytes();
    let mut manifest: Option<UndoManifest> = if has_scope {
        match load_manifest_or_new_in(dir, task_id) {
            Ok(m) => Some(m),
            Err(e) => {
                // The manifest exists but could not be read/parsed. Never
                // replace it with an empty one: that would erase every earlier
                // undo entry. Report every target honestly as unprotected.
                for target in targets {
                    report
                        .unprotected
                        .push((target.clone(), format!("manifest_read_failed: {e}")));
                }
                return report;
            }
        }
    } else {
        None
    };

    for target in targets {
        // De-duplicate on path identity (case rules follow the platform).
        let already = report
            .backups
            .iter()
            .any(|(p, _)| crate::path_policy::same_file(p, target))
            || report
                .created
                .iter()
                .any(|p| crate::path_policy::same_file(p, target))
            || report
                .unprotected
                .iter()
                .any(|(p, _)| crate::path_policy::same_file(p, target));
        if already {
            continue;
        }

        if !target.exists() {
            // Brand-new file: undo deletes it. Registering is cheap and always
            // possible, so do it whenever a scope exists.
            if let Some(m) = manifest.as_mut() {
                upsert_change(m, target, "created", None, "new_file");
            }
            // v3.0.6 (D-01/D-02): the WRITER declares what it creates, so the
            // ledger for this call does not have to be guessed from arg names.
            note_write(target, false, None, "pre_image");
            report.created.push(target.clone());
            continue;
        }
        if !target.is_file() {
            report
                .unprotected
                .push((target.clone(), "not_a_file".to_string()));
            if let Some(m) = manifest.as_mut() {
                upsert_change(m, target, "modified", None, "not_a_file");
            }
            note_write(target, true, None, "pre_image");
            continue;
        }
        if is_excluded_path(target) || is_excluded_ext(target) {
            report
                .unprotected
                .push((target.clone(), "excluded".to_string()));
            if let Some(m) = manifest.as_mut() {
                upsert_change(m, target, "modified", None, "excluded");
            }
            note_write(target, true, None, "pre_image");
            continue;
        }
        let too_big = std::fs::metadata(target)
            .map(|meta| meta.len() > cap)
            .unwrap_or(false);
        if too_big {
            // Honest reporting: the write goes ahead, but it is NOT recoverable
            // and both the model and the undo view must say so.
            let reason = format!("too_large(>{} bytes)", cap);
            report.unprotected.push((target.clone(), reason.clone()));
            if let Some(m) = manifest.as_mut() {
                upsert_change(m, target, "modified", None, &reason);
            }
            note_write(target, true, None, "pre_image");
            continue;
        }
        if !has_scope {
            report
                .unprotected
                .push((target.clone(), "no_task_scope".to_string()));
            note_write(target, true, None, "pre_image");
            continue;
        }
        match backup_file_once(target, dir) {
            Some(bk) => {
                if let Some(m) = manifest.as_mut() {
                    upsert_change(m, target, "modified", Some(bk.clone()), "backed_up");
                }
                note_write(target, true, Some(bk.clone()), "pre_image");
                report.backups.push((target.clone(), bk));
            }
            None => {
                report
                    .unprotected
                    .push((target.clone(), "copy_failed".to_string()));
                if let Some(m) = manifest.as_mut() {
                    upsert_change(m, target, "modified", None, "copy_failed");
                }
                note_write(target, true, None, "pre_image");
            }
        }
    }

    if let Some(m) = manifest.as_ref() {
        if let Err(e) = save_manifest_in(dir, m) {
            // The pre-image files exist but the index did not persist: report
            // every backup as unprotected rather than claim recoverability.
            for (orig, _) in std::mem::take(&mut report.backups) {
                report
                    .unprotected
                    .push((orig, format!("manifest_write_failed: {e}")));
            }
        }
    }
    report
}

/// Insert or update the undo entry for `path`, keeping the FIRST pre-image so a
/// later backup can never overwrite the original bytes.
pub(super) fn upsert_change(
    m: &mut UndoManifest,
    path: &Path,
    kind: &str,
    backup: Option<PathBuf>,
    status: &str,
) {
    if let Some(existing) = m
        .changes
        .iter_mut()
        .find(|c| crate::path_policy::same_file(&c.path, path))
    {
        if existing.backup_path.is_none() && backup.is_some() {
            existing.backup_path = backup;
            existing.backup_status = status.to_string();
        }
        return;
    }
    m.changes.push(FileChange {
        path: path.to_path_buf(),
        kind: kind.into(),
        backup_path: backup,
        backup_status: status.to_string(),
        ..Default::default()
    });
}

/// Copy `src` into the journal exactly once per task (idempotent by name).
///
/// v3.0.6 (P0-A): the pre-image is only usable if its BYTES are complete, so the
/// presence of a file is not the question the code may ask. The copy lands under a
/// private `.part` name and is renamed into the backup name only after its length
/// matches the source, so the one name undo ever reads is never a torn copy.
/// Before this, a copy interrupted by a kill or a full disk left a short file with
/// the backup name, and every later undo wrote those truncated bytes back over the
/// user file and reported success.
pub(super) fn backup_file_once(src: &Path, journal: &Path) -> Option<PathBuf> {
    let _ = std::fs::create_dir_all(journal);
    let name = backup_name_for(src)?;
    let backup = journal.join(&name);
    if backup.is_file() {
        return Some(backup); // a COMPLETE first pre-image already exists; reuse it
    }
    let part = journal.join(format!("{name}.{}.part", std::process::id()));
    let _ = std::fs::remove_file(&part);
    if std::fs::copy(src, &part).is_err() {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    let complete = match (std::fs::metadata(src), std::fs::metadata(&part)) {
        (Ok(a), Ok(b)) => a.len() == b.len(),
        _ => false,
    };
    if !complete {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    if std::fs::rename(&part, &backup).is_err() {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    Some(backup)
}

/// Store already-captured bytes as `path`'s pre-image for `task_id`.
///
/// The declared channel copies from disk (`backup_file_once`) because the tool
/// names its target before writing. The OBSERVED channel cannot: it learns the
/// path from the AFTER index, when the original bytes are already gone. This
/// stores the copy the before-index captured, under the SAME deterministic name,
/// so `undo` finds it exactly where it looks for a declared backup.
pub fn store_pre_image_bytes(task_id: &str, path: &Path, bytes: &[u8]) -> Option<PathBuf> {
    if task_id.is_empty() || bytes.is_empty() {
        return None;
    }
    let dir = journal_dir(task_id);
    let _ = std::fs::create_dir_all(&dir);
    let name = backup_name_for(path)?;
    let backup = dir.join(&name);
    if backup.is_file() {
        // The FIRST pre-image wins: a later turn must not overwrite the state
        // the user's undo is supposed to return to.
        return Some(backup);
    }
    let part = dir.join(format!("{name}.{}.part", std::process::id()));
    let _ = std::fs::remove_file(&part);
    if std::fs::write(&part, bytes).is_err() {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    if std::fs::rename(&part, &backup).is_err() {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    Some(backup)
}

/// Commit the previous turn of the SAME conversation as `keep_task_id`.
///
/// A NEW user message accepts the previous turn, so that turn's undo backups are
/// dropped — but **only within the same conversation**. This is the fix for the
/// concurrency bug: the old global prune deleted every other task's
/// journal/trash, so a task running in another session silently lost its
/// one-click rollback (invariant I2).
///
/// If `keep_task_id`'s session is unknown, only tasks explicitly recorded as
/// being in that same (task-id-named) session are touched — i.e. effectively
/// nothing else — so this can never destroy another task's rollback.
pub fn commit_others(keep_task_id: &str) {
    let session = task_session(keep_task_id).unwrap_or_else(|| keep_task_id.to_string());
    commit_session_others(&session, keep_task_id);
}

/// Prune journal/trash entries that belong to `session`, keeping `keep_task_id`.
pub fn commit_session_others(session: &str, keep_task_id: &str) {
    commit_session_others_at(&data_root(), session, keep_task_id);
}

/// Testable core of [`commit_session_others`]: operates on an explicit root.
pub fn commit_session_others_at(root: &Path, session: &str, keep_task_id: &str) {
    prune_root_scoped(&store_root_at(root), session, keep_task_id);
    prune_root_scoped(&trash_root_at(root), session, keep_task_id);
}

/// The two directories that make up the undo store under `root`.
///
/// Every reader and writer goes through these so the names are defined once; a
/// rename can never leave the prune looking at a directory nobody writes to.
pub fn store_root_at(root: &Path) -> PathBuf {
    root.join("close_journal")
}

pub fn trash_root_at(root: &Path) -> PathBuf {
    root.join("close_trash")
}

pub fn max_retained_tasks() -> usize {
    env_usize("CLOSE_UNDO_MAX_TASKS", MAX_RETAINED_TASKS)
}

pub fn max_retained_bytes() -> u64 {
    env_u64("CLOSE_UNDO_MAX_BYTES", MAX_RETAINED_BYTES)
}

pub(super) fn dir_mtime(p: &Path) -> std::time::SystemTime {
    p.metadata()
        .and_then(|m| m.modified())
        .unwrap_or(std::time::UNIX_EPOCH)
}

pub(super) fn tree_bytes(p: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(p) else {
        return 0;
    };
    entries.flatten().map(|e| tree_bytes(&e.path())).sum()
}

/// Size of a task's two halves.
pub(super) fn pair_bytes(jroot: &Path, troot: &Path, task_id: &str) -> u64 {
    tree_bytes(&jroot.join(task_id)) + tree_bytes(&troot.join(task_id))
}

/// Delete a task's store AND trash **together**. The two halves are useless on
/// their own: undo needs the manifest from the store and the bytes from the
/// trash, so a half-deleted pair turns a working rollback into a broken one.
pub(super) fn delete_pair_at(root: &Path, task_id: &str) {
    let _ = std::fs::remove_dir_all(store_root_at(root).join(task_id));
    let _ = std::fs::remove_dir_all(trash_root_at(root).join(task_id));
    remove_task_session_local(task_id);
}

/// Startup hygiene. Replaces the pre-1.0.95 `prune_all_but_latest()`, which kept
/// only the single most-recently-modified directory across **all** sessions and
/// walked the two halves in two **independent** passes. That broke two
/// invariants at once (audit BUG-01):
///
///   * a task running in another conversation lost its one-click rollback, and
///   * the two halves could end up keeping *different* task ids, which makes
///     every undo fail because it needs both.
///
/// The rule now is:
///   1. Group task directories by conversation, using the persisted mapping a
///      restart restores. A task with no recorded conversation is treated as its
///      own conversation, so it is never superseded and never deleted — that is
///      what "uncommitted tasks must not be auto-deleted" means in practice.
///   2. Within one conversation keep the newest task only: anything older was
///      accepted by a later turn, which is exactly what "committed" means.
///   3. Always delete a task's two halves together, by task id.
///   4. A resource valve (`CLOSE_UNDO_MAX_TASKS`, `CLOSE_UNDO_MAX_BYTES`) caps
///      total disk, and it too removes whole pairs, oldest first.
pub fn prune_startup() {
    let root = data_root();
    load_task_sessions_from(&root);
    prune_startup_at_with_limits(&root, max_retained_tasks(), max_retained_bytes());
}

/// [`prune_startup`] against an explicit root (tests, and future callers that
/// keep more than one undo store).
pub fn prune_startup_at(root: &Path) {
    prune_startup_at_with_limits(root, max_retained_tasks(), max_retained_bytes());
}

pub fn prune_startup_at_with_limits(root: &Path, max_tasks: usize, max_bytes: u64) {
    let jroot = store_root_at(root);
    let troot = trash_root_at(root);

    // Union of both halves, so a lone half is still seen.
    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for dir in [&jroot, &troot] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            if e.path().is_dir() {
                ids.insert(e.file_name().to_string_lossy().to_string());
            }
        }
    }
    if ids.is_empty() {
        return;
    }

    // Newest first, ordered by whichever half was touched last.
    let mut tasks: Vec<(std::time::SystemTime, String)> = ids
        .into_iter()
        .map(|id| {
            let t = dir_mtime(&jroot.join(&id)).max(dir_mtime(&troot.join(&id)));
            (t, id)
        })
        .collect();
    tasks.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    // 1) keep only the newest task of every conversation.
    let mut newest_of: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut superseded: Vec<String> = Vec::new();
    for (_, id) in &tasks {
        let session = task_session(id).unwrap_or_else(|| id.clone());
        if newest_of.contains_key(&session) {
            superseded.push(id.clone());
        } else {
            newest_of.insert(session, id.clone());
        }
    }
    for id in &superseded {
        delete_pair_at(root, id);
    }

    let kept_ids: std::collections::HashSet<String> = newest_of.values().cloned().collect();
    let mut survivors: Vec<(std::time::SystemTime, String)> = tasks
        .iter()
        .filter(|(_, id)| kept_ids.contains(id))
        .cloned()
        .collect();

    // 2) resource valve over the survivors, oldest pair first.
    let mut total: u64 = survivors
        .iter()
        .map(|(_, id)| pair_bytes(&jroot, &troot, id))
        .sum();
    let mut valve_removed = 0usize;
    while !survivors.is_empty() && (survivors.len() > max_tasks || total > max_bytes) {
        let (_, id) = survivors.pop().expect("non-empty");
        let bytes = pair_bytes(&jroot, &troot, &id);
        delete_pair_at(root, &id);
        total = total.saturating_sub(bytes);
        valve_removed += 1;
    }

    if !superseded.is_empty() || valve_removed > 0 {
        persist_task_sessions_to(root);
        append_audit_at(
            root,
            &format!(
                "undo-store startup prune: superseded={} valve_removed={} kept={}",
                superseded.len(),
                valve_removed,
                survivors.len()
            ),
        );
    }
}

pub(super) fn prune_root_scoped(root: &Path, session: &str, keep: &str) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == keep {
            continue;
        }
        // A dir belongs to `session` only when its task was explicitly recorded
        // in this session; unrecorded dirs count as their own session and so
        // never match another task's commit.
        let dir_session = task_session(&name).unwrap_or_else(|| name.clone());
        if dir_session == session {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}
