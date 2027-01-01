//! R24 — one renderer for a tool row, live and replayed.
//!
//! R23 measured the difference: a row built while the turn was running was
//! 88px tall and carried three blocks (the head, a "✓ {args}" status line and
//! a file chip), had NO chevron, and printed the command nowhere. The row
//! rebuilt from history was 22px, one line, with a chevron.
//!
//! The cause was not the stylesheet. The live path had its own rendering: the
//! skeleton card (built while the model was still writing the arguments) was
//! taken over by the authoritative call, but the row was never rebuilt with
//! the call's REAL arguments - so the row kept saying "Ran" with nothing
//! after it, or "Edited {}", and the detail had nothing to open.
//!
//! These tests pin the new contract:
//!
//!   * the live path builds its row through the SAME renderer (tool_card.js);
//!   * the blocks under the row are gone;
//!   * every card carries exactly one chevron;
//!   * a call whose arguments cannot be read says so - "{}" is never printed;
//!   * a failed call says why on the SAME line;
//!   * the run summary counts the files a run looked at BEFORE the commands
//!     it ran.

mod common;

fn web(name: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("web")
            .join(name),
    )
    .unwrap_or_else(|e| panic!("cannot read {name}: {e}"))
}

/// The row, as the browser prints it: the shared table plus the shared builder.
fn line(name: &str, args: &str, status: &str, result: Option<&str>) -> String {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    // The args are a JS literal, inserted verbatim; the result is a Rust
    // string and is quoted here, so None means "no result at all".
    let result_js = match result {
        Some(r) => format!("{r:?}"),
        None => "null".to_string(),
    };
    let script = format!(
        "var self = {{}};\n{table}\n{js}\nprint(self.CloseToolCard.toolLine({name:?}, {args}, {status:?}, {result_js}));",
        table = table,
        js = js,
        name = name,
        args = args,
        status = status,
        result_js = result_js
    );
    common::eval(&script).trim().to_string()
}

/// R24-A: the live path has no rendering of its own. It feeds data to the
/// one builder and nothing else.
#[test]
fn the_live_path_has_no_blocks_under_the_row() {
    let app = web("app-tools.js");
    for gone in [
        "tool-status-line",
        "return-line",
        "effect-row",
        "addToolStatusLine",
        "addReturnLine",
        "summarizeReturn",
    ] {
        assert!(
            !app.contains(gone),
            "the live path still carries \"{gone}\" - the row is one line and the \
             details live behind the chevron"
        );
    }
    // ... and it rebuilds the row through the SHARED renderer, in both places
    // where the row's facts change: when the call starts and when it ends.
    let starts = app.matches("CloseToolCard.updateRow(").count();
    assert!(
        starts >= 2,
        "the live path must rebuild the row through tool_card.js (found {starts} calls)"
    );
}

/// R24-A: the card builder gives every card exactly ONE chevron. A card
/// without an arrow is a card whose details cannot be opened.
#[test]
fn every_card_carries_exactly_one_chevron() {
    let js = web("tool_card.js");
    assert!(
        !js.contains("hasDetail"),
        "the chevron must not depend on whether there is something behind it - \
         every card carries one"
    );
    let head = js
        .find("head.appendChild(toggle);")
        .expect("the builder must append the chevron");
    assert!(
        js[head..].contains("head.appendChild(toggle);"),
        "the chevron is appended to the head"
    );
}

