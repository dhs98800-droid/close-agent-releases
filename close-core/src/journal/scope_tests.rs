use super::*;

fn ws(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("close-journal-scope-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_index_is_recursive_and_prunes_build_trees() {
    let _g = crate::test_support::lock_env();
    let dir = ws("recursive");
    std::fs::create_dir_all(dir.join("sub").join("deep")).unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("a.rs"), "a").unwrap();
    std::fs::write(dir.join("sub").join("b.rs"), "b").unwrap();
    std::fs::write(dir.join("sub").join("deep").join("c.rs"), "c").unwrap();
    std::fs::write(dir.join("target").join("huge.bin"), "x").unwrap();

    let idx = index_tree(&[dir.clone()]);
    assert!(idx.complete, "a full walk is a complete picture");
    let names: Vec<String> = idx
        .files
        .keys()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    for want in ["a.rs", "b.rs", "c.rs"] {
        assert!(names.iter().any(|n| n == want), "{want} missing: {names:?}");
    }
    assert!(
        !names.iter().any(|n| n == "huge.bin"),
        "a build tree must not be walked: {names:?}"
    );
    assert!(
        idx.dirs.contains(&dir.join("sub").join("deep")),
        "nested dirs are seen"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file the project declares generated is not part of the user's change
/// set. `cargo test` creating `Cargo.lock` used to be recorded as a file the
/// AGENT created, so `undo` offered to delete it while the source edit that
/// mattered was missing — and the ledger was noisy enough that a scenario
/// asking for exactly one change could never pass.
#[test]
fn the_index_honours_the_projects_own_gitignore() {
    let _g = crate::test_support::lock_env();
    let dir = ws("gitignore");
    std::fs::write(dir.join(".gitignore"), "/target\n/Cargo.lock\n*.tmp\n").unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "keep").unwrap();
    std::fs::write(dir.join("Cargo.lock"), "generated").unwrap();
    std::fs::write(dir.join("scratch.tmp"), "scratch").unwrap();

    let idx = index_tree(&[dir.clone()]);
    let names: Vec<String> = idx
        .files
        .keys()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert!(
        names.iter().any(|n| n == "lib.rs"),
        "a real source file stays: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == ".gitignore"),
        "the rules file is a normal file"
    );
    assert!(
        !names.iter().any(|n| n == "Cargo.lock"),
        "Cargo.lock is declared generated: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "scratch.tmp"),
        "* .tmp is declared generated: {names:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The observed channel can only be undoable if the BEFORE walk kept the
/// bytes, because the path is unknown until after the change.
#[test]
fn a_before_index_keeps_the_bytes_the_undo_needs() {
    let _g = crate::test_support::lock_env();
    let dir = ws("preimage");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "sum -= *v;\n").unwrap();

    let before = index_tree_with_pre_images(&[dir.clone()]);
    assert_eq!(
        before
            .pre_images
            .get(&dir.join("src/lib.rs"))
            .map(|b| b.as_slice()),
        Some(&b"sum -= *v;\n"[..]),
        "the before index must hold the bytes a shell edit is about to replace"
    );
    // A plain metadata walk stays cheap: no bytes are read at all.
    let plain = index_tree(&[dir.clone()]);
    assert!(
        plain.pre_images.is_empty(),
        "the default walk reads no content"
    );

    // And the captured bytes become a pre-image undo can find by name.
    let task = format!("preimage-task-{}", std::process::id());
    let stored = store_pre_image_bytes(
        &task,
        &dir.join("src/lib.rs"),
        before.pre_images.get(&dir.join("src/lib.rs")).unwrap(),
    )
    .expect("writing a captured pre-image must succeed");
    assert_eq!(
        std::fs::read(&stored).unwrap(),
        b"sum -= *v;\n",
        "undo restores from this file, so it must hold the original bytes"
    );
    assert_eq!(
        existing_pre_image(&task, &dir.join("src/lib.rs")).as_deref(),
        Some(stored.as_path()),
        "undo looks the pre-image up by this exact name"
    );
    let _ = std::fs::remove_dir_all(journal_dir(&task));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_capped_walk_is_marked_incomplete() {
    let _g = crate::test_support::lock_env();
    let dir = ws("capped");
    for i in 0..6 {
        std::fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
    }
    std::env::set_var("CLOSE_JOURNAL_MAX_INDEX_ENTRIES", "2");
    let idx = index_tree(&[dir.clone()]);
    std::env::remove_var("CLOSE_JOURNAL_MAX_INDEX_ENTRIES");

    assert!(idx.truncated, "the cap was hit");
    assert!(
        !idx.complete,
        "a walk that stopped early is NOT a complete picture"
    );
    assert!(
        idx.files.len() <= 2,
        "kept within the cap: {}",
        idx.files.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// The attestation compares the file mtime against the walk's start stamp; a
// coarser filesystem clock on the runner reads as "written before the walk".
#[cfg(unix)]

#[test]
fn a_creation_is_attested_only_against_a_complete_baseline() {
    let _g = crate::test_support::lock_env();
    let dir = ws("attest");
    let before = index_tree(&[dir.clone()]);
    std::fs::write(dir.join("new.txt"), "hello").unwrap();
    let after = index_tree(&[dir.clone()]);

    let changes = diff_index(&before, &after);
    let created = changes
        .iter()
        .find(|c| c.kind == "created")
        .expect("the new file is a creation");
    assert!(created.attested, "a complete baseline attests it");
    assert!(created.why.is_empty());

    // The same delta against a baseline that stopped early proves nothing:
    // this is the shape that used to delete a file the agent never made.
    let mut weak = before.clone();
    weak.complete = false;
    let changes = diff_index(&weak, &after);
    let created = changes
        .iter()
        .find(|c| c.kind == "created")
        .expect("created");
    assert!(
        !created.attested,
        "an incomplete baseline must NOT attest a creation"
    );
    assert!(
        created.why.contains("基线"),
        "the reason must be sayable: {} ",
        created.why
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn content_older_than_the_baseline_is_not_attested_as_created() {
    let dir = ws("old-content");
    let mut before = TreeIndex::default();
    before.complete = true;
    before.dirs.insert(dir.clone());
    // A baseline that started AFTER the file content was written: the file
    // was moved or renamed in, it was not written by the call.
    before.started_ms = now_ms() + 60_000;
    std::fs::write(dir.join("moved.txt"), "x").unwrap();
    let after = index_tree(&[dir.clone()]);
    let created = diff_index(&before, &after)
        .into_iter()
        .find(|c| c.kind == "created")
        .expect("created");
    assert!(
        !created.attested,
        "older content is not a creation of this window"
    );
    assert!(created.why.contains("早于基线"), "{}", created.why);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_recorder_captures_every_declared_write() {
    let _g = crate::test_support::lock_env();
    let dir = ws("recorder");
    let jdir = dir.join("journal");
    let existing = dir.join("exists.txt");
    std::fs::write(&existing, "original").unwrap();
    let fresh = dir.join("brand-new.txt");

    begin_call_writes();
    let pre = pre_image_at("task-rec", &[existing.clone(), fresh.clone()], &jdir);
    assert!(pre.is_clean());
    let writes = take_call_writes();

    assert_eq!(writes.len(), 2, "one entry per declared path: {writes:?}");
    let old = writes
        .iter()
        .find(|w| w.path == existing)
        .expect("existing");
    assert!(old.existed, "the file existed before the write");
    assert!(old.backup.as_ref().map(|b| b.is_file()).unwrap_or(false));
    let new = writes.iter().find(|w| w.path == fresh).expect("new");
    assert!(!new.existed, "the writer created it");
    assert!(new.backup.is_none());
    // Draining twice must not resurrect anything.
    assert!(take_call_writes().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn seed_manifest(tid: &str, change: FileChange) {
    let mut m = UndoManifest::create(tid);
    m.changes.push(change);
    save_manifest(&m).unwrap();
}

#[test]
fn undo_removes_a_declared_creation() {
    let _g = crate::test_support::lock_env();
    let dir = ws("undo-declared");
    let tid = format!("undo-declared-{}", std::process::id());
    let file = dir.join("made.txt");
    std::fs::write(&file, "made by the agent").unwrap();
    seed_manifest(
        &tid,
        FileChange {
            path: file.clone(),
            kind: "created".into(),
            origin: "declared".into(),
            backup_status: "new_file".into(),
            ..Default::default()
        },
    );
    let summary = apply_undo(&tid).expect("undo runs");
    assert!(!file.exists(), "a declared creation is removed: {summary}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

#[test]
fn undo_refuses_an_unattested_creation_and_says_so() {
    let _g = crate::test_support::lock_env();
    let dir = ws("undo-unattested");
    let tid = format!("undo-unattested-{}", std::process::id());
    let file = dir.join("Cargo.lock");
    std::fs::write(&file, "# not mine").unwrap();
    seed_manifest(
        &tid,
        FileChange {
            path: file.clone(),
            kind: "created".into(),
            origin: "observed_unattested".into(),
            backup_status: "unattested".into(),
            diff_note: "基线快照不完整".into(),
            ..Default::default()
        },
    );
    let summary = apply_undo(&tid).expect("undo runs");
    assert!(
        file.exists(),
        "D-02: undo must never delete a file whose creation it cannot prove ({summary})"
    );
    assert!(
        summary.contains("未删除"),
        "the refusal is visible: {summary}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

#[test]
fn undo_refuses_a_created_file_that_changed_since() {
    let _g = crate::test_support::lock_env();
    let dir = ws("undo-edited");
    let tid = format!("undo-edited-{}", std::process::id());
    let file = dir.join("note.txt");
    std::fs::write(&file, "the agent wrote this").unwrap();
    let recorded = content_hash(&file).expect("hash");
    // The user edits it afterwards: the bytes are now their work.
    std::fs::write(&file, "the user rewrote this").unwrap();
    seed_manifest(
        &tid,
        FileChange {
            path: file.clone(),
            kind: "created".into(),
            origin: "observed".into(),
            backup_status: "new_file".into(),
            content_hash: Some(recorded),
            ..Default::default()
        },
    );
    let summary = apply_undo(&tid).expect("undo runs");
    assert!(file.exists(), "the user edit survives: {summary}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "the user rewrote this"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

/// v3.0.6 (D-02): the rule this pins is narrow on purpose.
///
/// An `observed` creation is deletable only when the journal recorded BOTH
/// where it looked and what it saw (a content hash), and the bytes are still
/// those bytes. An entry that carries no hash cannot be verified at undo
/// time, so it is reported and left on disk - the same refusal as an
/// unattested change. (This replaces a 3.0.5-in-progress test that pinned
/// "observed is never deletable": that rule cannot coexist with the
/// contract that a file a shell command created inside its own working
/// directory is undone by undo, and the scope boundary - not the mere fact
/// of having observed - is what separates that file from a foreign one.)
#[test]
fn undo_refuses_an_observed_creation_it_cannot_verify() {
    let _g = crate::test_support::lock_env();
    let dir = ws("undo-nohash");
    let tid = format!("undo-nohash-{}", std::process::id());
    let file = dir.join("script-out.txt");
    std::fs::write(&file, "written by the command").unwrap();
    seed_manifest(
        &tid,
        FileChange {
            path: file.clone(),
            kind: "created".into(),
            origin: "observed".into(),
            backup_status: "new_file".into(),
            // No content hash: nothing to verify against.
            ..Default::default()
        },
    );
    let summary = apply_undo(&tid).expect("undo runs");
    assert!(
        file.exists(),
        "an unverifiable creation is not this journal's to delete: {summary}"
    );
    assert!(
        summary.contains("未删除"),
        "the refusal must be visible in the summary: {summary}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal_dir(&tid));
}

/// v3.0.6 (P0-B): a credential is masked WHOLE. The old pattern masked the
/// first word after the separator, so a bearer token stayed in clear on a
/// line that then looked redacted.
#[test]
fn redaction_consumes_the_whole_credential() {
    let before = [
        "Authorization: Bearer abcdefghijklmnop123456",
        "proxy-authorization: Basic Zm9vOmJhcg==",
        "{\"api_key\": \"sk-live-0123456789abcdef\"}",
        "GET /v1/x?access_token=s3cr3t-value-here HTTP/1.1",
        "password= hunter2",
    ]
    .join("\n");
    let after = redact_secrets(&before);
    println!("[redact] BEFORE:\n{before}");
    println!("[redact] AFTER:\n{after}");
    for secret in [
        "abcdefghijklmnop123456",
        "Zm9vOmJhcg==",
        "sk-live-0123456789abcdef",
        "s3cr3t-value-here",
        "hunter2",
    ] {
        assert!(
            !after.contains(secret),
            "the credential {secret} survived redaction:\n{after}"
        );
    }
    assert!(after.contains("***REDACTED***"), "{after}");
    // The field NAME survives, so the log still says what was stripped.
    assert!(after.to_lowercase().contains("authorization"), "{after}");
    // Plain prose is untouched.
    let prose = "hello world, this is fine = ok";
    assert_eq!(redact_secrets(prose), prose);
}

/// v3.0.6 (P0-A): the pre-image is only usable when its bytes are complete.
/// A half-written copy must never carry the name undo reads.
#[test]
fn a_partial_copy_never_becomes_the_pre_image() {
    let _g = crate::test_support::lock_env();
    let dir = ws("preimage-part");
    let jdir = dir.join("journal");
    let src = dir.join("a.txt");
    let body = "the original bytes, complete";
    std::fs::write(&src, body).unwrap();

    // Simulate a crashed copy: a .part file with the same name shape.
    std::fs::create_dir_all(&jdir).unwrap();
    let name = backup_name_for(&src).expect("name");
    std::fs::write(
        jdir.join(format!("{name}.{}.part", std::process::id())),
        "trunc",
    )
    .unwrap();

    let backup = backup_file_once(&src, &jdir).expect("a complete copy");
    assert_eq!(
        std::fs::read_to_string(&backup).unwrap(),
        body,
        "the pre-image must hold every byte of the original"
    );
    assert!(
        !jdir
            .join(format!("{name}.{}.part", std::process::id()))
            .exists(),
        "no partial file is left behind"
    );

    // A source that cannot be read produces NO pre-image at all, rather
    // than an empty file that would later be restored as the original.
    let missing = dir.join("gone.txt");
    assert!(backup_file_once(&missing, &jdir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn exec_scope_is_the_directory_the_command_runs_in() {
    let cwd = PathBuf::from("/tmp/ws");
    let inner = exec_scope_dirs("run_shell", &serde_json::json!({"command":"ls"}), &cwd)
        .expect("run_shell is opaque");
    assert_eq!(inner, vec![cwd.clone()]);
    let sub = exec_scope_dirs(
        "run_shell",
        &serde_json::json!({"command":"ls","dir":"sub"}),
        &cwd,
    )
    .expect("scope");
    assert_eq!(sub, vec![cwd.join("sub")]);
    assert!(
        exec_scope_dirs("write_file", &serde_json::json!({"path":"a"}), &cwd).is_none(),
        "a tool that declares its writes needs no walk"
    );
}

#[test]
fn p1_3_marker_mention_does_not_skip_truncation_or_redaction() {
    let mut big = String::new();
    for i in 0..2100 {
        big.push_str(&format!(
            "[IMAGE_DATA] mention {i:04} sk-live1234567890abc\n"
        ));
    }
    let out = maybe_truncate_output(&big, "p1-3-marker-trunc");
    assert!(
        out.contains("[Truncated:"),
        "a marker mention must not disable truncation"
    );
    assert!(
        !out.contains("sk-live1234567890abc"),
        "a marker mention must not bypass redact_secrets"
    );
    let saved = truncations_dir().join("p1-3-marker-trunc.txt");
    let _ = std::fs::remove_file(&saved);

    let small = "[IMAGE_DATA] source line\nAuthorization: Bearer sk-live1234567890abc\n";
    let out = maybe_truncate_output(small, "p1-3-marker-redact");
    assert!(
        !out.contains("sk-live1234567890abc"),
        "secret leaked: {out}"
    );
    assert!(out.contains("REDACTED"), "secret must be masked: {out}");
}

#[test]
fn p1_3_real_inline_payload_still_passes_through_whole() {
    let payload = format!(
        "[IMAGE_DATA]data:image/png;base64,{}[/IMAGE_DATA]",
        "QUJD".repeat(4000)
    );
    let out = maybe_truncate_output(&payload, "p1-3-real-payload");
    assert_eq!(out, payload, "a real attachment must not be cut or mutated");
}

#[test]
fn p1_4_corrupt_manifest_is_never_replaced_with_an_empty_one() {
    let dir = std::env::temp_dir().join(format!(
        "close_journal_p1_4_preimage_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("victim.txt");
    std::fs::write(&target, "original").unwrap();
    let jdir = dir.join("journal");
    std::fs::create_dir_all(&jdir).unwrap();
    let manifest_path = jdir.join("manifest.json");
    let corrupt = b"{ this is not a valid manifest";
    std::fs::write(&manifest_path, corrupt).unwrap();

    let report = pre_image_at("t-corrupt", &[target.clone()], &jdir);
    assert_eq!(
        std::fs::read(&manifest_path).unwrap(),
        corrupt,
        "a manifest that could not be read must never be overwritten"
    );
    assert!(
        report.backups.is_empty(),
        "nothing unindexed may claim recoverability"
    );
    assert!(
        report
            .unprotected
            .iter()
            .any(|(p, why)| p == &target && why.contains("manifest_read_failed")),
        "target must be reported unprotected with the read failure: {:?}",
        report.unprotected
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn p1_4_corrupt_manifest_makes_record_calls_fail_without_overwrite() {
    let _g = crate::test_support::lock_env();
    let dir =
        std::env::temp_dir().join(format!("close_journal_p1_4_record_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let prev = std::env::var("CLOSE_CODE_DATA_DIR").ok();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    let tid = format!("p1-4-rec-{}", std::process::id());
    let jdir = journal_dir(&tid);
    std::fs::create_dir_all(&jdir).unwrap();
    let manifest_path = jdir.join("manifest.json");
    let corrupt = b"{ not json";
    std::fs::write(&manifest_path, corrupt).unwrap();

    let original = dir.join("orig.txt");
    let trash = dir.join("trashcopy");
    std::fs::write(&original, "x").unwrap();
    std::fs::write(&trash, "x").unwrap();
    let err = record_trash(&tid, &original, &trash)
        .expect_err("record_trash must surface a manifest read failure");
    assert!(!err.to_string().is_empty());
    assert_eq!(std::fs::read(&manifest_path).unwrap(), corrupt);

    let created = dir.join("created.txt");
    let err = record_created(&tid, &created)
        .expect_err("record_created must surface a manifest read failure");
    assert!(!err.to_string().is_empty());
    assert_eq!(std::fs::read(&manifest_path).unwrap(), corrupt);

    if let Some(prev) = prev {
        std::env::set_var("CLOSE_CODE_DATA_DIR", prev);
    } else {
        std::env::remove_var("CLOSE_CODE_DATA_DIR");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
