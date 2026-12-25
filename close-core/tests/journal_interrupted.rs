//! I2 highest-risk evidence: a FORCE-KILL during journaling (the "commit" path)
//! must leave the task's rollback fully recoverable — the manifest is written
//! atomically, so a kill mid-save can never leave a truncated manifest.
//!
//! Child mode (env `CLOSE_JOURNAL_CHILD=1`) writes files, journals each, and
//! saves the manifest repeatedly in a loop until the parent kills it.

use std::path::PathBuf;
use std::time::Duration;

use close_core::journal::{self, FileChange, UndoManifest};

fn root() -> PathBuf {
    PathBuf::from(std::env::var("CLOSE_CHILD_DIR").unwrap())
}

fn child_loop() {
    let base = root();
    let data = base.join("data");
    let work = base.join("work");
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::fs::create_dir_all(&work).unwrap();
    let task = "child-task";
    journal::set_current_task(task);
    let jdir = journal::journal_dir(task);
    let mut m = UndoManifest::create(task);
    for i in 0..1_000_000usize {
        let p = work.join(format!("f{i}.txt"));
        std::fs::write(&p, "orig").unwrap();
        let bk = journal::backup_paths(std::slice::from_ref(&p), &jdir)
            .into_iter()
            .next()
            .map(|(_, b)| b);
        m.changes.push(FileChange { path: p.clone(), kind: "modified".into(), backup_path: bk, backup_status: "backed_up".into(), ..Default::default() });
        std::fs::write(&p, "changed").unwrap();
        // The "commit": persist the manifest (atomic). Do it often so the kill
        // very likely lands during/around a save.
        if i % 3 == 0 {
            journal::save_manifest(&m).unwrap();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn kill_during_journaling_recovers() {
    if std::env::var("CLOSE_JOURNAL_CHILD").is_ok() {
        child_loop();
        return;
    }

    // Parent: spawn a child that journals continuously, kill it mid-flight.
    let base = std::env::temp_dir().join(format!("close_j_intr_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "kill_during_journaling_recovers"])
        .env("CLOSE_JOURNAL_CHILD", "1")
        .env("CLOSE_CHILD_DIR", &base)
        .spawn()
        .expect("spawn child");
    std::thread::sleep(Duration::from_millis(400));
    let _ = child.kill();
    let _ = child.wait();

    // Verify recovery in the parent process against the killed child's data dir.
    std::env::set_var("CLOSE_CODE_DATA_DIR", base.join("data"));
    let task = "child-task";
    // The manifest must be READABLE (atomic write => old-complete or new-complete,
    // never truncated). A truncated manifest here would make undo impossible.
    let m = journal::load_manifest(task).expect("manifest must not be truncated after a kill");
    assert!(!m.changes.is_empty(), "the killed task journaled at least one change");

    // Every backed-up change must still restore to the original content.
    let restored = journal::apply_undo(task).expect("undo must succeed after a kill");
    let mut ok = 0usize;
    for c in &m.changes {
        if let Some(bk) = &c.backup_path {
            if bk.exists() && std::fs::read_to_string(&c.path).ok().as_deref() == Some("orig") {
                ok += 1;
            }
        }
    }
    println!("kill-recovery: manifest changes={} restored={ok} ({restored})", m.changes.len());
    assert_eq!(ok, m.changes.len(), "all backed-up files must roll back after the kill");

    let _ = std::fs::remove_dir_all(&base);
}

/// Deterministic "interrupted operation": a multi-file op where the process dies
/// after trashing/backing up some files but before finishing. Recovery must
/// restore exactly the journals, with no error.
#[test]
fn interrupted_multi_file_op_recovers() {
    let base = std::env::temp_dir().join(format!("close_j_partial_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base.join("work")).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", base.join("data"));
    let work = base.join("work");
    let task = "partial-task";
    journal::set_current_task(task);

    let a = work.join("a.txt");
    let b = work.join("b.txt");
    std::fs::write(&a, "A-orig").unwrap();
    std::fs::write(&b, "B-orig").unwrap();

    let jdir = journal::journal_dir(task);
    let mut m = UndoManifest::create(task);
    for p in [&a, &b] {
        let bk = journal::backup_paths(std::slice::from_ref(p), &jdir)
            .into_iter()
            .next()
            .map(|(_, b)| b);
        m.changes.push(FileChange { path: p.clone(), kind: "modified".into(), backup_path: bk, backup_status: "backed_up".into(), ..Default::default() });
    }
    // Simulate the crash: files were backed up + journaled, but the operation was
    // interrupted (new content never written, and only the manifest saved).
    journal::save_manifest(&m).unwrap();

    let summary = journal::apply_undo(task).expect("undo after interruption");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "A-orig", "{summary}");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "B-orig", "{summary}");
    let _ = std::fs::remove_dir_all(&base);
}
