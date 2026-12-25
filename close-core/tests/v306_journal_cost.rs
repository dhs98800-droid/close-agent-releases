//! v3.0.6 (D-01 / D-02) - what the ledger COSTS on a big repo.
//!
//! The requirement is not only "the scope is accurate" but "accurate did not
//! turn every tool call into a whole-repo snapshot". This measurement answers
//! that with numbers, and it measures the OLD code path beside the new one:
//!
//!   before  = journal::snapshot_dirs(&[cwd])   the 3.0.5 scope: immediate
//!             files of one directory, metadata only. Cheap, and blind to every
//!             subdirectory - which is exactly D-01 and D-02.
//!   after   = journal::index_tree(..)          the 3.0.6 OBSERVED channel:
//!             recursive, metadata only, pruned and capped. Run twice per
//!             opaque (exec) call, never for a call that declares its writes.
//!   declared= journal::pre_image([1 file])     the 3.0.6 DECLARED channel:
//!             no walk at all, one copy.
//!   rejected= journal::backup_paths_report_detailed(ALL files)  the design
//!             this change deliberately did NOT take: recursion WITH content
//!             copies. Measured so the cost of the road not taken is on record.
//!
//! Run it explicitly (it builds a 20k-file tree):
//!
//!     cargo test -p close-core --test v306_journal_cost -- --ignored --nocapture

use std::path::{Path, PathBuf};
use std::time::Instant;

use close_core::journal;

const DIRS: usize = 1_000;
const FILES_PER_DIR: usize = 20;

fn big_tree(root: &Path) {
    for d in 0..DIRS {
        let dir = root.join(format!("pkg{:03}", d % 50)).join(format!("mod{d:04}"));
        std::fs::create_dir_all(&dir).expect("dir");
        for f in 0..FILES_PER_DIR {
            let body = format!("pub fn f{f}() -> u32 {{ {} }}\n", f);
            std::fs::write(dir.join(format!("f{f}.rs")), body).expect("file");
        }
    }
}

fn walk_count(root: &Path) -> usize {
    let idx = journal::index_tree(&[root.to_path_buf()]);
    idx.files.len()
}

