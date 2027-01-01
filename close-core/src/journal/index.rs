use super::*;

pub(super) fn with_calls<R>(f: impl FnOnce(&mut Vec<(String, DeclaredWrite)>) -> R) -> R {
    let mut guard = CALL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Start a tool call: forget anything a previous call left behind.
///
/// Called by the agent loop immediately before a mutating tool runs, so the
/// recorder always describes exactly one call.
pub fn begin_call_writes() {
    let task = current_task();
    with_calls(|all| all.retain(|(t, _)| *t != task));
}

/// Report one path this call is writing. Idempotent per path: the first report
/// wins, because it carries the EARLIEST state of the file (the whole point of a
/// write-ahead pre-image).
pub fn note_write(path: &Path, existed: bool, backup: Option<PathBuf>, by: &'static str) {
    if path.as_os_str().is_empty() {
        return;
    }
    let task = current_task();
    with_calls(|all| {
        if all
            .iter()
            .any(|(t, w)| *t == task && crate::path_policy::same_file(&w.path, path))
        {
            return;
        }
        all.push((
            task,
            DeclaredWrite {
                path: path.to_path_buf(),
                existed,
                backup,
                by,
            },
        ));
    });
}

/// Drain the paths this call declared. Called by the agent loop after the tool
/// returned; an empty answer means "nothing declared", which is the signal to
/// fall back to the observed channel.
pub fn take_call_writes() -> Vec<DeclaredWrite> {
    let task = current_task();
    with_calls(|all| {
        let mut mine = Vec::new();
        all.retain(|(t, w)| {
            if *t == task {
                mine.push(w.clone());
                false
            } else {
                true
            }
        });
        mine
    })
}

pub fn max_index_entries() -> usize {
    env_usize("CLOSE_JOURNAL_MAX_INDEX_ENTRIES", MAX_INDEX_ENTRIES)
}

pub fn max_index_dirs() -> usize {
    env_usize("CLOSE_JOURNAL_MAX_INDEX_DIRS", MAX_INDEX_DIRS)
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(super) fn mtime_of(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Recursively index the FILES under "roots" (metadata only), skipping
/// build/VCS trees, symlinks, our own data dir, and anything outside the caps.
///
/// Cost is readdir + stat per entry and nothing else: no bytes are read and no
/// bytes are copied. That is the difference between this and the bulk copy that
/// once produced ~70 GB of journal data (see snapshot_dir).
pub fn index_tree(roots: &[PathBuf]) -> TreeIndex {
    index_tree_inner(roots, false)
}

/// Like [`index_tree`], and ALSO keeps the bytes of small files.
///
/// Used for the before side of the observed channel, where the set of changed
/// paths is unknowable until after the tool has run.
pub fn index_tree_with_pre_images(roots: &[PathBuf]) -> TreeIndex {
    index_tree_inner(roots, true)
}

impl IgnoreRules {
    /// Pick up `dir/.gitignore`, if there is one. Called for every directory the
    /// walk enumerates, so a nested file applies from that directory down.
    pub(super) fn add_dir_rules(&mut self, dir: &Path) {
        let path = dir.join(".gitignore");
        if !path.is_file() {
            return;
        }
        let mut builder = ignore::gitignore::GitignoreBuilder::new(dir);
        if builder.add(&path).is_none() {
            if let Ok(rules) = builder.build() {
                self.matchers.push(rules);
            }
        }
    }

    /// Whether a path is ignored. The deepest rule wins, which is what a `!`
    /// exception in a nested `.gitignore` relies on.
    pub(super) fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        let mut verdict: Option<bool> = None;
        for rules in &self.matchers {
            match rules.matched(path, is_dir) {
                ignore::Match::Ignore(_) => verdict = Some(true),
                // A `!` exception. It must be able to cancel an outer ignore,
                // which is why the LAST matching rule wins.
                ignore::Match::Whitelist(_) => verdict = Some(false),
                ignore::Match::None => {}
            }
        }
        verdict.unwrap_or(false)
    }
}

pub(super) fn index_tree_inner(roots: &[PathBuf], capture: bool) -> TreeIndex {
    let started = now_ms();
    let wall = std::time::Instant::now();
    let entry_cap = max_index_entries();
    let dir_cap = max_index_dirs();
    let mut idx = TreeIndex {
        complete: true,
        started_ms: started,
        ..Default::default()
    };
    let mut stack: Vec<PathBuf> = Vec::new();
    for root in roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let meta = match std::fs::metadata(root) {
            Ok(m) => m,
            Err(_) => {
                // A root that does not exist cannot be indexed: that is not a
                // complete picture of the workspace, so say so.
                idx.complete = false;
                continue;
            }
        };
        if meta.is_dir() {
            if idx.dirs.insert(root.clone()) {
                stack.push(root.clone());
            }
        } else if meta.is_file() {
            let mtime = mtime_of(&meta);
            idx.files.insert(
                root.clone(),
                FileMeta {
                    path: root.clone(),
                    size: meta.len(),
                    mtime_ms: mtime,
                },
            );
            idx.entries_seen += 1;
        }
    }
    let mut ignore_rules = IgnoreRules::default();
    let mut pre_image_budget = PRE_IMAGE_TOTAL_BYTES;
    while let Some(dir) = stack.pop() {
        if idx.dirs_seen >= dir_cap {
            idx.truncated = true;
            break;
        }
        // Rules must be loaded before this directory's entries are judged.
        ignore_rules.add_dir_rules(&dir);
        idx.dirs_seen += 1;
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => {
                idx.unreadable += 1;
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // ONE lstat per entry (DirEntry::metadata does not follow symlinks),
            // which is the whole syscall budget of this walk: the file type is
            // read from the same metadata instead of costing a second stat.
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => {
                    // An entry we cannot stat is an entry we cannot vouch for.
                    idx.complete = false;
                    continue;
                }
            };
            let ft = meta.file_type();
            // A symlink is never followed: a link to / or to a parent would make
            // the walk unbounded, and its target is not what the tool wrote.
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if crate::sandbox::SKIP_DIRS
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                if is_excluded_path(&path) || ignore_rules.is_ignored(&path, true) {
                    continue;
                }
                if idx.dirs.insert(path.clone()) {
                    stack.push(path);
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            if is_excluded_path(&path) || is_excluded_ext(&path) {
                continue;
            }
            if ignore_rules.is_ignored(&path, false) {
                continue;
            }
            if idx.entries_seen >= entry_cap {
                idx.truncated = true;
                break;
            }
            let mtime = mtime_of(&meta);
            let size = meta.len();
            // Capture the bytes BEFORE anything can change them. Bounded twice:
            // a single big file is skipped, and once the per-index budget is
            // gone capture stops for the rest of the walk (the change is still
            // reported, it just stops being undoable).
            if capture
                && size > 0
                && size <= PRE_IMAGE_FILE_BYTES
                && pre_image_budget >= size as usize
            {
                if let Ok(bytes) = std::fs::read(&path) {
                    if bytes.len() <= pre_image_budget {
                        pre_image_budget -= bytes.len();
                        idx.pre_images.insert(path.clone(), bytes);
                    }
                }
            }
            idx.files.insert(
                path.clone(),
                FileMeta {
                    path,
                    size,
                    mtime_ms: mtime,
                },
            );
            idx.entries_seen += 1;
        }
        if idx.truncated {
            break;
        }
    }
    if idx.truncated || idx.unreadable > 0 {
        idx.complete = false;
    }
    idx.elapsed_ms = wall.elapsed().as_millis();
    idx
}

/// Compare two indexes and describe the delta.
///
/// Deletion is attested only by a complete AFTER index (the file is gone from a
/// tree we fully enumerated); creation and modification only by a complete
/// BEFORE index. Anything weaker keeps attested = false with the reason.
pub fn diff_index(before: &TreeIndex, after: &TreeIndex) -> Vec<ObservedChange> {
    let mut out = Vec::new();
    for (path, meta_after) in &after.files {
        match before.files.get(path) {
            None => {
                let parent_known = path
                    .parent()
                    .map(|p| before.dirs.contains(p))
                    .unwrap_or(false);
                let (attested, why) = if !before.complete {
                    (
                        false,
                        "The baseline snapshot is incomplete (traversal was truncated by a limit or a read failed), so it cannot prove this file was produced by this call"
                            .to_string(),
                    )
                } else if !parent_known {
                    (
                        false,
                        "The baseline never traversed this directory, so it cannot prove this file did not exist then".to_string(),
                    )
                } else if meta_after.mtime_ms < before.started_ms {
                    (
                        false,
                        format!(
                            "The file content timestamp ({} ms) is earlier than the baseline start time ({} ms), so it was not written by this call",
                            meta_after.mtime_ms, before.started_ms
                        ),
                    )
                } else {
                    (true, String::new())
                };
                out.push(ObservedChange {
                    path: path.clone(),
                    kind: "created".into(),
                    attested,
                    why,
                });
            }
            Some(meta_before) => {
                if meta_before.size != meta_after.size
                    || meta_before.mtime_ms != meta_after.mtime_ms
                {
                    let (attested, why) = if before.complete {
                        (true, String::new())
                    } else {
                        (
                            false,
                            "The baseline snapshot is incomplete; this change may have happened before the window".to_string(),
                        )
                    };
                    out.push(ObservedChange {
                        path: path.clone(),
                        kind: "modified".into(),
                        attested,
                        why,
                    });
                }
            }
        }
    }
    for path in before.files.keys() {
        if !after.files.contains_key(path) {
            let (attested, why) = if after.complete {
                (true, String::new())
            } else {
                (
                    false,
                    "The snapshot after the change is incomplete (traversal was truncated), so it cannot prove the file was deleted by this call".to_string(),
                )
            };
            out.push(ObservedChange {
                path: path.clone(),
                kind: "deleted".into(),
                attested,
                why,
            });
        }
    }
    out
}

/// The directory tree a tool may write into, as the tool itself defines it.
///
/// Some(..) for the tools whose writes are OPAQUE (they start a program, so
/// nothing can declare the paths in advance): the scope is where that program
/// runs - its "dir" argument resolved against the session cwd, or the cwd.
/// None for everything else: a tool that can declare its writes needs no walk.
///
/// This is deliberately a SUPERSET bound, not a claim: it says where the journal
/// looks, never what counts as a change. What enters the ledger is still only the
/// delta that actually appeared inside it.
pub fn exec_scope_dirs(tool: &str, args: &serde_json::Value, cwd: &Path) -> Option<Vec<PathBuf>> {
    let dir_arg = match tool {
        "run_shell" | "python_exec" | "cargo_exec" => {
            args.get("dir").and_then(|v| v.as_str()).unwrap_or_default()
        }
        "git_restore" | "self_evolve" => "",
        _ => return None,
    };
    let dir = crate::sandbox::resolve_dir_in(cwd, dir_arg);
    Some(vec![dir])
}

/// The pre-image this task already holds for "path", if any.
///
/// The backup name is a hash of the path identity (backup_name_for), so this is a
/// single exists() on a deterministic name: the file is copied at most once per
/// task and the copy is reachable without indexing anything.
pub fn existing_pre_image(task_id: &str, path: &Path) -> Option<PathBuf> {
    if task_id.is_empty() {
        return None;
    }
    let name = backup_name_for(path)?;
    let candidate = journal_dir(task_id).join(name);
    candidate.is_file().then_some(candidate)
}

/// blake3 of a file bytes, for the "is this still the file we recorded?" guard
/// undo applies before deleting anything.
pub fn content_hash(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(blake3::hash(&bytes).to_hex().to_string())
}

/// Compute changes: for each file in `after`, compare with `before`.
pub fn diff_snapshots(before: &DirSnapshot, after: &DirSnapshot) -> Vec<FileChange> {
    let mut changes = Vec::new();
    // Created / modified.
    for (path, meta_after) in &after.files {
        match before.files.get(path) {
            None => changes.push(FileChange {
                path: path.clone(),
                kind: "created".into(),
                backup_path: None,
                backup_status: "new_file".into(),
                ..Default::default()
            }),
            Some(meta_before) => {
                if meta_before.size != meta_after.size
                    || meta_before.mtime_ms != meta_after.mtime_ms
                {
                    changes.push(FileChange {
                        path: path.clone(),
                        kind: "modified".into(),
                        backup_path: None,
                        backup_status: "pending".into(),
                        ..Default::default()
                    });
                }
            }
        }
    }
    // Deleted.
    for path in before.files.keys() {
        if !after.files.contains_key(path) {
            changes.push(FileChange {
                path: path.clone(),
                kind: "deleted".into(),
                backup_path: None,
                backup_status: "pending".into(),
                ..Default::default()
            });
        }
    }
    changes
}

/// Move a file/folder into the trash dir (creating task subdir). Returns the
/// trash path.
pub fn trash_path(src: &Path, task_id: &str) -> Option<PathBuf> {
    let dir = trash_dir(task_id);
    let _ = std::fs::create_dir_all(&dir);
    let name = src.file_name()?.to_string_lossy().to_string();
    // Include a short hash of the FULL source path: two files with the same
    // basename trashed in one task must NOT map to the same dest (the copy
    // fallback would overwrite the first pre-image -> unrecoverable data loss).
    let digest = blake3::hash(src.to_string_lossy().as_bytes())
        .to_hex()
        .to_string();
    let dest = dir.join(format!("{}_{}_{}", std::process::id(), &digest[..10], name));
    move_path(src, &dest).ok()?;
    Some(dest)
}

/// Move a file or directory to `dest`, falling back to copy+remove when a
/// same-volume rename is impossible (e.g. workspace on E:, app data on C: on
/// Windows, where rename fails with os error 17). Without this, delete_file
/// cannot trash workspace files and undo cannot restore them across drives.
pub(super) fn move_path(src: &Path, dest: &Path) -> std::io::Result<()> {
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    if src.is_dir() {
        copy_tree(src, dest)?;
        std::fs::remove_dir_all(src)?;
    } else {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dest)?;
        std::fs::remove_file(src)?;
    }
    Ok(())
}

