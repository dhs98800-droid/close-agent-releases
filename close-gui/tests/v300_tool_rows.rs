//! v3.0 (#7): a tool row must say what it ran.
//!
//! The defect was never "the row is missing" --- it was that the row was an
//! opaque label ("run 1 command") while the one thing the user wants to check,
//! the command itself, sat folded away in the arguments.
//!
//! A JS unit test cannot run here (no node in this environment), so the contract
//! is pinned at the two places that decide it: the argument summary used for the
//! head line, and the fact that the head line uses it at all.

const TOOL_CARD: &str = include_str!("../web/tool_card.js");

fn between(start: &str, end: &str) -> &'static str {
    let at = TOOL_CARD.find(start).unwrap_or_else(|| panic!("{start} is gone"));
    let tail = &TOOL_CARD[at..];
    let stop = tail.find(end).unwrap_or_else(|| panic!("{end} is gone"));
    &tail[..stop]
}

#[test]
fn the_command_leads_the_row() {
    // v3.0.5 (B-15): the summary is no longer a chain of ifs - it walks ONE
    // ordered key list, so the order is the contract and it is asserted here.
    let keys = between("var ARG_KEYS = [", "];");
    let f = between("function summarizeArgs(", "function argsTextOf(");
    assert!(
        f.contains("ARG_KEYS"),
        "the summary must be driven by the ordered key list"
    );
    // run_shell's primary argument is command: without it the row shows JSON.
    let cmd = keys.find("\"command\"").expect("command key");
    let code = keys.find("\"code\"").expect("code key");
    assert!(
        cmd < code,
        "command must be probed before the generic code blob"
    );
    // And it must still be rendered with the shell prefix, not as a bare word.
    assert!(
        f.contains("return \"$ \" + clip(a[k], 90)"),
        "a shell command leads with $ so the row reads as a command"
    );
}

#[test]
fn a_multiline_command_cannot_break_the_row() {
    let f = between("function clip(", "function summarizeArgs(");
    assert!(
        f.contains(".replace(/\\s+/g, \" \")"),
        "a heredoc in the command must collapse to one line"
    );
}

#[test]
fn the_head_line_is_built_by_the_pure_line_function() {
    // v3.0 R6-A: the visible row is built from the SAME parts toolLine() renders
    // (rowSpec -> rowParts), so the text a snapshot pins and the text on screen
    // are one sentence — not a name plus a separately assembled preview.
    let f = between("const rowOf = rowSpec(", "main.appendChild(nameEl)");
    assert!(
        f.contains("rowSpec("),
        "the visible row must come from the pure row spec, not ad-hoc DOM text"
    );
    assert!(
        f.contains("buildRowLine("),
        "the row DOM must be built by the one renderer"
    );
    assert!(
        f.contains("spec.error || spec.result"),
        "the row needs the result to report counts"
    );
    // And the text-only entry point still exists for the snapshot test.
    let text_only = between("function toolLine(", "function toolVerb(");
    assert!(text_only.contains("rowText("), "{text_only}");
}
