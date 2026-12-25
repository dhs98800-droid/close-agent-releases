//! Acceptance test for audit BUG-01: a restart must not destroy another
//! conversation's rollback data, and the undo store must stay pair-consistent.
//!
//! Before 1.0.95 the GUI called a global `prune_all_but_latest()` at startup
//! which kept only the single most-recently-modified directory (across every
//! conversation) and walked the two halves of the store in two independent
//! passes. Two conversations with pending rollbacks therefore lost one of them,
//! and the surviving halves could belong to different tasks — which makes undo
//! impossible, because it needs both.
//!
//! Each task here changes one file (backed up into the store half) and deletes
//! another (moved into the trash half), so a rollback genuinely needs BOTH.
//!
//! This runs as its own test binary so the `CLOSE_CODE_DATA_DIR` override cannot
//! race the lib unit tests (same approach as `journal_isolation.rs`).

use close_core::journal::*;

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("close_prune_restart_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A task that modified one file and deleted another.
/// Returns (modified_path, deleted_path).
fn setup_task(
    root: &std::path::Path,
    task: &str,
    session: &str,
    i: usize,
) -> (std::path::PathBuf, std::path::PathBuf) {
    set_task_session(task, session);

    let store = journal_dir(task);
    let trash = trash_dir(task);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::create_dir_all(&trash).unwrap();

    // 1) modified file → backup in the store half
    let modified = root.join(format!("mod{i}.txt"));
    std::fs::write(&modified, "ORIGINAL").unwrap();
    let backup = store.join("backup.bin");
    std::fs::write(&backup, "ORIGINAL").unwrap();

    // 2) deleted file → moved into the trash half
    let deleted = root.join(format!("del{i}.txt"));
    std::fs::write(&deleted, "TRASHED").unwrap();
    let trashed = trash.join(format!("del{i}.txt"));
    std::fs::rename(&deleted, &trashed).unwrap();

    let mut m = UndoManifest::create(task);
    m.changes.push(FileChange {
        path: modified.clone(),
        kind: "modified".into(),
        backup_path: Some(backup),
        backup_status: "backed_up".into(),
        ..Default::default()
    });
    // A deletion is recorded only in `trashed`; adding a "deleted" change without
    // a backup would make apply_undo report a failure for a file it already
    // restored from the trash.
    m.trashed.push(TrashEntry {
        original_path: deleted.clone(),
        trash_path: trashed,
    });
    save_manifest(&m).unwrap();

    // Simulate the agent's write.
    std::fs::write(&modified, "CHANGED BY AGENT").unwrap();

    (modified, deleted)
}

#[test]
fn restart_keeps_every_conversations_rollback_and_all_of_them_undo() {
    let root = tmp("two_sessions");
    std::env::set_var("CLOSE_CODE_DATA_DIR", &root);

    // Conversation A has two consecutive turns (the older one is superseded).
    let (a_old_mod, _) = setup_task(&root, "restart-a-old", "sess-A", 1);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let (a_new_mod, a_new_del) = setup_task(&root, "restart-a-new", "sess-A", 2);
    std::thread::sleep(std::time::Duration::from_millis(20));
    // Conversation B has one pending turn.
    let (b_mod, b_del) = setup_task(&root, "restart-b", "sess-B", 3);

    // What a restart sees: the mapping has to be on disk, not just in memory.
    let store_json = std::fs::read_to_string(session_store_path(&root)).unwrap();
    assert!(store_json.contains("restart-a-new") && store_json.contains("sess-A"), "A persisted");
    assert!(store_json.contains("restart-b") && store_json.contains("sess-B"), "B persisted");

    // Every task really has both halves before the restart.
    for t in ["restart-a-old", "restart-a-new", "restart-b"] {
        assert!(journal_dir(t).is_dir() && trash_dir(t).is_dir(), "{t} should start with a pair");
    }

    // ── the restart ────────────────────────────────────────────────────────
    prune_startup();

    assert!(
        journal_dir("restart-b").is_dir() && trash_dir("restart-b").is_dir(),
        "conversation B must keep its whole undo pair across a restart (audit BUG-01)"
    );
    assert!(
        journal_dir("restart-a-new").is_dir() && trash_dir("restart-a-new").is_dir(),
        "A's newest turn keeps its whole pair"
    );
    assert!(
        !journal_dir("restart-a-old").exists() && !trash_dir("restart-a-old").exists(),
        "A's superseded turn is committed and reclaimed as a pair"
    );

    // Never a dangling half: a survivor with one half only would make undo fail.
    for t in ["restart-a-new", "restart-b"] {
        let j = journal_dir(t).is_dir();
        let tr = trash_dir(t).is_dir();
        assert_eq!(j, tr, "task {t} kept one half without the other (store={j} trash={tr})");
    }

    // Both conversations can still roll back — and they need both halves to do it.
    let sum_a = apply_undo("restart-a-new").expect("A must be undoable");
    let sum_b = apply_undo("restart-b").expect("B must be undoable");

    assert_eq!(std::fs::read_to_string(&a_new_mod).unwrap(), "ORIGINAL", "A restore: {sum_a}");
    assert!(a_new_del.exists(), "A's deleted file must come back: {sum_a}");
    assert_eq!(std::fs::read_to_string(&a_new_del).unwrap(), "TRASHED", "A deleted content");

    assert_eq!(std::fs::read_to_string(&b_mod).unwrap(), "ORIGINAL", "B restore: {sum_b}");
    assert!(b_del.exists(), "B's deleted file must come back: {sum_b}");
    assert_eq!(std::fs::read_to_string(&b_del).unwrap(), "TRASHED", "B deleted content");

    // The superseded turn is intentionally NOT restored: a newer turn accepted
    // it, which is the documented meaning of "committed".
    assert_ne!(std::fs::read_to_string(&a_old_mod).unwrap(), "ORIGINAL");

    let _ = std::fs::remove_dir_all(&root);
    std::env::remove_var("CLOSE_CODE_DATA_DIR");
}