/// Recursively copy a directory tree (used by the cross-volume move fallback).
/// Depth-limited so a junction/symlink cycle can't blow the stack.
pub(super) fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    copy_tree_depth(src, dest, 0)
}

pub(super) fn copy_tree_depth(src: &Path, dest: &Path, depth: usize) -> std::io::Result<()> {
    if depth > 96 {
        return Err(std::io::Error::other(
            "copy_tree: directory nesting too deep (possible junction cycle)",
        ));
    }
    if src.is_dir() {
        std::fs::create_dir_all(dest)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree_depth(&entry.path(), &dest.join(entry.file_name()), depth + 1)?;
        }
        Ok(())
    } else {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dest)?;
        Ok(())
    }
}

/// Record a trash entry (delete operation) into a task's undo manifest. The
/// manifest is created if absent. This is how delete_file / overwrite tools
/// register undo across ANY path (workspace or not).
pub fn record_trash(
    task_id: &str,
    original_path: &Path,
    trash_path_val: &Path,
) -> anyhow::Result<()> {
    // v3.0.6: a declared write (the original moved into the trash). The backup
    // is the trash copy, so undo can restore the bytes without a second copy.
    note_write(
        original_path,
        true,
        Some(trash_path_val.to_path_buf()),
        "record_trash",
    );
    let mut m = load_manifest_or_new(task_id)?;
    if !m.trashed.iter().any(|t| t.original_path == original_path) {
        m.trashed.push(TrashEntry {
            original_path: original_path.to_path_buf(),
            trash_path: trash_path_val.to_path_buf(),
        });
        save_manifest(&m)?;
    }
    Ok(())
}

