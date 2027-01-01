//! v3.0.3 B-01 / B-02 — the edit row tells the truth about a change and about
//! a failure.
//!
//! B-01: "Edited X +156 ?" -- the removed count was unknown because a write_file
//! payload does not carry what it replaced. The runtime now measures it from the
//! journal before-image against the file on disk, and the row uses that pair.
//! A created file says new file; only an unmeasurable pair keeps "?", and the
//! reason travels with the event.
//!
//! B-02: a successful call whose ARGUMENTS could not be parsed was drawn as a
//! FAILED row. The rule is one line: the row fails when the tool status says so.

mod common;

use std::path::Path;

fn web(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name),
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn run(script: &str) -> String {
    let src = format!("{}\n{}\n{}", web("tool_text.js"), web("tool_card.js"), script);
    common::eval(&src)
}

#[test]
fn a_measured_change_replaces_the_question_mark() {
    let out = run(
        r#"
var args = { path: "/tmp/X", content: "line one\nline two" };
var extra = { edit: { added: 3, removed: 2 } };
print(CloseToolCard.toolLine("write_file", args, "ok", "wrote the file", extra));
"#,
    );
    assert!(
        out.contains("Edited X +3 -2"),
        "measured +N/-M must be printed, got: {out}"
    );
    assert!(!out.contains("?"), "no placeholder when measured: {out}");
}

#[test]
fn a_created_file_says_new_file() {
    let out = run(
        r#"
var args = { path: "/tmp/Y", content: "line one" };
var extra = { edit: { newFile: true } };
print(CloseToolCard.toolLine("create_file", args, "ok", "created", extra));
"#,
    );
    assert!(out.contains("new file"), "a created file is not a diff: {out}");
}

#[test]
fn without_a_measurement_the_question_mark_stays() {
    let out = run(
        r#"
var args = { path: "/tmp/X", content: "line one\nline two" };
print(CloseToolCard.toolLine("write_file", args, "ok", "wrote the file", {}));
"#,
    );
    assert!(out.contains("?"), "an unmeasured count must stay honest: {out}");
    assert!(!out.contains("new file"), "an overwrite is not a new file: {out}");
}

#[test]
fn success_and_failure_are_decided_by_the_tool_status_only() {
    let out = run(
        r#"
print(CloseToolCard.rowFailed("ok"));
print(CloseToolCard.rowFailed("error"));
"#,
    );
    assert_eq!(out, "false\ntrue", "got: {out}");

    // The old condition is what made a written file read as failed. It must be
    // gone from the one place that paints the mark.
    let js = web("tool_card.js");
    assert!(
        js.contains("if (rowFailed(lineStatus))"),
        "updateRow must decide the failure mark from the status"
    );
    assert!(
        !js.contains("|| spec.noParams"),
        "missing parameters must never set the failure mark"
    );
}

#[test]
fn a_note_is_carried_but_never_invents_a_count() {
    let out = run(
        r#"
var withNote = CloseToolCard.editMeasured({ edit: { note: "\u{5907}\u{4efd}\u{8bfb}\u{4e0d}\u{5230}" } });
var measured = CloseToolCard.editMeasured({ edit: { added: 0, removed: 4 } });
print(withNote === null);
print(measured === null);
print(measured.added + "/" + measured.removed);
"#,
    );
    assert_eq!(
        out,
        "true\nfalse\n0/4",
        "a note alone is not a measurement; a real zero is: {out}"
    );
}
