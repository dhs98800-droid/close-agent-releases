//! v3.0 R9-H3-2: the data directory budget, and the ORDER it is cleaned in.
//!
//! The fixture is a real data-root layout — journal task directories,
//! attachments, the log, the sub-agent history, the canvas documents, the
//! database and its backups — filled past the ceiling. The assertions are the
//! contract from the spec:
//!
//! * after a sweep the total is back under the ceiling;
//! * deletions happen oldest-journal FIRST, then attachments, then backups;
//! * the report says how much and what, in one sentence.
//!
//! The database, the live log and the two canvas documents are never touched:
//! deleting any of them is data loss, not housekeeping.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use close_gui::quota::{self, Limits};

const KB: u64 = 1024;

/// Write `bytes` of filler and stamp the file's mtime `ago` in the past.
fn make_file(path: &Path, bytes: u64, ago: Duration) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(&vec![b'x'; bytes as usize]).unwrap();
    f.flush().unwrap();
    let when = SystemTime::now() - ago;
    f.set_modified(when).unwrap();
}

/// The layout from the spec's table, each part with a different age.
fn fixture(root: &Path) {
    // 5 journal tasks, 100 KB each, oldest first.
    for i in 0..5 {
        make_file(
            &root.join("close_journal").join(format!("task-{i}")).join("a.bak"),
            100 * KB,
            Duration::from_secs(1_000 - 100 * i as u64),
        );
    }
    // 4 attachments, 100 KB each.
    for i in 0..4 {
        make_file(
            &root.join("attachments").join(format!("a-{i}.png")),
            100 * KB,
            Duration::from_secs(500 - 50 * i as u64),
        );
    }
    // The live log: counted, never deleted (the sink has it open).
    make_file(&root.join("logs").join("close-app.log"), 100 * KB, Duration::from_secs(5));
    // The sub-agent history and the canvas documents.
    make_file(&root.join("subagents.jsonl"), 50 * KB, Duration::from_secs(4));
    make_file(&root.join("canvas.json"), KB, Duration::from_secs(3));
    make_file(&root.join("sidechat.json"), KB, Duration::from_secs(3));
    // 4 database backups, 100 KB each, and the database itself.
    for i in 0..4 {
        make_file(
            &root.join("backups").join(format!("close-{i}.db")),
            100 * KB,
            Duration::from_secs(400 - 10 * i as u64),
        );
    }
    make_file(&root.join("close.db"), 20 * KB, Duration::from_secs(2));
}

