//! T1-4 / I2 evidence: concurrent per-session commits must not destroy another
//! task's rollback data.
//!
//! This is the bug the global `commit_others` had: starting a task in one
//! conversation pruned EVERY other task's journal/trash. Run as its own test
//! binary so the `CLOSE_CODE_DATA_DIR` override cannot race the lib unit tests.

use close_core::journal::*;

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("close_journal_iso_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Set up a task that "modified" a file: original backed up + manifest saved.
fn setup_task(root: &std::path::Path, task: &str, session: &str, i: usize) -> std::path::PathBuf {
    let target = root.join(format!("t{i}.txt"));
    std::fs::write(&target, "ORIG").unwrap();
    let j = journal_dir(task);
    std::fs::create_dir_all(&j).unwrap();
    let bk = j.join("backup.bin");
    std::fs::write(&bk, "ORIG").unwrap();
    let mut m = UndoManifest::create(task);
    m.changes.push(FileChange {
        path: target.clone(),
        kind: "modified".into(),
        backup_path: Some(bk),
        backup_status: "backed_up".into(),
        ..Default::default()
    });
    save_manifest(&m).unwrap();
    std::fs::write(&target, "CHANGED").unwrap();
    set_task_session(task, session);
    target
}

#[test]
fn concurrent_commits_do_not_destroy_other_tasks_rollback() {
    let root = tmp("concurrent");
    std::env::set_var("CLOSE_CODE_DATA_DIR", &root);

    // 3 tasks in 3 different conversations, each with an undoable change.
    let mut tasks = Vec::new();
    for i in 0..3 {
        let task = format!("task{i}");
        let target = setup_task(&root, &task, &format!("session{i}"), i);
        tasks.push((task, target));
    }

    // Each task concurrently "starts a new turn" and commits its previous turn.
    let handles: Vec<_> = tasks
        .iter()
        .map(|(t, _)| {
            let t = t.clone();
            std::thread::spawn(move || commit_others(&t))
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    // Every task's rollback must still work. On the old global prune, only one
    // manifest survived and the others panic here.
    for (task, target) in &tasks {
        let msg = apply_undo(task).unwrap_or_else(|e| panic!("rollback lost for {task}: {e}"));
        assert_eq!(
            std::fs::read_to_string(target).unwrap(),
            "ORIG",
            "rollback of {task} must restore the original ({msg})"
        );
    }

    std::env::remove_var("CLOSE_CODE_DATA_DIR");
}