/// Record a created-file change (new file the agent created) so undo can remove
/// it. Used by write_file for brand-new files.
pub fn record_created(task_id: &str, path: &Path) -> anyhow::Result<()> {
    // v3.0.6: the tool that CREATED the file says so here, which is what lets
    // the ledger record it without guessing at argument names, and what lets
    // undo delete it with a provenance it can name.
    note_write(path, false, None, "record_created");
    let mut m = load_manifest_or_new(task_id)?;
    if !m
        .changes
        .iter()
        .any(|c| c.kind == "created" && c.path == path)
    {
        m.changes.push(FileChange {
            path: path.to_path_buf(),
            kind: "created".into(),
            backup_path: None,
            backup_status: "new_file".into(),
            origin: "declared".into(),
            content_hash: content_hash(path),
            ..Default::default()
        });
        save_manifest(&m)?;
    }
    Ok(())
}

/// Persist an undo manifest to `<journal>/manifest.json`.
///
/// Written **atomically** (temp file + rename): a crash/kill mid-write must
/// never leave a truncated `manifest.json`, or the task's one-click rollback
/// would be broken (invariant I2). `std::fs::rename` replaces the destination
/// on Windows (MOVEFILE_REPLACE_EXISTING) and POSIX, so a reader sees either the
/// old complete manifest or the new complete one.
pub fn save_manifest(m: &UndoManifest) -> anyhow::Result<PathBuf> {
    save_manifest_in(&journal_dir(&m.task_id), m)
}

