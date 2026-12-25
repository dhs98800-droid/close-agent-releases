use super::*;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("close_journal_test_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn data_root_is_outside_workspace() {
    let _g = crate::test_support::lock_env();
    let root = data_root();
    assert!(
        !root.to_string_lossy().contains("Default Project"),
        "must not live in workspace"
    );
}

#[test]
fn truncation_is_passthrough_below_threshold() {
    let out = maybe_truncate_output("short\noutput\n", "t1");
    assert_eq!(
        out, "short\noutput\n",
        "small output must pass through unchanged"
    );
}

#[test]
fn truncation_keeps_head_and_tail() {
    // 2100 lines -> over the 2000-line threshold; the preview must contain
    // the first AND last lines, plus the path marker.
    let mut big = String::new();
    for i in 0..2100 {
        big.push_str(&format!("line-{i:04}\n"));
    }
    let out = maybe_truncate_output(&big, "t2");
    assert!(out.contains("[Truncated:"), "must be marked: {out}");
    assert!(out.contains("line-0000"), "head must survive");
    assert!(out.contains("line-2099"), "tail must survive");
    assert!(
        out.contains("... ..."),
        "must show the head/tail gap marker"
    );
    assert!(
        out.contains("truncations"),
        "must mention the saved full file"
    );
    let saved = truncations_dir().join("t2.txt");
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        big,
        "full content saved"
    );
    let _ = std::fs::remove_file(&saved);
}

#[test]
fn truncation_clips_overlong_lines() {
    let mut line = "x".repeat(1000);
    line.push('\n');
    // 2100 single lines each 1000 chars — exceeds both budgets.
    let big = line.repeat(2100);
    let out = maybe_truncate_output(&big, "t3");
    assert!(
        out.contains("...<"),
        "long lines must be clipped in the preview"
    );
    let saved = truncations_dir().join("t3.txt");
    let _ = std::fs::remove_file(&saved);
}

#[test]
fn diff_detects_created_modified_deleted() {
    let before = DirSnapshot::default();
    let mut after = DirSnapshot::default();
    after.files.insert(
        PathBuf::from("/tmp/a.txt"),
        FileMeta {
            path: PathBuf::from("/tmp/a.txt"),
            size: 5,
            mtime_ms: 1,
        },
    );
    let changes = diff_snapshots(&before, &after);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, "created");

    // Delete: before has it, after doesn't.
    let mut before2 = DirSnapshot::default();
    before2.files.insert(
        PathBuf::from("/tmp/b.txt"),
        FileMeta {
            path: PathBuf::from("/tmp/b.txt"),
            size: 5,
            mtime_ms: 1,
        },
    );
    let changes2 = diff_snapshots(&before2, &DirSnapshot::default());
    assert_eq!(changes2.len(), 1);
    assert_eq!(changes2[0].kind, "deleted");
}

#[test]
fn trash_moves_file_into_app_data() {
    let dir = tmp_dir("trash");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "data").unwrap();
    let tid = format!("task-{}", std::process::id());

    let trash = trash_path(&victim, &tid).expect("trash should move");
    assert!(!victim.exists(), "original must be gone after trash");
    assert!(trash.exists(), "file should now live in trash");
    assert!(trash
        .to_string_lossy()
        .to_lowercase()
        .contains("close_trash"));

    // Cleanup.
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(trash_dir(&tid));
}