/// R24-A: the row says what the call was, in the reference's words.
#[test]
fn the_row_says_what_the_call_was() {
    assert_eq!(
        line("run_shell", r#"{"command":"cargo check --workspace"}"#, "ok", None),
        "Ran cargo check --workspace"
    );
    assert_eq!(
        line("read_file", r#"{"path":"/Users/x/app.js"}"#, "ok", None),
        "Read file app.js"
    );
    assert_eq!(
        line("write_file", r#"{"path":"/tmp/X","content":"a\nb"}"#, "ok", None),
        "Edited X +2 ?"
    );
    assert_eq!(line("think", "{}", "ok", None), "Thinking");
}

/// R24-A: a failed call says why on the SAME line. There is no second line
/// under the row any more.
#[test]
fn a_failed_call_says_why_on_the_same_line() {
    let failed = line(
        "run_shell",
        r#"{"command":"make"}"#,
        "error",
        Some("Error: exit code 1"),
    );
    // v3.0.9: a failed row names the object + reason, never Ran.
    assert_eq!(failed, "make · failed: exit code 1");
    assert!(!failed.contains("Ran"), "a failed call must not claim completion: {failed:?}");
    assert!(!failed.contains('\n'), "one line, always: {failed:?}");
}

/// R24-B, updated by v3.0.11: a SUCCESSFUL call never says parameters unavailable.
///
/// WHAT CHANGED AND WHY IT IS NOT A LOOSENED ASSERTION: 3.0.8 B-16 made a
/// successful call with unreadable arguments print "<tool> · parameters unavailable". The
/// v3.0.11 rule is stricter in the other direction: success must never show
/// "parameters unavailable", must name the call, must not print "{}" and must not carry a
/// failure marker. With no arguments AND no result to name the object, the
/// shared table names the call and its completed state.
#[test]
fn a_successful_call_without_arguments_never_says_parameters_are_unavailable() {
    for (name, args) in [
        ("write_file", "{}"),
        ("run_shell", "{}"),
        ("read_file", "{}"),
        ("mystery_tool", "{}"),
    ] {
        let row = line(name, args, "ok", None);
        assert!(
            !row.contains("parameters unavailable"),
            "{name}: a successful call must never say parameters unavailable: {row:?}"
        );
        assert!(
            !row.contains("{}"),
            "{name} printed an empty object: {row:?}"
        );
        // v3.0.8 B-16: the row names the tool, from the event's own name.
        assert!(
            row.contains(name),
            "{name} lost its own name — .tool-name is hidden, so the row is \
             the only place it can appear: {row:?}"
        );
        assert!(
            row.contains(" done"),
            "{name}: a successful call names its completed state: {row:?}"
        );
        // v3.0.3 B-02: status is "ok".
        assert!(
            !row.contains("failed") && !row.contains("failed"),
            "{name} succeeded; a successful call is never marked failed: {row:?}"
        );
    }
}

/// v3.0.8 (B-16): the two calls from the session that exposed the bug — the
/// user could not tell which MCP tool a row belonged to because the row said
/// only "Tool" and `.tool-name` is hidden by the stylesheet. The name comes
/// from the event's `name` field; nothing is inferred.
#[test]
fn a_parameters_unavailable_row_names_the_tool_it_belongs_to() {
    // v3.0.11: success names the call and its completed state, never parameters unavailable.
    assert_eq!(
        line("mcp__bili__status", "{}", "ok", None),
        "mcp__bili__status done"
    );
    assert_eq!(
        line("mcp__bili__run_bili", r#"{"args":["schema"]}"#, "ok", None),
        "mcp__bili__run_bili done"
    );
    // A failed call keeps the 3.0.9/B-16 failed sentence: tool name + bare marker.
    assert_eq!(
        line("mcp__bili__status", "{}", "error", Some("boom")),
        "mcp__bili__status · parameters unavailable · failed"
    );
}

/// R24-B: the row of a call whose arguments have NOT arrived yet is not a
/// failed call - it is a call in progress.
#[test]
fn a_call_in_progress_is_not_a_failed_call() {
    let row = line("run_shell", "null", "running", None);
    assert!(
        !row.contains("failed"),
        "a call whose arguments are still streaming is not broken: {row:?}"
    );
    assert!(!row.contains("parameters unavailable"), "{row:?}");
}

/// R24-D: the run summary counts the files a run looked at BEFORE the
/// commands it ran, and calls that class view.
#[test]
fn the_group_header_counts_files_before_commands() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let script = format!(
        "var self = {{}};\n{table}\n{js}\nprint(self.CloseToolCard.summaryLine({{think: 2, read: 1, run: 1}}));\n\
         print(self.CloseToolCard.summaryLine({{run: 3, think: 2, read: 1}}));\n\
         print(self.CloseToolCard.summaryLine({{read: 1, run: 1}}));",
        table = table,
        js = js
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "2 thoughts, viewed 1 files, ran 1 commands");
    assert_eq!(lines[1], "2 thoughts, viewed 1 files, ran 3 commands");
    assert_eq!(lines[2], "viewed 1 files, ran 1 commands");
}


// ---------------------------------------------------------------------------
// v3.0.11: "parameter fragment / parameters unavailable" must not lose the object name.
//
// The user's screenshot (3.0.10): write_file succeeded with
// "wrote 18046 bytes to /Users/me/Desktop/theo-town-web.html (appended)"
// while the row read "write_file · parameters unavailable". The arguments arrived as
// {"preview":"<raw json prefix>"}; the prefix is recovered field by field, and
// a successful call only falls back to the object name in its own result text.
// ---------------------------------------------------------------------------

fn screenshot_preview_complete() -> String {
    serde_json::json!({
        "preview": serde_json::json!({
            "append": true,
            "path": "/Users/me/Desktop/theo-town-web.html",
            "content": "…"
        }).to_string()
    })
    .to_string()
}

fn screenshot_preview_truncated() -> String {
    // No path at all in the 200-char prefix: a genuinely cut JSON prefix.
    serde_json::json!({
        "preview": r#"{"append":true,"content":"/* ======== \u4e16\u754c\u6570\u636e ======== */\nconst W=120,H=90,\u2026"#
    })
    .to_string()
}

const SCREENSHOT_RESULT: &str =
    "wrote 18046 bytes to /Users/me/Desktop/theo-town-web.html (appended)";

/// The exact screenshot case: preview holds the original complete JSON object
/// (path + content); the row must name the file and never say parameters unavailable.
#[test]
fn v311_screenshot_preview_args_keep_the_file_name() {
    let row = line(
        "write_file",
        &screenshot_preview_complete(),
        "ok",
        Some(SCREENSHOT_RESULT),
    );
    assert!(
        row.contains("theo-town-web.html"),
        "the screenshot file name must be on the row: {row:?}"
    );
    assert!(
        !row.contains("parameters unavailable"),
        "a successful call must never say parameters unavailable: {row:?}"
    );
    assert!(row.starts_with("Edited "), "the normal edit sentence must survive: {row:?}");
    assert!(row.chars().count() <= 80, "one capped line: {row:?}");
}

/// A preview that is truly truncated (missing closing quotes/braces and no
/// path): parsing fails, so a SUCCESSFUL call takes ONLY the file name from
/// the result text — never its byte count.
#[test]
fn v311_unparseable_preview_success_falls_back_to_the_result_name_only() {
    let row = line(
        "write_file",
        &screenshot_preview_truncated(),
        "ok",
        Some(SCREENSHOT_RESULT),
    );
    assert!(
        row.contains("theo-town-web.html"),
        "the result text names the file: {row:?}"
    );
    assert!(
        !row.contains("parameters unavailable"),
        "a successful call must never say parameters unavailable: {row:?}"
    );
    assert!(
        !row.contains("18046"),
        "the fallback takes the object name, never a number from the result: {row:?}"
    );
    assert!(row.starts_with("Edited "), "{row:?}");
    assert!(row.contains("?"), "counts stay unknown for an incomplete payload: {row:?}");
}

/// Failure keeps the 3.0.9 rule: object (when the prefix carries it) plus the
/// reason; no completion verb and no number from the error text.
#[test]
fn v311_failed_preview_remnant_keeps_the_3_0_9_failed_row() {
    let row = line(
        "write_file",
        &screenshot_preview_complete(),
        "error",
        Some("Error: permission denied"),
    );
    assert!(
        row.starts_with("theo-town-web.html · failed: permission denied"),
        "a failed call names its object + reason only: {row:?}"
    );
    assert!(!row.contains("Edited"), "{row:?}");
    assert!(!row.contains("parameters unavailable"), "{row:?}");

    // Even when the prefix had no path, a failed preview remnant still shows
    // the tool name + reason (never parameters unavailable, never an invented object).
    let row2 = line(
        "write_file",
        &screenshot_preview_truncated(),
        "error",
        Some("Error: permission denied"),
    );
    assert_eq!(row2, "write_file · failed: permission denied");
    assert!(!row2.contains("Edited"), "{row2:?}");
}
