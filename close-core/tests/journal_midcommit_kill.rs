//! Regression: a crash **inside the journal commit window** must not destroy the
//! ability to roll back. The child process performs a real journaled write
//! (move original to trash + record manifest entry + write the new content) and
//! then `abort()`s — exactly the "committing" instant. The parent then reopens
//! the same data dir and verifies `apply_undo` still restores the original.
//!
//! Subprocess pattern: the test re-executes its own binary with `--exact` and an
//! env marker, so only `commit_midkill_child` runs in the child.

use std::path::PathBuf;
use std::process::Command;

use close_core::journal;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("close_midkill_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Child body: create the original, journal the mutation incrementally, write the
/// new content, then ABORT inside the commit window.
#[test]
fn commit_midkill_child() {
    if std::env::var("CLOSE_KILL_CHILD").is_err() {
        return; // only acts when re-executed as the child
    }
    let work = PathBuf::from(std::env::var("CLOSE_KILL_WORK").expect("work dir"));
    let task = "kill-task";
    journal::set_current_task(task);
    let f = work.join("a.txt");
    std::fs::write(&f, "ORIGINAL").unwrap();
    // Simulate write_file's journaled overwrite: move original to trash then
    // persist the manifest entry (incremental commit).
    let trash = journal::trash_path(&f, task).expect("trash_path");
    journal::record_trash(task, &f, &trash).expect("record_trash");
    // The new content is written…
    std::fs::write(&f, "MODIFIED").unwrap();
    // …and the process dies right here, mid-commit, with no graceful shutdown.
    std::process::abort();
}

#[test]
fn rollback_survives_kill_during_commit() {
    let root = tmp("data");
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &root);

    // Spawn ourselves as the child (only `commit_midkill_child` runs).
    let exe = std::env::current_exe().expect("current_exe");
    let out = Command::new(exe)
        .args(["--exact", "commit_midkill_child", "--nocapture"])
        .env("CLOSE_KILL_CHILD", "1")
        .env("CLOSE_CODE_DATA_DIR", &root)
        .env("CLOSE_KILL_WORK", &work)
        .output()
        .expect("spawn child");
    println!("child exit success={} status={:?}", out.status.success(), out.status.code());
    assert!(!out.status.success(), "child must have aborted mid-commit");

    // Reopen the persisted state (fresh "process") and verify rollback is intact.
    let m = journal::load_manifest("kill-task").expect("manifest survived the crash");
    assert!(!m.trashed.is_empty(), "the trashed original must be recorded before the crash");
    let f = work.join("a.txt");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "MODIFIED", "new content persisted");
    let summary = journal::apply_undo("kill-task").expect("rollback must still work after a mid-commit crash");
    println!("undo: {summary}");
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "ORIGINAL",
        "rollback must restore the pre-commit original after a mid-commit crash"
    );
}
