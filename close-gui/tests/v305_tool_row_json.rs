//! v3.0.5 (B-15) — a tool row NEVER prints raw JSON.
//!
//! The defect (user screenshot): an unknown tool's row read the raw arguments
//! blob, followed by "wrote 9277 bytes…", a path and "2651 tok" on separate
//! lines. Cause: the rowSpec fallback called summarizeArgs(a), whose last
//! resort was JSON.stringify; the payload arrives as {preview: "<raw json>"}
//! whenever the argument parser can only salvage the text.
//!
//! Contract pinned here:
//!   * the row takes the FIRST meaningful string of path / file_path / name /
//!     query / pattern (plus the shell keys) — never a serialized object;
//!   * a value that IS json is not a summary (the salvage preview key);
//!   * nothing usable -> 参数不可用 / parameters unavailable, the B-02
//!     wording, instead of a JSON dump or a blank row;
//!   * raw JSON is still available in the DETAIL pane (the expander);
//!   * the terminal row follows the same rule (close-cli/src/tool_row.rs).

mod common;

use std::path::Path;

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// Run toolLine(name, args, status, result) in the shipped JS, through the
/// same boa harness the other tool-row tests use.
///
/// args_json is the RAW arguments text exactly as the runtime received it, so
/// a test can hand over the truncated payload that caused B-15.
fn tool_line(name: &str, args_json: &str, status: &str, result: &str) -> String {
    let script = format!(
        "var args = {args_json}; print(CloseToolCard.toolLine({name:?}, args, {status:?}, {result:?}));"
    );
    let src = format!("{}\n{}\n{}", web("tool_text.js"), web("tool_card.js"), script);
    common::eval(&src)
}

/// The user's exact payload: a JSON blob rescued into the preview key. Built
/// with serde so the escaping is not hand-written.
fn preview_payload() -> String {
    serde_json::json!({
        "preview": "{\"content\":\"#!/usr/bin/env python3\\nimport sys\"}"
    })
    .to_string()
}

#[test]
fn the_unknown_tool_fallback_never_prints_json() {
    let args = preview_payload();
    let line = tool_line("some_unknown_tool", &args, "success", "wrote 9277 bytes");
    assert!(
        !line.contains('{') && !line.contains('}') && !line.contains("preview"),
        "a row must never contain raw JSON: {line}"
    );
    // v3.0.11: a successful call never says 参数不可用; with nothing usable the
    // shared table names the call and its completed state instead.
    assert!(
        !line.contains("参数不可用") && !line.contains("parameters unavailable"),
        "a successful call must never say 参数不可用: {line}"
    );
    assert_eq!(line, "some_unknown_tool 已完成");
    assert_eq!(line.lines().count(), 1, "a tool row is ONE line: {line}");
    assert!(
        line.chars().count() <= 80,
        "a row is capped at 80 chars: {line}"
    );
}

#[test]
fn the_row_takes_the_first_meaningful_string_in_the_documented_order() {
    let line = tool_line("some_unknown_tool", r#"{"path":"/tmp/a.py","name":"x"}"#, "success", "");
    assert!(line.contains("/tmp/a.py"), "path must lead: {line}");

    let line = tool_line("some_unknown_tool", r#"{"file_path":"/tmp/b.py"}"#, "success", "");
    assert!(line.contains("/tmp/b.py"), "file_path must be used: {line}");

    let line = tool_line("some_unknown_tool", r#"{"name":"alpha","query":"q"}"#, "success", "");
    assert!(line.contains("alpha"), "name must be used: {line}");

    let line = tool_line("some_unknown_tool", r#"{"query":"find the thing"}"#, "success", "");
    assert!(line.contains("find the thing"), "query must be used: {line}");

    let line = tool_line("some_unknown_tool", r#"{"pattern":"TODO"}"#, "success", "");
    assert!(line.contains("TODO"), "pattern must be used: {line}");
}

#[test]
fn a_serialized_object_is_not_summary_text() {
    let line = tool_line(
        "some_unknown_tool",
        r#"{"options":{"deep":true}}"#,
        "success",
        "",
    );
    assert!(
        !line.contains('{') && !line.contains("deep"),
        "a nested object is not a summary: {line}"
    );
    // v3.0.11: success never says 参数不可用; it names the call and its state.
    assert!(
        !line.contains("参数不可用") && !line.contains("parameters unavailable"),
        "a successful call must never say 参数不可用: {line}"
    );
    assert!(line.contains("已完成"), "the row still names the call and its state: {line}");
}

#[test]
fn a_known_tool_keeps_its_own_template_and_a_failed_row_still_says_why() {
    // read_file has its OWN template: it names the file and the scope. The
    // fallback change must not touch it.
    let line = tool_line("read_file", r#"{"path":"/tmp/x.rs"}"#, "success", "1  fn main() {}");
    assert!(
        line.contains("x.rs"),
        "read_file still names the file: {line}"
    );
    assert!(
        !line.contains('/'),
        "the row names the file, not the whole path: {line}"
    );

    let args = preview_payload();
    let line = tool_line("some_unknown_tool", &args, "error", "boom: no such tool");
    assert!(
        line.contains("失败") || line.contains("failed"),
        "a failed row must still say it failed: {line}"
    );
    assert_eq!(line.lines().count(), 1, "still one line: {line}");
}

/// The raw JSON is still visible where it belongs: the detail pane.
#[test]
fn the_raw_arguments_stay_available_in_the_detail_pane() {
    let js = web("tool_card.js");
    assert!(js.contains("tool-detail"), "the expander must still exist");
    // argsTextOf is the ONE place the arguments become text, and the detail
    // pane is its only consumer: raw JSON is welcome there, and nowhere else.
    assert!(
        js.contains("function argsTextOf(args)") && js.contains("JSON.stringify(args)"),
        "the detail pane still prints the arguments as JSON: that is where it belongs"
    );
    // The row path must not reach for it.
    let row_start = js.find("function rowSpec(").expect("rowSpec");
    let row_end = js[row_start..].find("function ").map(|i| row_start + i).unwrap_or(js.len());
    let row = &js[row_start..row_end.max(row_start)];
    assert!(
        !row.contains("argsTextOf"),
        "the row must not print the argument text: {row}"
    );
}

/// The terminal row obeys the same rule — one front end, one contract.
#[test]
fn the_terminal_row_follows_the_same_rule() {
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("close-cli/src/tool_row.rs"),
    )
    .expect("read close-cli/src/tool_row.rs");
    assert!(
        !src.contains("head_line(args,"),
        "the CLI row must not fall back to the raw first line"
    );
    for key in ["\"path\"", "\"file_path\"", "\"name\"", "\"query\"", "\"pattern\""] {
        assert!(src.contains(key), "the CLI fallback must probe {key}");
    }
    assert!(
        src.contains("!s.starts_with('{')"),
        "a value that IS json must be refused by the CLI too"
    );
}
