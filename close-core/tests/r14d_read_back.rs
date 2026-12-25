//! v3.0 R14-D (D-10) — "wrote the file and read it back" is verification.
//!
//! The rule that a Done claim needs proof is correct and stays. What was wrong
//! was the only accepted proof: a command with exit 0. A turn that wrote a file,
//! checked the bytes and reported done has verified its artifact — and used to
//! be told "声称完成但没有验证证据（未运行任何命令）", which reads as if nothing had
//! happened at all.
//!
//! Two changes, pinned here: a read-back is verification, and a write with no
//! verification at all says so in words a user can act on.

use std::path::PathBuf;

use close_core::agent::{same_file, TurnEvidence};
use close_core::journal::FileChange as JournalChange;
use close_core::turn_outcome::{classify, CommandRun, Evidence, FileChange, Terminal};

fn file(path: &str) -> FileChange {
    FileChange {
        path: path.to_string(),
        added: 2,
        removed: 0,
    }
}

fn run(command: &str, exit_code: i32) -> CommandRun {
    CommandRun {
        command: command.to_string(),
        exit_code,
        skipped: false,
    }
}

fn wrote_and_read_back(path: &str) -> Evidence {
    Evidence {
        files: vec![file(path)],
        commands: Vec::new(),
        notes: Vec::new(),
        failures: Vec::new(),
        verified_reads: vec![path.to_string()],
    }
}

/// The new half of the rule: a read-back-backed write is Done, with no command.
#[test]
fn a_write_that_was_read_back_is_done_without_running_anything() {
    let v = classify(Terminal::Done, wrote_and_read_back("src/a.rs"), None);
    assert_eq!(
        v.terminal,
        Terminal::Done,
        "a verified artifact is verified: {:?}",
        v.downgrade_reason
    );
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence.verified_reads, vec!["src/a.rs".to_string()]);
}

/// The unchanged half: writing without checking is still a question for the
/// user — with a sentence that offers the two ways forward instead of claiming
/// nothing ran.
#[test]
fn a_write_without_verification_asks_in_actionable_words() {
    let ev = Evidence {
        files: vec![file("src/a.rs")],
        commands: Vec::new(),
        notes: Vec::new(),
        failures: Vec::new(),
        verified_reads: Vec::new(),
    };
    let v = classify(Terminal::Done, ev, None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
    let reason = v.downgrade_reason.expect("a downgrade says why");
    assert!(
        reason.contains("Wrote files but did not verify them; should I run a check, or will you look?"),
        "the sentence must be actionable, got {reason:?}"
    );
    assert!(
        !reason.contains("No successful command"),
        "a successful write is not an empty turn, got {reason:?}"
    );
}

/// A read-back of a file this turn did NOT write proves nothing about the work.
#[test]
fn a_read_back_of_an_untouched_file_is_not_verification() {
    let mut e = TurnEvidence::new();
    e.record_read_back("src/unrelated.rs");
    assert!(e.as_evidence().verified_reads.is_empty());
    assert!(!e.has_verification());
}

/// Order matters: the write must come first. A read before the write is an
/// ordinary read.
#[test]
fn a_read_before_the_write_does_not_count() {
    let mut e = TurnEvidence::new();
    e.record_read_back("/w/src/a.rs");
    e.record_journal(
        "write_file",
        &[JournalChange {
            path: PathBuf::from("/w/src/a.rs"),
            kind: "modified".to_string(),
            backup_path: None,
            backup_status: "backed_up".to_string(),
            ..Default::default()
        }],
    );
    assert!(
        e.as_evidence().verified_reads.is_empty(),
        "the read happened before the file existed in this turn"
    );
    assert!(!e.has_verification());
}

/// ...and a write followed by a read is exactly the new evidence, spelled
/// either way the two layers spell it (journal absolute, model argument
/// relative).
#[test]
fn a_write_then_a_read_is_verification_across_path_spellings() {
    let mut e = TurnEvidence::new();
    e.record_journal(
        "write_file",
        &[JournalChange {
            path: PathBuf::from("/w/src/a.rs"),
            kind: "created".to_string(),
            backup_path: None,
            backup_status: "new_file".to_string(),
            ..Default::default()
        }],
    );
    e.record_read_back("src/a.rs");
    assert_eq!(e.as_evidence().verified_reads, vec!["src/a.rs".to_string()]);
    assert!(
        e.has_verification(),
        "the artifact was written and read back; that is proof"
    );
    assert_eq!(
        classify(Terminal::Done, e.finish(), None).terminal,
        Terminal::Done
    );
}

/// A read-back is the ARTIFACT half only: it must not stand in for a command
/// when the turn wrote nothing.
///
/// Asserted on `has_verification` rather than through `classify`: a record with
/// nothing in any channel is a pure answer, and the v1.1.0 rule that a pure
/// answer is Done is out of scope here (R14-D changes what counts as proof, not
/// what counts as having done nothing). The loop cannot even produce this state
/// — `record_read_back` only accepts paths already in `files`.
#[test]
fn a_read_back_alone_verifies_nothing() {
    let ev = Evidence {
        files: Vec::new(),
        commands: Vec::new(),
        notes: Vec::new(),
        failures: Vec::new(),
        verified_reads: vec!["src/a.rs".to_string()],
    };
    assert!(
        !ev.has_verification(),
        "reading a file proves nothing about work that was never done"
    );
}

/// A failing command is still not verification, read-back or not.
#[test]
fn a_read_back_does_not_rescue_a_failing_command() {
    let ev = Evidence {
        files: vec![file("src/a.rs")],
        commands: vec![run("cargo test", 101)],
        notes: Vec::new(),
        failures: Vec::new(),
        verified_reads: Vec::new(),
    };
    assert_eq!(classify(Terminal::Done, ev, None).terminal, Terminal::NeedsInput);
}

/// The path matcher the read-back relies on: trailing components, both
/// separators, no disk access.
#[test]
fn the_same_file_matcher_handles_both_separators_and_relative_paths() {
    assert!(same_file("/w/src/a.rs", "src/a.rs"));
    assert!(same_file("/w/src/a.rs", "/w/src/a.rs"));
    assert!(same_file("src/a.rs", "./src/a.rs"));
    assert!(same_file("C:\\work\\a.rs", "work/a.rs"));
    assert!(!same_file("/w/src/a.rs", "/w/src/b.rs"));
    assert!(!same_file("/w/src/a.rs", "a.rs.bak"));
    assert!(!same_file("", "src/a.rs"));
}