/// Persist `m` into an explicit directory.
///
/// Split out from [`save_manifest`] so tests can drive the undo store without
/// mutating process-global environment variables (which made unrelated tests
/// flaky when they ran concurrently).
pub fn save_manifest_in(dir: &Path, m: &UndoManifest) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("manifest.json");
    let tmp = dir.join("manifest.json.tmp");
    let json = serde_json::to_string_pretty(m)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Load a manifest for a task.
pub fn load_manifest(task_id: &str) -> anyhow::Result<UndoManifest> {
    load_manifest_in(&journal_dir(task_id))
}

/// Load a task's manifest, creating a fresh one ONLY when no manifest file
/// exists yet. An existing file that cannot be read or parsed is an error —
/// callers must not overwrite it with an empty ledger.
pub(super) fn load_manifest_or_new_in(dir: &Path, task_id: &str) -> anyhow::Result<UndoManifest> {
    if !dir.join("manifest.json").exists() {
        return Ok(UndoManifest::create(task_id));
    }
    load_manifest_in(dir)
}

pub(super) fn load_manifest_or_new(task_id: &str) -> anyhow::Result<UndoManifest> {
    load_manifest_or_new_in(&journal_dir(task_id), task_id)
}

/// Read the manifest from an explicit directory.
pub fn load_manifest_in(dir: &Path) -> anyhow::Result<UndoManifest> {
    let path = dir.join("manifest.json");
    let json = std::fs::read_to_string(&path)?;
    Ok(serde_json::from_str(&json)?)
}

