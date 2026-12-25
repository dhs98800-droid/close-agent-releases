//! v1.1 (P0-4a) — every rule of the turn outcome model, pinned.
//!
//! One test per rule, plus the two properties that the rules depend on:
//! evidence is never cleared, and a skipped command is not verification.
//! Each test names the rule it pins, and the two regression-injection
//! experiments in the delivery note break exactly one of them.

use close_core::turn_outcome::{classify, CommandRun, Evidence, FileChange, Terminal, Verdict};

fn file(path: &str, added: u32, removed: u32) -> FileChange {
    FileChange {
        path: path.to_string(),
        added,
        removed,
    }
}

fn run(command: &str, exit_code: i32) -> CommandRun {
    CommandRun {
        command: command.to_string(),
        exit_code,
        skipped: false,
    }
}

fn skipped(command: &str) -> CommandRun {
    CommandRun {
        command: command.to_string(),
        exit_code: 0,
        skipped: true,
    }
}

fn evidence(files: Vec<FileChange>, commands: Vec<CommandRun>, notes: &[&str]) -> Evidence {
    Evidence {
        files,
        commands,
        notes: notes.iter().map(|n| n.to_string()).collect(),
        // v3.0 R14-A / R14-D added two channels. They are empty here on
        // purpose: every rule pinned in this file is about files, commands and
        // notes, and the new channels must not silently change any of them.
        // Their own rules live in r14a_tool_failure.rs / r14d_read_back.rs.
        failures: Vec::new(),
        verified_reads: Vec::new(),
    }
}

/// Rule 1: a Done claim backed by a file change AND a real passing command
/// stays Done, and keeps its evidence.
#[test]
fn done_with_a_passing_command_is_kept_done() {
    let ev = evidence(
        vec![file("src/a.rs", 3, 1)],
        vec![run("cargo test -p close-core", 0)],
        &[],
    );
    let v = classify(Terminal::Done, ev.clone(), None);
    assert_eq!(v.terminal, Terminal::Done);
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence, ev, "evidence must survive a kept claim");
}

/// Rule 2 (the bug this module exists for): Done with no command at all, and
/// no reason, is not a completion — it degrades to a question for the user.
#[test]
fn done_without_any_command_downgrades_to_needs_input() {
    let ev = evidence(vec![file("src/a.rs", 3, 1)], vec![], &[]);
    let v = classify(Terminal::Done, ev.clone(), None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
    let reason = v.downgrade_reason.expect("a downgrade must say why");
    assert!(
        reason.contains("claimed done without verification evidence"),
        "reason must name the missing proof, got {reason:?}"
    );
    // v3.0 R14-D (D-10): the wording changed, the rule did not. "wrote a file,
    // ran nothing" is still a downgrade (NeedsInput) — it is no longer described
    // as "未运行任何命令", which made a successful write sound like an empty turn.
    assert!(
        reason.contains("Wrote files but did not verify"),
        "reason must name the concrete gap, got {reason:?}"
    );
    assert_eq!(v.evidence, ev, "a downgrade must not clear the record");
}

/// Rule 2 needs no commands to fire: claims that are unbacked for any reason
/// (here: no file change, a passing command) are equally downgraded.
#[test]
fn done_without_a_file_change_downgrades_to_needs_input() {
    let ev = evidence(vec![], vec![run("cargo test -p close-core", 0)], &[]);
    let v = classify(Terminal::Done, ev, None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
    let reason = v.downgrade_reason.expect("reason");
    assert!(reason.contains("No file changes"), "got {reason:?}");
}

/// Rule 3: a non-empty no-verify reason is an acceptable explanation: the
/// claim stands, and the reason is preserved in the notes for the audit trail.
#[test]
fn done_with_a_no_verify_reason_stays_done_and_notes_it() {
    let v = classify(
        Terminal::Done,
        Evidence::default(),
        Some("it is a docs-only change; nothing to run"),
    );
    assert_eq!(v.terminal, Terminal::Done);
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence.notes.len(), 1, "the reason must be recorded");
    assert!(
        v.evidence.notes[0].contains("it is a docs-only change; nothing to run"),
        "notes must quote the reason, got {:?}",
        v.evidence.notes
    );
}

/// Rule 3, negative half: a blank reason is no reason.
#[test]
fn a_whitespace_only_no_verify_reason_does_not_save_the_claim() {
    // v1.1.0 merge: the claim must carry a side effect for the reason to matter;
    // with empty evidence the turn is a pure answer and is Done regardless.
    let ev = evidence(vec![file("src/a.rs", 1, 0)], vec![], &[]);
    let v = classify(Terminal::Done, ev, Some("   \n  "));
    assert_eq!(v.terminal, Terminal::NeedsInput);
    assert!(v.downgrade_reason.is_some());
    assert!(
        v.evidence.notes.is_empty(),
        "a blank reason must not be recorded as a note"
    );
}

/// Rule 4: Blocked without a blocker is not actionable; it becomes a request
/// for the user. A whitespace-only note does not count as a blocker.
#[test]
fn blocked_without_a_note_downgrades_to_needs_input() {
    for notes in [&[][..], &[""][..], &["   "][..]] {
        let ev = evidence(vec![file("src/a.rs", 1, 0)], vec![], notes);
        let v = classify(Terminal::Blocked, ev, None);
        assert_eq!(
            v.terminal,
            Terminal::NeedsInput,
            "notes {notes:?} must not count as a blocker"
        );
        let reason = v.downgrade_reason.expect("reason");
        assert!(reason.contains("blocker"), "got {reason:?}");
    }
}

/// Rule 4, positive half: a stated blocker is a terminal state, evidence kept.
#[test]
fn blocked_with_a_note_stays_blocked() {
    let ev = evidence(
        vec![file("src/a.rs", 2, 0)],
        vec![run("cargo build", 1)],
        &["needs an API key the user has not supplied"],
    );
    let v = classify(Terminal::Blocked, ev.clone(), None);
    assert_eq!(v.terminal, Terminal::Blocked);
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence, ev);
}

