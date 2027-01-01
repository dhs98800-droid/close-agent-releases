use super::*;

/// Apply an undo manifest in reverse order. Returns a human-readable summary.
pub fn apply_undo(task_id: &str) -> anyhow::Result<String> {
    let mut m = load_manifest(task_id)?;
    if m.applied {
        return Err(anyhow::anyhow!("undo already applied for task {task_id}"));
    }

    let mut restored = 0usize;
    let mut created_removed = 0usize;
    let mut skipped = 0usize;
    let mut failures: Vec<String> = Vec::new();
    // v3.0.6 (D-02): deletions undo REFUSED, with the reason, so a refusal is
    // visible in the summary instead of being folded into a silent count.
    let mut not_deleted: Vec<String> = Vec::new();
    // Deletions made on OBSERVED provenance are named too: the user is told
    // which files this undo removed without a writer having named them.
    let mut deleted_observed: Vec<String> = Vec::new();
    // A file restored from the trash is already back. The change entry the
    // writer also recorded for the same path (backed by the trash copy, which
    // is now gone) must count as restored, not as a missing backup.
    let mut restored_from_trash: Vec<PathBuf> = Vec::new();
    let mut moved_trash: Vec<PathBuf> = Vec::new();

    // 1. Restore trashed items (move back). Every step is checked: a failed
    // mkdir/move must NOT count as restored and must leave the task retryable.
    for t in &m.trashed {
        if !t.trash_path.exists() {
            // v3.0.10 (core hunt III): a previous undo can fail AFTER moving
            // this trash entry back (another change's backup is missing), which
            // leaves the manifest retryable. On the retry the trash path is
            // gone and the original exists; that is "already restored", not a
            // missing trash that can never be fixed. Record it like a restored
            // entry so the change that points at the trash copy still counts.
            if t.original_path.exists() {
                restored_from_trash.push(t.original_path.clone());
                moved_trash.push(t.trash_path.clone());
                continue;
            }
            failures.push(format!(
                "trash missing for {}: {}",
                t.original_path.display(),
                t.trash_path.display()
            ));
            continue;
        }
        if let Some(parent) = t.original_path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                failures.push(format!(
                    "create parent for {}: {e}",
                    t.original_path.display()
                ));
                continue;
            }
        }
        match move_path(&t.trash_path, &t.original_path) {
            Ok(()) => {
                restored += 1;
                restored_from_trash.push(t.original_path.clone());
                moved_trash.push(t.trash_path.clone());
            }
            Err(e) => failures.push(format!("restore {}: {e}", t.original_path.display())),
        }
    }

    // 2. Process changes in reverse. A change without a usable backup is a
    // FAILURE unless it was explicitly recorded as unprotected (too large /
    // excluded / copy failed) — those are reported as skipped, never as success.
    for change in m.changes.iter().rev() {
        match change.kind.as_str() {
            "created" => {
                // v3.0.6 (D-02): undo deletes a creation only when the journal
                // can say WHERE it came from, and the rule is deliberately the
                // narrowest one that still honours the contract.
                //
                //   declared - a writer named this path while it was absent and
                //   then wrote it (apply_patch, write_file, delete_file, ...).
                //
                //   observed - the file did not exist when a COMPLETE baseline
                //   enumerated its parent, appeared while the call ran inside
                //   the directory the call itself runs in, its content is
                //   younger than that baseline, and the content hash recorded
                //   then still matches the bytes on disk now. All four are
                //   required, and undo re-checks the hash itself.
                //
                //   Why this is allowed to delete: the attribution boundary is
                //   the directory the tool runs in, so a file produced OUTSIDE
                //   it (the reported D-02 shape: command in sub/, Cargo.lock
                //   produced in the root) is never in the ledger at all. Inside
                //   the boundary, a file that was absent from a complete
                //   baseline and appeared during the call is the call's output
                //   - including a build byproduct, which is precisely what undo
                //   is asked to roll back.
                //
                //   Known residual: a file produced by something ELSE inside the
                //   same directory during the same window is indistinguishable
                //   from the command's own output without proof of authorship
                //   this product does not have. Pinned by
                //   `a_foreign_file_created_in_the_command_directory_is_reported`
                //   in tests/v306_journal_scope.rs and accepted in ADR-0002.
                let provenance = change.provenance();
                if provenance != "declared" && provenance != "observed" {
                    skipped += 1;
                    not_deleted.push(format!(
                        "{} ({})",
                        change.path.display(),
                        if change.diff_note.trim().is_empty() {
                            "provenance not verified"
                        } else {
                            change.diff_note.trim()
                        }
                    ));
                    continue;
                }
                if provenance == "observed" {
                    // The bytes must still be the ones the journal recorded, and
                    // the record must EXIST: without a hash this entry cannot be
                    // verified, and an unverifiable creation is not deleted.
                    let Some(want) = change.content_hash.as_deref() else {
                        skipped += 1;
                        not_deleted.push(format!(
                            "{} (no content fingerprint was recorded, so it cannot be verified and is not deleted)",
                            change.path.display()
                        ));
                        continue;
                    };
                    {
                        match content_hash(&change.path) {
                            Some(now) if now == want => {}
                            Some(_) => {
                                skipped += 1;
                                not_deleted.push(format!(
                                    "{} (modified after creation, so it is not content left by this turn)",
                                    change.path.display()
                                ));
                                continue;
                            }
                            None => {
                                skipped += 1;
                                not_deleted.push(format!(
                                    "{} (the file is gone or unreadable, so its content cannot be verified)",
                                    change.path.display()
                                ));
                                continue;
                            }
                        }
                    }
                }
                match std::fs::remove_file(&change.path) {
                    Ok(()) => {
                        created_removed += 1;
                        if provenance == "observed" {
                            deleted_observed.push(change.path.display().to_string());
                        }
                    }
                    // v3.1.2 (P2-8): a file that is already gone is not a
                    // "new file removed". Counting NotFound inflated the undo
                    // report ("N new files removed") on every repeated undo.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        failures.push(format!("remove created {}: {e}", change.path.display()))
                    }
                }
            }
            "modified" | "deleted" => {
                let status = change.backup_status.as_str();
                let known_unprotected = change.backup_path.is_none()
                    && (m.unprotected.iter().any(|p| p == &change.path)
                        || matches!(
                            status,
                            "too_large"
                                | "excluded"
                                | "copy_failed"
                                | "metadata_failed"
                                | "not_a_file"
                        ));
                if known_unprotected {
                    skipped += 1;
                    continue;
                }
                // Already restored from the trash in step 1: these entries
                // describe the same change (the writer reported the trash copy
                // as the backup) and owe nothing more. Treating them as a
                // missing backup would fail an undo that actually worked.
                let trash_already_restored = change
                    .backup_path
                    .as_ref()
                    .map(|bk| {
                        moved_trash
                            .iter()
                            .any(|p| crate::path_policy::same_file(p, bk))
                    })
                    .unwrap_or(false)
                    || (change.kind == "deleted"
                        && restored_from_trash
                            .iter()
                            .any(|p| crate::path_policy::same_file(p, &change.path)));
                if trash_already_restored {
                    restored += 1;
                    continue;
                }
                let Some(bk) = &change.backup_path else {
                    failures.push(format!(
                        "no backup recorded for {} (kind {})",
                        change.path.display(),
                        change.kind
                    ));
                    continue;
                };
                if !bk.exists() {
                    failures.push(format!(
                        "backup missing for {}: {}",
                        change.path.display(),
                        bk.display()
                    ));
                    continue;
                }
                if let Some(parent) = change.path.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        failures.push(format!("create parent for {}: {e}", change.path.display()));
                        continue;
                    }
                }
                match std::fs::copy(bk, &change.path) {
                    Ok(_) => restored += 1,
                    Err(e) => failures.push(format!("restore {}: {e}", change.path.display())),
                }
            }
            _ => {}
        }
    }

    // Only a fully successful (or explicitly-skipped) undo is marked applied.
    if failures.is_empty() {
        m.applied = true;
    }
    if let Err(e) = save_manifest(&m) {
        return Err(anyhow::anyhow!(
            "undo {} but could not persist manifest: {e}",
            if failures.is_empty() {
                "succeeded"
            } else {
                "partially failed"
            }
        ));
    }

    if !failures.is_empty() {
        return Err(anyhow::anyhow!(
            "undo incomplete for task {task_id}: {} restored, {} new files removed, {} skipped, {} failure(s). \
             The task remains retryable. Failures: {}",
            restored,
            created_removed,
            skipped,
            failures.len(),
            failures.join("; ")
        ));
    }

    let trunc = if m.snapshot_truncated {
        " [warning: snapshot was truncated at the snapshot file cap; some changes are not undoable]"
    } else {
        ""
    };
    let refused = if not_deleted.is_empty() {
        String::new()
    } else {
        format!(" [not deleted: {}]", not_deleted.join("; "))
    };
    let observed = if deleted_observed.is_empty() {
        String::new()
    } else {
        format!(
            " [deleted by fingerprint: {}] (these files were attributed to this turn by the observation channel: baseline complete, inside the command's working directory, appeared within the window, content fingerprint matched; if a same-named file was written elsewhere at the same time, this ledger cannot tell them apart)",
            deleted_observed.join("; ")
        )
    };
    Ok(format!(
        "undo complete: {restored} restored, {created_removed} new files removed, {skipped} unprotected skipped{trunc}{refused}{observed}"
    ))
}