#[test]
#[ignore = "measurement: builds a 20k-file tree and prints timings"]
fn the_ledger_cost_on_a_big_repo() {
    let root = std::env::temp_dir().join(format!("close-v306-cost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("root");
    std::env::set_var("CLOSE_CODE_DATA_DIR", root.join("data"));
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).expect("ws");

    let t = Instant::now();
    big_tree(&ws);
    let build_ms = t.elapsed().as_millis();
    let files = walk_count(&ws);
    println!("[cost] tree built: dirs={DIRS} files={files} build_ms={build_ms}");
    assert_eq!(files, DIRS * FILES_PER_DIR, "every file is visible to the index");

    // ---------------------------------------------------------------- before
    // The 3.0.5 scope: one directory, immediate files only.
    let t = Instant::now();
    let old = journal::snapshot_dirs(&[ws.clone()]);
    let before_ms = t.elapsed().as_micros();
    println!(
        "[cost] before 3.0.5 snapshot_dirs(cwd) non-recursive: files_seen={} ms={:.3}",
        old.files.len(),
        before_ms as f64 / 1000.0
    );
    assert_eq!(
        old.files.len(),
        0,
        "the 3.0.5 scope sees NONE of the files above (they are all in subdirs)"
    );

    // ----------------------------------------------------------------- after
    // The 3.0.6 OBSERVED channel: one recursive metadata walk.
    let t = Instant::now();
    let idx = journal::index_tree(&[ws.clone()]);
    let one_walk_ms = t.elapsed().as_micros();
    let t = Instant::now();
    let idx2 = journal::index_tree(&[ws.clone()]);
    let second_walk_ms = t.elapsed().as_micros();
    println!(
        "[cost] after  3.0.6 index_tree(cwd) recursive metadata: files={} dirs={} walk1_ms={:.3} walk2_ms={:.3} pair_ms={:.3}",
        idx.files.len(),
        idx.dirs_seen,
        one_walk_ms as f64 / 1000.0,
        second_walk_ms as f64 / 1000.0,
        (one_walk_ms + second_walk_ms) as f64 / 1000.0
    );
    println!(
        "[cost] after  3.0.6 delta of that pair: changes={}",
        journal::diff_index(&idx, &idx2).len()
    );
    assert!(idx.complete && idx2.complete, "20k files fit under the cap");

    // -------------------------------------------------------------- declared
    // A call that declares its write (apply_patch / write_file / delete_file):
    // no walk at all, one pre-image copy.
    let victim = ws.join("pkg000").join("mod0000").join("f0.rs");
    let jdir = root.join("data").join("close_journal").join("cost-declared");
    let t = Instant::now();
    journal::begin_call_writes();
    let pre = journal::pre_image_at("cost-declared", &[victim.clone()], &jdir);
    let declared_us = t.elapsed().as_micros();
    let declared = journal::take_call_writes();
    println!(
        "[cost] after  3.0.6 declared path: walks=0 files_scanned=0 declared_paths={} backups={} ms={:.3}",
        declared.len(),
        pre.backups.len(),
        declared_us as f64 / 1000.0
    );
    assert_eq!(declared.len(), 1);

    // -------------------------------------------------------------- rejected
    // Recursion WITH content copies - the design this change refused. Capped by
    // the same MAX_SNAPSHOT_FILES the product applies, so this is the real cost
    // of the road not taken, not an unbounded one.
    let all: Vec<PathBuf> = idx.files.keys().cloned().collect();
    let jdir2 = root.join("data").join("close_journal").join("cost-rejected");
    let t = Instant::now();
    let report = journal::backup_paths_report_detailed(&all, &jdir2);
    let rejected_ms = t.elapsed().as_millis();
    let copied: u64 = report
        .backups
        .iter()
        .filter_map(|(_, b)| std::fs::metadata(b).ok())
        .map(|m| m.len())
        .sum();
    println!(
        "[cost] rejected recursion+copy: files_offered={} copied={} bytes_copied={} ms={}",
        all.len(),
        report.backups.len(),
        copied,
        rejected_ms
    );
    // The copy cap (MAX_SNAPSHOT_FILES) is applied by the WALK, not by this
    // function: handed a file list, it copies all of it. That is precisely the
    // 70 GB class of bug the product hit before, and the reason the accepted
    // design walks metadata and copies nothing.
    assert_eq!(
        report.backups.len(),
        all.len(),
        "recursion+copy is unbounded by the file count"
    );

    // ------------------------------------------------------- real repository
    // The same numbers on the repository this work was done in (827 files).
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let t = Instant::now();
    let repo_idx = journal::index_tree(&[repo.clone()]);
    let repo_ms = t.elapsed().as_micros();
    println!(
        "[cost] repo {} files={} dirs={} complete={} index_ms={:.3}",
        repo.display(),
        repo_idx.files.len(),
        repo_idx.dirs_seen,
        repo_idx.complete,
        repo_ms as f64 / 1000.0
    );
    // What the OBSERVED channel relies on for ORIGINAL bytes: the once-per-task
    // pre-spawn snapshot the sandbox already takes (this predates v3.0.6). It is
    // measured here so the whole cost of an exec call is on record: two metadata
    // walks (above) plus ONE copy pass per task - never a copy pass per call.
    close_core::journal::set_current_task("cost-repo");
    let policy =
        close_core::sandbox::Policy::new(close_core::sandbox::SandboxMode::Workspace, &repo);
    let t = Instant::now();
    let guard = close_core::sandbox::pre_spawn_snapshot(&policy);
    let pre_ms = t.elapsed().as_millis();
    println!(
        "[cost] repo pre-image (ONCE per task, existing mechanism): files_seen={} protected={} truncated={} ms={}",
        guard.files_seen, guard.protected, guard.truncated, pre_ms
    );
    close_core::journal::set_current_task("");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(
        root.join("data").join("close_journal").join("cost-repo"),
    );
}