/// Rule 5: the user ended the turn. No command is required and nothing is
/// cleared.
#[test]
fn cancelled_keeps_evidence_and_needs_no_command() {
    let ev = evidence(vec![file("src/a.rs", 9, 4)], vec![], &["user pressed stop"]);
    let v = classify(Terminal::Cancelled, ev.clone(), None);
    assert_eq!(v.terminal, Terminal::Cancelled);
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence, ev);
}

/// Rule 6: NeedsInput is already the request state; it passes through with its
/// evidence untouched and no invented downgrade.
#[test]
fn needs_input_passes_through() {
    let ev = evidence(vec![], vec![run("git status", 0)], &["which branch?"]);
    let v = classify(Terminal::NeedsInput, ev.clone(), None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence, ev);
}

/// The property every rule leans on: a downgrade changes the verdict, never the
/// record. Files, commands (including the failing one) and notes all survive.
#[test]
fn a_downgrade_never_clears_evidence() {
    let ev = evidence(
        vec![file("src/a.rs", 7, 2), file("src/b.rs", 1, 1)],
        vec![run("cargo test -p close-core", 101), skipped("cargo clippy")],
        &["tried the obvious thing"],
    );
    let v = classify(Terminal::Done, ev.clone(), None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
    assert_eq!(v.evidence.files, ev.files);
    assert_eq!(v.evidence.commands, ev.commands);
    assert_eq!(v.evidence.notes, ev.notes);
}

/// A failed command is not verification either: exit code 0 is the whole point.
#[test]
fn a_failing_command_is_not_verification() {
    let ev = evidence(
        vec![file("src/a.rs", 3, 1)],
        vec![run("cargo test -p close-core", 101)],
        &[],
    );
    let v = classify(Terminal::Done, ev, None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
    assert!(v
        .downgrade_reason
        .expect("reason")
        .contains("No successful command"));
}

/// skipped=true is not evidence, whatever exit_code claims. A skipped command
/// alongside a real passing one does not veto the claim.
#[test]
fn a_skipped_command_is_not_verification() {
    let only_skipped = classify(
        Terminal::Done,
        evidence(vec![file("src/a.rs", 3, 1)], vec![skipped("cargo test")], &[]),
        None,
    );
    assert_eq!(
        only_skipped.terminal,
        Terminal::NeedsInput,
        "a skipped command must not prove a Done claim"
    );

    let with_a_real_one = classify(
        Terminal::Done,
        evidence(
            vec![file("src/a.rs", 3, 1)],
            vec![skipped("cargo clippy"), run("cargo test", 0)],
            &[],
        ),
        None,
    );
    assert_eq!(
        with_a_real_one.terminal,
        Terminal::Done,
        "one skipped command must not veto a real one"
    );
}

/// Duplicate paths are one file: counts summed, first-seen order kept, and the
/// merge is applied to the verdict the caller gets back.
#[test]
fn duplicate_file_paths_merge_counts() {
    let ev = evidence(
        vec![
            file("src/a.rs", 3, 1),
            file("src/b.rs", 1, 0),
            file("src/a.rs", 2, 4),
        ],
        vec![run("cargo test", 0)],
        &[],
    );
    let v = classify(Terminal::Done, ev, None);
    assert_eq!(
        v.evidence.files,
        vec![file("src/a.rs", 5, 5), file("src/b.rs", 1, 0)],
        "same path must collapse into one entry with summed counts"
    );

    // And the public helper does the same on its own.
    let mut e = evidence(
        vec![file("x", 1, 1), file("x", 1, 1)],
        vec![],
        &[],
    );
    e.merge_duplicate_files();
    assert_eq!(e.files, vec![file("x", 2, 2)]);
}

/// Empty evidence is a legal input for every claim: no panic, no invented
/// content, and the record stays empty.
#[test]
fn empty_evidence_does_not_panic() {
    for claimed in [
        Terminal::Done,
        Terminal::NeedsInput,
        Terminal::Blocked,
        Terminal::Cancelled,
    ] {
        let v = classify(claimed.clone(), Evidence::default(), None);
        assert_eq!(
            v.evidence,
            Evidence::default(),
            "{claimed:?} must not invent evidence"
        );
        match claimed {
            Terminal::Done => {
                // v1.1.0 merge: nothing touched == nothing to verify.
                assert_eq!(v.terminal, Terminal::Done);
                assert!(v.downgrade_reason.is_none());
            }
            Terminal::Blocked => {
                assert_eq!(v.terminal, Terminal::NeedsInput);
                assert!(v.downgrade_reason.is_some());
            }
            Terminal::Cancelled => assert_eq!(v.terminal, Terminal::Cancelled),
            Terminal::NeedsInput => assert_eq!(v.terminal, Terminal::NeedsInput),
            // v3.0 R3-B: a failure is a fact, not a claim; it is never downgraded.
            Terminal::Failed { .. } => {
                assert!(v.terminal.is_failure());
                assert!(v.downgrade_reason.is_none());
            }
        }
    }
}

/// The wire contract: field names AND order, one exact string. This is the
/// snapshot the GUI/API consumer may rely on; renaming or reordering a field
/// must fail here, not silently change the payload.
#[test]
fn json_snapshot_is_stable() {
    let v = classify(
        Terminal::Blocked,
        evidence(
            vec![file("src/a.rs", 3, 1)],
            vec![run("cargo test -p close-core", 0)],
            &["blocked on network access"],
        ),
        None,
    );
    let json = serde_json::to_string(&v).expect("Verdict must serialise");
    assert_eq!(
        json,
        r#"{"terminal":"blocked","evidence":{"files":[{"path":"src/a.rs","added":3,"removed":1}],"commands":[{"command":"cargo test -p close-core","exit_code":0,"skipped":false}],"notes":["blocked on network access"]},"downgrade_reason":null}"#
    );
    let back: Verdict = serde_json::from_str(&json).expect("Verdict must deserialise");
    assert_eq!(back, v, "the wire shape must round-trip");
}

/// The downgraded shape is part of the wire contract too: snake_case terminal
/// names and an always-present, null-when-null reason field.
#[test]
fn downgrade_json_snapshot_is_stable() {
    let v = classify(
        Terminal::Done,
        evidence(vec![file("src/a.rs", 3, 1)], vec![], &[]),
        None,
    );
    assert_eq!(
        serde_json::to_string(&v).expect("serialise"),
        // v3.0 R14-D (D-10): the downgrade sentence for "wrote, did not verify".
        // The shape of the payload is unchanged — the two new evidence channels
        // are empty here and are skipped on the wire, so this snapshot still
        // pins the exact byte shape an older consumer sees.
        r#"{"terminal":"needs_input","evidence":{"files":[{"path":"src/a.rs","added":3,"removed":1}],"commands":[],"notes":[]},"downgrade_reason":"claimed done without verification evidence (Wrote files but did not verify them; should I run a check, or will you look?)"}"#
    );
}

/// v1.1.0 merge (P0-4): a pure answer is DONE, not a request for input.
///
/// Every ordinary question ("what does this do?") has no file change and no
/// command. Downgrading those to needs_input turned the whole product into a
/// confirmation prompt, which is why this rule exists.
#[test]
fn a_pure_answer_with_no_side_effects_is_done() {
    let v = classify(Terminal::Done, Evidence::default(), None);
    assert_eq!(v.terminal, Terminal::Done);
    assert!(v.downgrade_reason.is_none());
    assert!(v.evidence.files.is_empty() && v.evidence.commands.is_empty());
}

/// ...but one side effect without proof is still a downgrade.
#[test]
fn a_single_file_change_without_any_command_still_downgrades() {
    let ev = evidence(vec![file("src/a.rs", 1, 0)], vec![], &[]);
    let v = classify(Terminal::Done, ev, None);
    assert_eq!(v.terminal, Terminal::NeedsInput);
}
