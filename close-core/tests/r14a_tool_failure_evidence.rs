//! v3.0 R14-A (D-01) — a failed tool call is evidence, and it decides the turn.
//!
//! The defect this file pins: the evidence record had two channels only, files
//! and commands. A refused write produces neither, so a turn whose single act
//! was a failure looked exactly like a pure answer and was reported `Done` —
//! a green "Done" over an empty evidence panel, while the tool card in the same
//! conversation said `status=error`.
//!
//! Every rule here is a REVERSE-verifiable one: delete the `failures` channel or
//! the guard in `classify`, and these tests fail.

use close_core::agent::TurnEvidence;
use close_core::journal::FileChange;
use close_core::turn_outcome::{
    classify, tool_failure_terminal, CommandRun, Evidence, FileChange as EvFile, Terminal,
    ToolFailure,
};

fn failure(tool: &str, cause: &str) -> ToolFailure {
    ToolFailure {
        tool: tool.to_string(),
        stage: close_core::turn_outcome::failure_stage(cause).to_string(),
        cause: cause.to_string(),
    }
}

fn file(path: &str) -> EvFile {
    EvFile {
        path: path.to_string(),
        added: 1,
        removed: 0,
    }
}

fn ok_run(command: &str) -> CommandRun {
    CommandRun {
        command: command.to_string(),
        exit_code: 0,
        skipped: false,
    }
}

fn ev(files: Vec<EvFile>, commands: Vec<CommandRun>, failures: Vec<ToolFailure>) -> Evidence {
    Evidence {
        files,
        commands,
        notes: Vec::new(),
        failures,
        verified_reads: Vec::new(),
    }
}

/// THE defect. A turn whose only outcome was a refused write claims Done; it
/// must settle `failed/tool`, keep the failure in the evidence, and invent no
/// downgrade reason (a failure is a fact, not a claim to audit).
#[test]
fn a_turn_whose_only_outcome_is_a_failed_write_is_not_done() {
    let evidence = ev(
        vec![],
        vec![],
        vec![failure("write_file", "Error: permission denied (os error 13)")],
    );
    let v = classify(Terminal::Done, evidence.clone(), None);
    match &v.terminal {
        Terminal::Failed { stage, cause } => {
            assert_eq!(stage, "tool", "the turn died in the tool layer");
            assert!(
                cause.contains("write_file"),
                "the cause must name the tool, got {cause:?}"
            );
            assert!(
                cause.contains("permission denied"),
                "the cause must quote the real reason, got {cause:?}"
            );
        }
        other => panic!("a failed-only turn must not settle as {other:?}"),
    }
    assert_eq!(
        v.downgrade_reason, None,
        "a failure is reported as itself, not as a downgrade"
    );
    assert_eq!(
        v.evidence.failures, evidence.failures,
        "the failure must survive into the record"
    );
}

/// The failure judgement runs BEFORE `no_side_effects` — the exact short-circuit
/// that produced the false "Done". Both channels empty is still a pure answer
/// only when nothing was attempted.
#[test]
fn empty_files_and_commands_are_not_enough_to_be_done_when_a_tool_failed() {
    let pure_answer = classify(Terminal::Done, Evidence::default(), None);
    assert_eq!(
        pure_answer.terminal,
        Terminal::Done,
        "a real pure answer is untouched by this fix"
    );

    let attempted_and_failed = classify(
        Terminal::Done,
        ev(vec![], vec![], vec![failure("grep_files", "no such directory")]),
        None,
    );
    assert!(
        attempted_and_failed.terminal.is_failure(),
        "an attempted-but-failed turn must not be reported done, got {:?}",
        attempted_and_failed.terminal
    );
}

/// A failure alongside real work is the ordinary "tried, fixed, carried on"
/// shape: it must not veto a turn that has proof of its own.
#[test]
fn a_failure_alongside_verified_work_does_not_veto_the_turn() {
    let v = classify(
        Terminal::Done,
        ev(
            vec![file("src/a.rs")],
            vec![ok_run("cargo test -p close-core")],
            vec![failure("read_file", "no such file or directory")],
        ),
        None,
    );
    assert_eq!(v.terminal, Terminal::Done);
    assert_eq!(v.evidence.failures.len(), 1, "and the failure is still on record");
}

/// One successful side effect is enough for the turn to be judged by what it
/// DID: a write with no verification is a question for the user (rule 2), not a
/// failure.
#[test]
fn a_write_with_a_failure_beside_it_is_a_question_not_a_failure() {
    let v = classify(Terminal::Done, ev(vec![file("src/a.rs")], vec![], vec![failure("grep_files", "no such directory")]), None);
    assert_eq!(v.terminal, Terminal::Done);
    assert_eq!(v.downgrade_reason, None);
    assert_eq!(v.evidence.files.len(), 1);
    assert_eq!(v.evidence.failures.len(), 1, "failure fact still recorded verbatim");
}