#[test]
fn the_sweep_gets_under_the_ceiling_and_says_what_it_deleted() {
    let root = std::env::temp_dir().join(format!("close_r9_quota_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    fixture(&root);
    let before = quota::measure(&root);
    // 5+4+1 logs+0.5 subagents+2 canvas+4 backups = 16.5 parts of 100 KB.
    assert_eq!(before, 5 * 100 * KB + 4 * 100 * KB + 100 * KB + 50 * KB + 2 * KB + 4 * 100 * KB);
    // A ceiling far below the fixture: everything disposable has to go.
    let limit_bytes = 400 * KB;
    let limits = Limits {
        total_bytes: limit_bytes,
        // Age passes off (0), so this test exercises the CAPACITY order.
        journal_keep_days: 0,
        attachments_keep_days: 0,
        // Keep ALL four backups, so the retention rule does not delete any of
        // them up front: this test is about the CAPACITY order, and it wants
        // backups to be the LAST kind the sweep reaches.
        backups_keep: 4,
    };
    let report = quota::enforce(&root, &limits, SystemTime::now());
    println!("[H3-2] before={} after={} limit={} deleted={} freed={}",
        report.before, report.after, report.limit, report.deleted.len(), report.freed());
    for d in &report.deleted {
        println!("[H3-2]   {} {} {} B", d.kind, d.path, d.bytes);
    }
    println!("[H3-2] summary: {}", report.summary());
    assert!(report.after <= limit_bytes, "after {} > limit {}", report.after, limit_bytes);
    assert!(report.before > limit_bytes, "the fixture must start over the ceiling");
    assert!(!report.deleted.is_empty());
    // ORDER: every journal deletion comes before any attachment deletion, and
    // every attachment deletion before any backup deletion.
    let kinds: Vec<&str> = report.deleted.iter().map(|d| d.kind).collect();
    let last_journal = kinds.iter().rposition(|k| *k == "journal");
    let first_attach = kinds.iter().position(|k| *k == "attachments");
    let last_attach = kinds.iter().rposition(|k| *k == "attachments");
    let first_backup = kinds.iter().position(|k| *k == "backups");
    if let (Some(lj), Some(fa)) = (last_journal, first_attach) {
        assert!(lj < fa, "journals must be deleted before attachments: {kinds:?}");
    }
    if let (Some(la), Some(fb)) = (last_attach, first_backup) {
        assert!(la < fb, "attachments must be deleted before backups: {kinds:?}");
    }
    assert!(kinds.iter().any(|k| *k == "journal"), "the oldest journals go first: {kinds:?}");
    // The oldest journal task is the FIRST thing deleted.
    assert_eq!(report.deleted[0].path, "close_journal/task-0");
    // Never touched.
    assert!(root.join("close.db").exists(), "the database is never deleted");
    assert!(root.join("canvas.json").exists(), "the canvas is never deleted");
    assert!(root.join("sidechat.json").exists(), "the side chat is never deleted");
    assert!(root.join("logs").join("close-app.log").exists(), "the live log is never deleted");
    // The sentence says how much and what.
    let summary = report.summary();
    assert!(summary.contains("Data directory cleanup"), "{summary}");
    assert!(summary.contains("limit"), "{summary}");
    assert!(summary.contains("undo snapshots"), "{summary}");
    assert!(summary.contains("oldest deleted:"), "{summary}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_journal_older_than_its_keep_window_goes_even_under_the_ceiling() {
    let root = std::env::temp_dir().join(format!("close_r9_quota_age_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // One old task (20 days) and one fresh task (1 hour).
    make_file(&root.join("close_journal").join("old").join("a.bak"), 10 * KB, Duration::from_secs(20 * 86_400));
    make_file(&root.join("close_journal").join("fresh").join("a.bak"), 10 * KB, Duration::from_secs(3_600));
    let limits = Limits {
        // A ceiling far above the fixture: only the AGE rule may delete.
        total_bytes: 1_000 * KB,
        journal_keep_days: 14,
        attachments_keep_days: 30,
        backups_keep: 3,
    };
    let report = quota::enforce(&root, &limits, SystemTime::now());
    println!("[H3-2 age] summary: {}", report.summary());
    assert_eq!(report.deleted.len(), 1, "only the 20-day-old task goes: {:?}", report.deleted);
    assert_eq!(report.deleted[0].path, "close_journal/old");
    assert!(!root.join("close_journal").join("old").exists());
    assert!(root.join("close_journal").join("fresh").exists(), "a 1-hour-old task stays");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_cleanup_is_reportable_as_an_event() {
    let ev = close_gui::events::AgentEvent::Maintenance {
        kind: "storage".to_string(),
        message: "\u{5220}\u{4e86} 3 \u{9879}".to_string(),
    };
    let json = serde_json::to_value(&ev).unwrap();
    assert_eq!(json["type"], "maintenance");
    assert_eq!(json["kind"], "storage");
    assert_eq!(json["message"], "\u{5220}\u{4e86} 3 \u{9879}");
}
/// The spec's own number: fill to 1.2 x the ceiling, sweep, land under it.
#[test]
fn a_directory_filled_to_one_point_two_times_the_ceiling_comes_back_under() {
    let root = std::env::temp_dir().join(format!("close_r9_quota_12x_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // 1202 KB of accounted content.
    for i in 0..5 {
        make_file(&root.join("close_journal").join(format!("t-{i}")).join("a.bak"), 100 * KB, Duration::from_secs(900 - 10 * i as u64));
    }
    for i in 0..4 {
        make_file(&root.join("attachments").join(format!("a-{i}.png")), 100 * KB, Duration::from_secs(500 - 10 * i as u64));
    }
    make_file(&root.join("logs").join("close-app.log"), 100 * KB, Duration::from_secs(5));
    make_file(&root.join("subagents.jsonl"), 50 * KB, Duration::from_secs(4));
    make_file(&root.join("canvas.json"), 2 * KB, Duration::from_secs(3));
    for i in 0..3 {
        make_file(&root.join("backups").join(format!("b-{i}.db")), 50 * KB, Duration::from_secs(300 - 10 * i as u64));
    }
    let limit_bytes = 1_000 * KB;
    let limits = Limits {
        total_bytes: limit_bytes,
        journal_keep_days: 0,
        attachments_keep_days: 0,
        backups_keep: 3,
    };
    let before = quota::measure(&root);
    let ratio = before as f64 / limit_bytes as f64;
    println!("[H3-2 1.2x] before={before} limit={limit_bytes} ratio={ratio:.3}");
    assert!(ratio > 1.15 && ratio < 1.30, "the fixture must be about 1.2x: {ratio:.3}");
    let report = quota::enforce(&root, &limits, SystemTime::now());
    println!("[H3-2 1.2x] after={} deleted={} summary={}", report.after, report.deleted.len(), report.summary());
    assert!(report.after <= limit_bytes, "after {} > limit {}", report.after, limit_bytes);
    assert!(report.freed() >= before - limit_bytes, "the sweep must actually free the excess");
    let _ = std::fs::remove_dir_all(&root);
}