#[test]
fn undo_restores_deleted_file() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("undo");
    let victim = dir.join("keep.txt");
    std::fs::write(&victim, "original").unwrap();
    let tid = format!("undo-task-{}", std::process::id());
    let jdir = journal_dir(&tid);

    // Snapshot before (backs up the file), then delete it, diff, manifest.
    let before = snapshot_dir(&dir);
    let copies = backup_paths(std::slice::from_ref(&victim), &jdir);
    std::fs::remove_file(&victim).unwrap();
    let after = snapshot_dir(&dir);
    let mut changes = diff_snapshots(&before, &after);
    // Attach backup path to the deleted file.
    for c in changes.iter_mut() {
        if c.kind == "deleted" {
            c.backup_path = copies
                .iter()
                .find(|(p, _)| p == &c.path)
                .map(|(_, b)| b.clone());
        }
    }
    let mut m = UndoManifest::create(&tid);
    m.changes = changes;
    let _ = save_manifest(&m).unwrap();

    let summary = apply_undo(&tid).unwrap();
    assert!(
        victim.exists(),
        "deleted file should be restored: {summary}"
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

#[test]
fn undo_removes_created_file() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("undo_created");
    let tid = format!("undo-c-{}", std::process::id());

    let before = snapshot_dir(&dir);
    let newfile = dir.join("agent_new.txt");
    std::fs::write(&newfile, "created by agent").unwrap();
    let after = snapshot_dir(&dir);
    let changes = diff_snapshots(&before, &after);
    assert!(changes.iter().any(|c| c.kind == "created"));

    let mut m = UndoManifest::create(&tid);
    m.changes = changes;
    let _ = save_manifest(&m).unwrap();

    apply_undo(&tid).unwrap();
    assert!(!newfile.exists(), "created file should be removed by undo");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

#[test]
fn snapshot_500_files_is_fast() {
    let _g = crate::test_support::lock_env();
    // Benchmark for the final report: snapshotting a "desktop-scale"
    // directory (500 files) must be quick.
    let dir = tmp_dir("bench");
    for i in 0..500 {
        std::fs::write(
            dir.join(format!("f{i}.txt")),
            format!("content {i}").repeat(100),
        )
        .unwrap();
    }
    let t0 = std::time::Instant::now();
    let snap = snapshot_dir(&dir);
    let ms = t0.elapsed().as_millis();
    eprintln!(
        "[bench] snapshot_500_files: {ms}ms, files={}",
        snap.files.len()
    );
    assert_eq!(snap.files.len(), 500);
    assert!(ms < 5000, "snapshot of 500 files took {ms}ms (too slow)");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir("bench-task"));
}

#[test]
fn backup_is_deduplicated_and_excludes_binaries() {
    let _g = crate::test_support::lock_env();
    // The core anti-bloat rule: a file is backed up at most ONCE per task
    // (the FIRST pre-image wins), so repeated edits never duplicate it.
    let dir = tmp_dir("dedup");
    let victim = dir.join("f.txt");
    std::fs::write(&victim, "v1").unwrap();
    let tid = format!("dedup-{}", std::process::id());
    let jdir = journal_dir(&tid);

    let c1 = backup_paths(std::slice::from_ref(&victim), &jdir);
    assert_eq!(c1.len(), 1, "first backup captured");
    std::fs::write(&victim, "v2-longer-content").unwrap();
    let c2 = backup_paths(std::slice::from_ref(&victim), &jdir);
    assert_eq!(c2.len(), 1);
    assert_eq!(c1[0].1, c2[0].1, "same backup path reused (no new copy)");
    assert_eq!(
        std::fs::read_to_string(&c2[0].1).unwrap(),
        "v1",
        "pre-image must be the earliest version"
    );
    assert_eq!(
        std::fs::read_dir(&jdir).unwrap().count(),
        1,
        "exactly one backup file"
    );

    // Large/binary targets are never backed up.
    let dll = dir.join("x.dll");
    std::fs::write(&dll, "binary").unwrap();
    assert!(
        backup_paths(std::slice::from_ref(&dll), &jdir).is_empty(),
        ".dll excluded"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&jdir);
}