/// A Stop is the user's intent and outranks the turn's own accounting.
#[test]
fn cancelled_outranks_a_failure() {
    let v = classify(
        Terminal::Cancelled,
        ev(vec![], vec![], vec![failure("write_file", "permission denied")]),
        None,
    );
    assert_eq!(v.terminal, Terminal::Cancelled);
}

/// The wire: failures travel with the verdict, and an older payload keeps its
/// exact shape because the channel is skipped when empty.
#[test]
fn the_failure_reaches_the_wire_and_an_empty_record_is_unchanged() {
    let with = classify(
        Terminal::Done,
        ev(vec![], vec![], vec![failure("write_file", "permission denied")]),
        None,
    );
    let json = serde_json::to_string(&with).expect("serialise");
    // The terminal stays the bare wire string the frontend switches on;
    // stage/cause travel as SIBLING fields on the event (see Terminal's
    // Serialize impl), so the verdict itself cannot carry them back.
    assert!(json.contains(r#""terminal":"failed""#), "got {json}");
    assert!(json.contains(r#""failures":[{"tool":"write_file""#), "got {json}");
    assert!(json.contains(r#""stage":"write""#), "got {json}");
    assert!(json.contains(r#""cause":"permission denied""#), "got {json}");
    let back: close_core::turn_outcome::Verdict = serde_json::from_str(&json).expect("parse");
    assert_eq!(
        back.evidence, with.evidence,
        "the evidence, failures included, must round-trip"
    );
    assert_eq!(back.terminal.as_wire(), "failed");
    assert!(
        back.terminal.is_failure(),
        "a bare \"failed\" must never come back as done"
    );

    let empty = serde_json::to_string(&classify(Terminal::Done, Evidence::default(), None))
        .expect("serialise");
    assert!(
        !empty.contains("failures"),
        "an empty channel must not appear on the wire: {empty}"
    );
}

/// The loop collects this through TurnEvidence; the stage is inferred by the
/// same classifier the rest of the product uses.
#[test]
fn recording_a_failed_tool_names_it_and_makes_the_turn_failed() {
    let mut e = TurnEvidence::new();
    e.record_tool_failure("write_file", "Error: Permission denied (os error 13)\nstack ...");
    assert!(e.has_unrecovered_failure());
    let failures = &e.as_evidence().failures;
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].tool, "write_file");
    assert_eq!(failures[0].stage, "write");
    assert_eq!(
        failures[0].cause, "Error: Permission denied (os error 13)",
        "only the first line is kept"
    );

    // Several attempts are several records, in call order.
    e.record_tool_failure("read_file", "Error: no such file or directory");
    assert_eq!(e.as_evidence().failures.len(), 2);
    assert_eq!(e.as_evidence().failures[1].tool, "read_file");
}

/// A recorded command is work, so the failure is no longer the turn's only
/// outcome.
#[test]
fn a_failure_next_to_a_recorded_command_is_not_unrecovered() {
    let mut e = TurnEvidence::new();
    e.record_command(Some(ok_run("cargo build")));
    e.record_tool_failure("grep_files", "no such directory");
    assert!(!e.has_unrecovered_failure());
}

/// The terminal builder names the first failure; with none it still says tool.
#[test]
fn the_terminal_builder_is_total() {
    let t = tool_failure_terminal(&ev(
        vec![],
        vec![],
        vec![failure("write_file", "permission denied")],
    ));
    assert!(matches!(t, Terminal::Failed { ref stage, .. } if stage == "tool"));
    let none = tool_failure_terminal(&Evidence::default());
    assert!(
        matches!(none, Terminal::Failed { ref stage, .. } if stage == "tool"),
        "no failure still reports the tool stage rather than a bare panicking None"
    );
}

/// The journal path the loop records is absolute; the failure channel is
/// independent of it, so a refused write leaves the files channel empty — which
/// is exactly why the failure channel had to exist.
#[test]
fn a_refused_write_leaves_files_empty_and_the_failure_recorded() {
    let mut e = TurnEvidence::new();
    e.record_journal(
        "write_file",
        &[] as &[FileChange],
    );
    e.record_tool_failure("write_file", "Error: write to /ro/a.txt denied by sandbox");
    assert!(e.as_evidence().files.is_empty());
    assert!(e.has_unrecovered_failure());
    assert!(
        matches!(classify(Terminal::Done, e.finish(), None).terminal, Terminal::Failed { .. }),
        "this is the exact shape that used to be reported as done"
    );
}
