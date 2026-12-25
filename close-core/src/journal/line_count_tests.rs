use super::*;

#[test]
fn line_counts_measures_real_edits_not_guesses() {
    assert_eq!(line_counts("a\nb\n", "a\nb\n"), (0, 0));
    assert_eq!(line_counts("a\n", "a\nb\nc\n"), (2, 0), "append");
    assert_eq!(line_counts("a\nb\nc\n", "a\n"), (0, 2), "truncate");
    assert_eq!(line_counts("a\nx\nc\n", "a\ny\nc\n"), (1, 1), "one line");
    // Two separated hunks are two lines each, not a whole-file rewrite.
    assert_eq!(line_counts("a\nb\nc\nd\ne\n", "a\nB\nc\nD\ne\n"), (2, 2));
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("close-journal-diff-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn a_modified_file_gets_its_real_removed_count_from_the_backup() {
    let dir = scratch("modified");
    let backup = dir.join("before.txt");
    let target = dir.join("after.txt");
    std::fs::write(&backup, "one\ntwo\nthree\n").unwrap();
    std::fs::write(&target, "one\nTWO\nthree\nfour\n").unwrap();
    let mut change = FileChange {
        path: target.clone(),
        kind: "modified".into(),
        backup_path: Some(backup),
        backup_status: "backed_up".into(),
        ..Default::default()
    };
    fill_line_counts(&mut change);
    assert_eq!(change.added, Some(2), "two added lines");
    assert_eq!(change.removed, Some(1), "one replaced line — the real -M");
    assert!(change.diff_note.is_empty(), "{change:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_created_file_is_measured_and_a_missing_backup_says_why() {
    let dir = scratch("created");
    let target = dir.join("new.txt");
    std::fs::write(&target, "a\nb\nc\n").unwrap();
    let mut created = FileChange {
        path: target.clone(),
        kind: "created".into(),
        backup_status: "new_file".into(),
        ..Default::default()
    };
    fill_line_counts(&mut created);
    assert_eq!((created.added, created.removed), (Some(3), Some(0)));

    // No backup = no measurement, and the sentence says so. The UI keeps
    // "?" and shows this text; it never invents a number.
    let mut unbacked = FileChange {
        path: target,
        kind: "modified".into(),
        backup_status: "too_large".into(),
        ..Default::default()
    };
    fill_line_counts(&mut unbacked);
    assert_eq!(unbacked.added, None);
    assert_eq!(unbacked.removed, None);
    assert!(
        unbacked.diff_note.contains("too_large"),
        "the reason must reach the pane: {}",
        unbacked.diff_note
    );
    let _ = std::fs::remove_dir_all(&dir);
}
