use super::*;

fn with_data_dir<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
    let prev = std::env::var("CLOSE_CODE_DATA_DIR").ok();
    std::env::set_var("CLOSE_CODE_DATA_DIR", dir);
    let out = f();
    match prev {
        Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
        None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
    }
    out
}

/// v3.1.2 (P2-8): a created entry whose file no longer exists was counted
/// as "removed" in the undo summary.
#[test]
fn p2_8_undo_does_not_count_an_already_missing_created_file_as_removed() {
    let _g = crate::test_support::lock_env();
    let root = std::env::temp_dir().join(format!("close_v312_p28_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let tid = format!("p28-{}", std::process::id());
    let summary = with_data_dir(&root, || {
        let missing = root.join("never-there.txt");
        let mut m = UndoManifest::create(&tid);
        m.changes.push(FileChange {
            path: missing,
            kind: "created".into(),
            origin: "declared".into(),
            backup_status: "new_file".into(),
            ..Default::default()
        });
        save_manifest(&m).unwrap();
        apply_undo(&tid).unwrap()
    });
    assert!(
        summary.contains("0 new files removed"),
        "an already-missing created file was counted as removed: {summary}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// v3.1.2 (P2-10): the truncation banner had mojibake and promised a saved
/// path even when the write failed.
#[test]
fn p2_10_truncation_banner_is_plain_and_does_not_claim_a_failed_save() {
    let _g = crate::test_support::lock_env();
    let root = std::env::temp_dir().join(format!("close_v312_p210_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut big = String::new();
    for i in 0..2100 {
        big.push_str(&format!("line-{i:04}\n"));
    }
    let ok = with_data_dir(&root, || maybe_truncate_output(&big, "v312p210ok"));
    assert!(
        ok.contains("first 25 / last 25 lines"),
        "banner missing/wrong: {ok}"
    );
    assert!(
        !ok.contains('\u{fffd}'),
        "replacement character in banner: {ok}"
    );
    assert!(
        !ok.contains("\\u{6fb6}"),
        "escaped mojibake in banner: {ok}"
    );
    assert!(
        ok.contains("was saved to"),
        "a real save must still name the path: {ok}"
    );

    // A regular file where the data root should be its parent makes the
    // truncation directory impossible to create.
    let blocked = root.join("blocked");
    std::fs::write(&blocked, "x").unwrap();
    let failed = with_data_dir(&blocked, || maybe_truncate_output(&big, "v312p210fail"));
    assert!(
        failed.contains("could NOT be saved"),
        "a failed save must say so: {failed}"
    );
    assert!(
        !failed.contains("was saved to"),
        "a failed save was reported as saved: {failed}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