/// P10 task 7: list the most recent `limit` undo manifests (by mtime), newest
/// first. Used by GET /api/changes to show the session's file changes.
pub fn list_recent_manifests(limit: usize) -> Vec<UndoManifest> {
    let root = data_root().join("close_journal");
    let mut files = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            let p = e.path().join("manifest.json");
            if p.exists() {
                files.push(p);
            }
        }
    }
    files.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    files.reverse();
    let mut out = Vec::new();
    for p in files.into_iter().take(limit) {
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(m) = serde_json::from_str::<UndoManifest>(&raw) {
                out.push(m);
            }
        }
    }
    out
}

/// Whether `undo` will ACT on one change entry.
///
/// This is the predicate `apply_undo` itself uses, exposed so a front end can
/// say "this is undoable" without re-deriving the rule (and drifting from it):
///
/// * a modification/deletion needs a pre-image file that still exists;
/// * a creation is deleted, so it needs attribution instead of a backup —
///   `declared` (a writer named the path) or `observed` with a recorded content
///   hash (undo re-checks that hash before deleting).
pub fn change_is_undoable(change: &FileChange) -> bool {
    if change.kind == "created" {
        let provenance = change.provenance();
        return provenance == "declared"
            || (provenance == "observed" && change.content_hash.is_some());
    }
    change
        .backup_path
        .as_ref()
        .map(|b| b.is_file())
        .unwrap_or(false)
}