#[test]
fn undo_restores_overwritten_file() {
    let _g = crate::test_support::lock_env();
    // Overwrite (modified) -> undo restores the original content.
    let dir = tmp_dir("undo_modified");
    let victim = dir.join("data.txt");
    std::fs::write(&victim, "original content").unwrap();
    let tid = format!("undo-m-{}", std::process::id());
    let jdir = journal_dir(&tid);

    let before = snapshot_dir(&dir);
    let copies = backup_paths(std::slice::from_ref(&victim), &jdir);
    std::fs::write(&victim, "OVERWRITTEN by agent").unwrap();
    let after = snapshot_dir(&dir);
    let mut changes = diff_snapshots(&before, &after);
    for c in changes.iter_mut() {
        c.backup_path = copies
            .iter()
            .find(|(p, _)| p == &c.path)
            .map(|(_, b)| b.clone());
    }
    assert!(
        changes.iter().any(|c| c.kind == "modified"),
        "should detect modification"
    );

    let mut m = UndoManifest::create(&tid);
    m.changes = changes;
    let _ = save_manifest(&m).unwrap();
    let summary = apply_undo(&tid).unwrap();
    eprintln!("[undo] summary: {summary}");
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "original content",
        "overwritten file restored"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

#[test]
fn trash_and_undo_restores_across_paths() {
    let _g = crate::test_support::lock_env();
    // Cross-cwd undo: a file OUTSIDE the workspace is deleted via trash and
    // undo restores it (task 2 acceptance).
    let outside = std::env::temp_dir().join(format!("close_xcwd_{}", std::process::id()));
    std::fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("test_undo.txt");
    std::fs::write(&victim, "original").unwrap();
    let tid = format!("xcwd-{}", std::process::id());

    // Simulate delete_file: move to trash + record.
    let trash = trash_path(&victim, &tid).expect("trash move");
    assert!(!victim.exists(), "file must leave original location");
    record_trash(&tid, &victim, &trash).unwrap();

    // Undo restores it.
    apply_undo(&tid).unwrap();
    assert!(
        victim.exists(),
        "cross-cwd file must be restored after undo"
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");

    let _ = std::fs::remove_dir_all(&outside);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

#[test]
fn redact_secrets_masks_api_keys_and_tokens() {
    let src = "key=sk-abc1234567890xyz\nAuthorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abcdefghijklmnop\napi_key = mysecretkey123\npassword= hunter2\n";
    let out = redact_secrets(src);
    assert!(
        !out.contains("sk-abc1234567890xyz"),
        "API key leaked: {out}"
    );
    assert!(out.contains("REDACTED"), "must mark redaction: {out}");
    assert!(
        !out.contains("mysecretkey123"),
        "api_key value leaked: {out}"
    );
    assert!(!out.contains("hunter2"), "password leaked: {out}");
    // Normal text survives.
    let normal = "hello world, this is fine = ok";
    assert_eq!(redact_secrets(normal), normal);
}

// --- T1-4 / I2: rollback data must survive concurrent commits ---

/// The concurrency bug: committing task A must NOT delete task B's
/// journal/trash when B is a different conversation.
#[test]
fn commit_is_scoped_to_session_and_preserves_other_conversations() {
    let root = tmp_dir("scope_concurrent");
    let jr = root.join("close_journal");
    let tr = root.join("close_trash");
    for t in ["tA", "tB"] {
        std::fs::create_dir_all(jr.join(t)).unwrap();
        std::fs::create_dir_all(tr.join(t)).unwrap();
        std::fs::write(jr.join(t).join("manifest.json"), b"{}").unwrap();
        std::fs::write(tr.join(t).join("file.bak"), b"original").unwrap();
    }
    set_task_session("tA", "session-A");
    set_task_session("tB", "session-B");

    commit_session_others_at(&root, "session-A", "tA");

    assert!(
        jr.join("tB").join("manifest.json").is_file(),
        "B journal must survive commit of A"
    );
    assert!(
        tr.join("tB").join("file.bak").is_file(),
        "B trash must survive commit of A"
    );
    assert!(jr.join("tA").is_dir(), "the kept task stays");
}

#[test]
fn commit_prunes_previous_turn_within_same_session() {
    let root = tmp_dir("scope_same");
    let jr = root.join("close_journal");
    for t in ["old", "new"] {
        std::fs::create_dir_all(jr.join(t)).unwrap();
        std::fs::write(jr.join(t).join("manifest.json"), b"{}").unwrap();
        set_task_session(t, "s1");
    }
    commit_session_others_at(&root, "s1", "new");
    assert!(
        !jr.join("old").exists(),
        "previous turn of the same session is committed"
    );
    assert!(jr.join("new").exists(), "current turn is kept");
}

#[test]
fn large_file_is_reported_as_unprotected_with_reason() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("large_protect");
    let jdir = dir.join("journal");
    let big = dir.join("big.txt");
    std::fs::write(&big, vec![0u8; (MAX_JOURNAL_FILE_BYTES + 1) as usize]).unwrap();
    let report = backup_paths_report_detailed(std::slice::from_ref(&big), &jdir);
    assert!(report.backups.is_empty());
    assert_eq!(report.unprotected.len(), 1);
    assert_eq!(report.unprotected[0].1, "too_large");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_copy_failure_is_reported_not_silently_unprotected() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("backup_fail");
    let victim = dir.join("a.txt");
    std::fs::write(&victim, "data").unwrap();
    // Make the journal path a FILE so create_dir_all/copy must fail.
    let journal_path = dir.join("journal_is_a_file");
    std::fs::write(&journal_path, "x").unwrap();
    let report = backup_paths_report_detailed(std::slice::from_ref(&victim), &journal_path);
    assert!(report.backups.is_empty());
    assert_eq!(report.unprotected.len(), 1);
    assert_eq!(report.unprotected[0].1, "copy_failed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_marks_truncation_after_file_limit() {
    let dir = tmp_dir("snapshot_trunc");
    for i in 0..(MAX_SNAPSHOT_FILES + 3) {
        std::fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
    }
    let snap = snapshot_dir(&dir);
    assert!(
        snap.truncated,
        "snapshot must flag the MAX_SNAPSHOT_FILES cap"
    );
    assert_eq!(snap.files.len(), MAX_SNAPSHOT_FILES);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_with_missing_backup_fails_and_stays_retryable() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("undo_missing");
    let target = dir.join("target.txt");
    std::fs::write(&target, "changed").unwrap();
    let tid = format!("undo-missing-{}", std::process::id());
    let jdir = journal_dir(&tid);
    let missing = jdir.join("missing.bak");
    let mut m = UndoManifest::create(&tid);
    m.changes.push(FileChange {
        path: target.clone(),
        kind: "modified".into(),
        backup_path: Some(missing.clone()),
        backup_status: "backed_up".into(),
        ..Default::default()
    });
    save_manifest(&m).unwrap();

    let err = apply_undo(&tid).unwrap_err().to_string();
    assert!(err.contains("backup missing"), "{err}");
    assert!(
        !load_manifest(&tid).unwrap().applied,
        "failed undo must remain retryable"
    );

    // Providing the backup allows a retry to succeed.
    std::fs::write(&missing, "original").unwrap();
    let summary = apply_undo(&tid).unwrap();
    assert!(summary.contains("1 restored"), "{summary}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&jdir);
}

/// v3.0.10 (core hunt III): an undo that fails AFTER restoring the trash
/// stays retryable — but the retry saw the trash path gone and failed with
/// "trash missing" forever, even though the original was already back.
#[test]
fn undo_retries_after_a_partial_failure_restored_the_trash() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("undo_retry_trash");
    let victim = dir.join("victim.txt");
    let other = dir.join("other.txt");
    std::fs::write(&other, "changed").unwrap();
    let tid = format!("undo-retry-trash-{}", std::process::id());
    let jdir = journal_dir(&tid);
    std::fs::create_dir_all(&jdir).unwrap();
    let trash = jdir.join("victim.trash");
    std::fs::write(&trash, "original").unwrap();
    let missing = jdir.join("missing.bak");
    let mut m = UndoManifest::create(&tid);
    m.trashed.push(TrashEntry {
        original_path: victim.clone(),
        trash_path: trash.clone(),
    });
    m.changes.push(FileChange {
        path: other.clone(),
        kind: "modified".into(),
        backup_path: Some(missing.clone()),
        backup_status: "backed_up".into(),
        ..Default::default()
    });
    save_manifest(&m).unwrap();

    let err = apply_undo(&tid).unwrap_err().to_string();
    assert!(err.contains("backup missing"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "original",
        "trash was already restored before the failure"
    );

    std::fs::write(&missing, "original-other").unwrap();
    let summary =
        apply_undo(&tid).expect("the retry must finish, not fail on the already-restored trash");
    assert!(summary.contains("undo complete"), "{summary}");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "original-other");
    assert!(
        load_manifest(&tid).unwrap().applied,
        "a fully successful retry is marked applied"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&jdir);
}

/// Same family: apply_undo_file had the identical trash-missing rule.
#[test]
fn undo_file_retries_after_a_partial_failure_restored_the_trash() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("undo_file_retry_trash");
    let victim = dir.join("victim.txt");
    let tid = format!("undo-file-retry-trash-{}", std::process::id());
    let jdir = journal_dir(&tid);
    std::fs::create_dir_all(&jdir).unwrap();
    let trash = jdir.join("victim.trash");
    std::fs::write(&trash, "original").unwrap();
    let missing = jdir.join("missing.bak");
    let mut m = UndoManifest::create(&tid);
    m.trashed.push(TrashEntry {
        original_path: victim.clone(),
        trash_path: trash.clone(),
    });
    m.changes.push(FileChange {
        path: victim.clone(),
        kind: "modified".into(),
        backup_path: Some(missing.clone()),
        backup_status: "backed_up".into(),
        ..Default::default()
    });
    save_manifest(&m).unwrap();

    let err = apply_undo_file(&tid, victim.to_str().unwrap())
        .unwrap_err()
        .to_string();
    assert!(err.contains("backup missing"), "{err}");
    std::fs::write(&missing, "original-from-backup").unwrap();
    let summary = apply_undo_file(&tid, victim.to_str().unwrap())
        .expect("the retry must finish, not fail on the already-restored trash");
    assert!(summary.contains("undo complete"), "{summary}");
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "original-from-backup"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&jdir);
}

#[test]
fn undo_reports_unprotected_instead_of_false_completion() {
    let _g = crate::test_support::lock_env();
    let dir = tmp_dir("undo_unprot");
    let target = dir.join("huge.bin");
    std::fs::write(&target, "changed").unwrap();
    let tid = format!("undo-unprot-{}", std::process::id());
    let jdir = journal_dir(&tid);
    let mut m = UndoManifest::create(&tid);
    m.changes.push(FileChange {
        path: target.clone(),
        kind: "modified".into(),
        backup_path: None,
        backup_status: "too_large".into(),
        ..Default::default()
    });
    m.unprotected.push(target.clone());
    m.snapshot_truncated = true;
    save_manifest(&m).unwrap();
    let summary = apply_undo(&tid).unwrap();
    assert!(summary.contains("1 unprotected skipped"), "{summary}");
    assert!(summary.contains("snapshot was truncated"), "{summary}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "changed");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&jdir);
}

#[test]
fn commit_others_never_deletes_unrecorded_other_tasks() {
    let root = tmp_dir("scope_unrec");
    let jr = root.join("close_journal");
    std::fs::create_dir_all(jr.join("A")).unwrap();
    std::fs::create_dir_all(jr.join("B")).unwrap();
    // No session recorded: keep's session defaults to its own id, which no
    // other task dir can match, so nothing else is pruned.
    let session = task_session("A").unwrap_or_else(|| "A".to_string());
    commit_session_others_at(&root, &session, "A");
    assert!(
        jr.join("B").exists(),
        "unrecorded unrelated task must survive commit"
    );
    assert!(jr.join("A").exists());
}