/// P10 task 7: undo a single file change within a task's manifest. `path` must
/// match a change entry (created -> remove; modified/deleted -> restore backup).
pub fn apply_undo_file(task_id: &str, path: &str) -> anyhow::Result<String> {
    let m = load_manifest(task_id)?;
    let target = std::path::PathBuf::from(path);
    let mut done = 0usize;
    let mut failure: Option<String> = None;
    let mut moved_trash: Vec<PathBuf> = Vec::new();
    // Trashed files: restore if original path matches.
    for t in m.trashed.iter() {
        if t.original_path == target {
            if !t.trash_path.exists() {
                if t.original_path.exists() {
                    // v3.0.10 (core hunt III): same retry rule as apply_undo —
                    // an earlier partial undo already moved it back.
                    done += 1;
                    moved_trash.push(t.trash_path.clone());
                    continue;
                }
                failure = Some(format!("trash missing for {}", t.trash_path.display()));
                continue;
            }
            if let Some(parent) = t.original_path.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    failure = Some(format!(
                        "create parent for {}: {e}",
                        t.original_path.display()
                    ));
                    continue;
                }
            }
            match move_path(&t.trash_path, &t.original_path) {
                Ok(()) => {
                    done += 1;
                    moved_trash.push(t.trash_path.clone());
                }
                Err(e) => failure = Some(format!("restore {}: {e}", t.original_path.display())),
            }
        }
    }
    for change in m.changes.iter() {
        if change.path != target {
            continue;
        }
        match change.kind.as_str() {
            "created" => {
                // v3.0.6 (D-02): the SAME rule as the whole-manifest undo -
                // one file is not a weaker promise than the whole turn. Only a
                // declared creation, or an observed one the journal can place
                // (complete baseline inside the call scope, content younger
                // than the baseline, bytes unchanged since), may be removed.
                let provenance = change.provenance();
                if provenance != "declared" && provenance != "observed" {
                    failure = Some(format!(
                        "{} has unverified provenance ({}); refusing to delete a file not created in this turn",
                        change.path.display(),
                        if change.diff_note.trim().is_empty() {
                            "baseline incomplete or content older than the window"
                        } else {
                            change.diff_note.trim()
                        }
                    ));
                    continue;
                }
                if provenance == "observed" {
                    let Some(want) = change.content_hash.as_deref() else {
                        failure = Some(format!(
                            "{} has no recorded content fingerprint and cannot be verified; refusing to delete",
                            change.path.display()
                        ));
                        continue;
                    };
                    if content_hash(&change.path).as_deref() != Some(want) {
                        failure = Some(format!(
                            "{} was modified after creation; refusing to delete",
                            change.path.display()
                        ));
                        continue;
                    }
                }
                match std::fs::remove_file(&change.path) {
                    Ok(()) => done += 1,
                    // v3.1.2 (P2-8 sibling): already absent is not a removal.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        failure = Some(format!("remove created {}: {e}", change.path.display()))
                    }
                }
            }
            "modified" | "deleted" => {
                if change
                    .backup_path
                    .as_ref()
                    .map(|bk| {
                        moved_trash
                            .iter()
                            .any(|p| crate::path_policy::same_file(p, bk))
                    })
                    .unwrap_or(false)
                {
                    // The trash copy this entry points at has just been moved
                    // back: the change is already undone.
                    done += 1;
                    continue;
                }
                let Some(bk) = &change.backup_path else {
                    failure = Some(format!("no backup recorded for {}", change.path.display()));
                    continue;
                };
                if !bk.exists() {
                    failure = Some(format!(
                        "backup missing for {}: {}",
                        change.path.display(),
                        bk.display()
                    ));
                    continue;
                }
                if let Some(parent) = change.path.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        failure = Some(format!("create parent for {}: {e}", change.path.display()));
                        continue;
                    }
                }
                match std::fs::copy(bk, &change.path) {
                    Ok(_) => done += 1,
                    Err(e) => failure = Some(format!("restore {}: {e}", change.path.display())),
                }
            }
            _ => {}
        }
    }
    if let Some(e) = failure {
        return Err(anyhow::anyhow!(
            "undo failed for {path} in task {task_id}: {e}"
        ));
    }
    if done == 0 {
        return Err(anyhow::anyhow!(
            "no undoable change found for {path} in task {task_id}"
        ));
    }
    save_manifest(&m)?;
    Ok(format!("undo complete: {path}"))
}
