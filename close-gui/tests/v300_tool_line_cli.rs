//! v3.0 R6-C: one sentence, two front ends.
//!
//! The GUI and the CLI each draw a tool row, and until R6 they drew different
//! sentences (Chinese i18n on one side, Rust string literals on the other). The
//! fix is one template table plus one row builder per side; the risk that
//! remains is that the two BUILDERS fill the table differently. This test is the
//! guard: the same fixture is rendered by the real JavaScript in boa and by the
//! real Rust the terminal calls, and the two strings must be identical.

mod common;

fn web(name: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("web")
            .join(name),
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

struct Case {
    name: &'static str,
    args: &'static str,
}

/// The fixtures every tool class shares. Results are deliberately absent: the
/// CLI row does not receive a payload (a persisted call keeps args and status
/// only), so a count that needs one reads "unknown" on BOTH sides -- which is exactly
/// the kind of agreement this test exists to prove.
const CASES: &[Case] = &[
    Case { name: "run_shell", args: r#"{"command":"cargo test --workspace"}"# },
    Case { name: "read_file", args: r#"{"path":"/Users/x/app.js","offset":12,"limit":29}"# },
    Case { name: "write_file", args: r#"{"path":"/tmp/X","content":"a\nb\nc"}"# },
    Case { name: "apply_patch", args: r#"{"path":"/src/a.rs","patch":"@@ -1,2 +1,2 @@\n-fn old() {}\n+fn new() {}\n let keep = 1;"}"# },
    Case { name: "grep_files", args: r#"{"pattern":"parseConfig"}"# },
    Case { name: "list_dir", args: r#"{"path":"/tmp/p2-task"}"# },
    Case { name: "find_symbol", args: r#"{"name":"main"}"# },
    Case { name: "find_references", args: r#"{"name":"parse"}"# },
    Case { name: "web_search", args: r#"{"query":"rust async runtime"}"# },
    Case { name: "fetch_page", args: r#"{"url":"https://example.com/docs/page"}"# },
    Case { name: "spawn_agent", args: r#"{"task":"\u68c0\u67e5\u4f9d\u8d56\u91cc\u6709\u6ca1\u6709\u5df2\u77e5\u6f0f\u6d1e"}"# },
    Case { name: "consult_advisor", args: r#"{"model":"gpt-6.2-sol"}"# },
    Case { name: "todo_write", args: r#"{"todos":[{"t":1},{"t":2},{"t":3},{"t":4},{"t":5}]}"# },
    Case { name: "ask_user", args: r#"{"question":"\u8981\u8986\u76d6\u65e7\u6587\u4ef6\u5417\uff1f"}"# },
    Case { name: "tool_help", args: r#"{"name":"run_shell"}"# },
    Case { name: "use_skill", args: r#"{"name":"pdf"}"# },
    Case { name: "view_task", args: r#"{"id":"t-42"}"# },
    Case { name: "generate_image", args: r#"{"prompt":"a red square on white","size":"512x512"}"# },
    Case { name: "delete_file", args: r#"{"path":"/tmp/old.txt"}"# },
    Case { name: "workspace_open", args: r#"{"action":"open","target":"http://127.0.0.1"}"# },
    // v4.0.0: the 4.0 tool families (automation, memory, fork/delegate, context) share one row table too.
    Case { name: "schedule_create", args: r#"{"title":"\u6bcf\u65e5\u6e05\u7406\u65e7\u65e5\u5fd7","prompt":"\u6e05\u7406","timing":{"kind":"daily","time":"09:00","time_zone":"UTC"}}"# },
    Case { name: "schedule_list", args: r#"{}"# },
    Case { name: "schedule_view", args: r#"{"id":"sch-1"}"# },
    Case { name: "schedule_edit", args: r#"{"id":"sch-1","action":"pause"}"# },
    Case { name: "get_goal", args: r#"{}"# },
    Case { name: "create_goal", args: r#"{"objective":"\u5b8c\u6210 4.0.0 \u4ea4\u4ed8"}"# },
    Case { name: "update_goal", args: r#"{"goal_id":"g-1","revision":2,"action":"pause"}"# },
    Case { name: "team_task_create", args: r#"{"subject":"\u8865\u9f50\u6587\u6863","description":"\u5199\u6e05\u53e3\u5f84"}"# },
    Case { name: "team_task_list", args: r#"{}"# },
    Case { name: "team_task_get", args: r#"{"task_id":"t-1"}"# },
    Case { name: "team_task_update", args: r#"{"task_id":"t-1","expected_revision":1,"action":"claim"}"# },
    Case { name: "workflow", args: r#"{"definition":"release-check"}"# },
    Case { name: "ralph", args: r#"{"objective":"\u628a\u6d4b\u8bd5\u4fee\u7eff"}"# },
    Case { name: "memory_write", args: r#"{"text":"CI \u7528 cargo nextest","id":"ci","scope":"project"}"# },
    Case { name: "memory_search", args: r#"{"query":"nextest"}"# },
    Case { name: "memory_list", args: r#"{}"# },
    Case { name: "memory_delete", args: r#"{"id":"ci"}"# },
    Case { name: "fork_agent", args: r#"{"task":"\u68c0\u67e5\u4f9d\u8d56\u6f0f\u6d1e"}"# },
    Case { name: "delegate_external_agent", args: r#"{"provider":"stream-json","task":"\u5ba1\u67e5\u8fd9\u4e2a\u8865\u4e01"}"# },
    Case { name: "context_budget", args: r#"{}"# },
    Case { name: "context_checkpoint", args: r#"{"summary":"\u9636\u6bb5\u6027\u68c0\u67e5\u70b9"}"# },
    Case { name: "new_context_window", args: r#"{}"# },
];


/// v4.0.0 (DOC-19): every model-exposed tool resolves to a dedicated
/// `line.<tool>` template or a shared family/core template. A new tool cannot
/// ship with only the generic `line.unknown` fallback.
#[test]
fn every_model_exposed_tool_has_a_dedicated_or_family_line_template() {
    let table = close_core::tool_text::table();
    const SHARED: &[&str] = &[
        "run_shell", "read_file", "write_file", "apply_patch", "grep_files", "list_dir",
        "find_symbol", "find_references", "web_search", "fetch_page", "spawn_agent",
        "consult_advisor", "todo_write", "ask_user", "tool_help", "use_skill", "view_task",
        "generate_image", "delete_file",
    ];
    const PREFIXES: &[&str] = &["terminal_", "document_", "session_", "workspace_"];
    let mut missing: Vec<&str> = Vec::new();
    for name in close_core::tools::MODEL_EXPOSED_TOOLS {
        let key = format!("line.{name}");
        let dedicated = table.template("zh", &key).is_some() && table.template("en", &key).is_some();
        let family = PREFIXES.iter().any(|p| name.starts_with(p));
        let shared = SHARED.contains(name);
        if !(dedicated || family || shared) {
            missing.push(name);
        }
    }
    assert!(
        missing.is_empty(),
        "model-exposed tools without a dedicated or shared line template: {missing:?}"
    );
}

/// The GUI line for one fixture, as the browser would print it.
fn gui_rows() -> Vec<String> {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let cases: Vec<String> = CASES
        .iter()
        .map(|c| format!(r#"{{"name":{:?},"args":{}}}"#, c.name, c.args))
        .collect();
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
var cases = [{cases}];
var out = [];
cases.forEach(function (c) {{
  out.push(self.CloseToolCard.toolLine(c.name, c.args, 'ok', null));
}});
print(out.join('\n'));
"#,
        table = table,
        js = js,
        cases = cases.join(",")
    );
    common::eval(&script).lines().map(|l| l.to_string()).collect()
}

/// R6-C acceptance: the same input produces the same characters on both sides.
#[test]
fn cli_and_gui_print_the_same_row() {
    let gui = gui_rows();
    assert_eq!(gui.len(), CASES.len(), "one line per fixture");
    let mut mismatches: Vec<String> = Vec::new();
    for (i, c) in CASES.iter().enumerate() {
        let cli = close_cli::tool_row::tool_row_text(c.name, c.args, true, None);
        if cli != gui[i] {
            mismatches.push(format!("{}\n  gui: {}\n  cli: {}", c.name, gui[i], cli));
        }
    }
    assert!(mismatches.is_empty(), "the two front ends disagree:\n{}", mismatches.join("\n"));
}

/// v3.0.8 (B-16): the fixture this file never had — a call whose arguments
/// carry nothing printable.
///
/// With `{}` (and with `{"args":[…]}`, which is not a key either front end
/// prints) the two builders agree that the parameters are unavailable. What
/// they did NOT agree on was the verdict: the GUI's row said
/// "Tool - parameters unavailable - failed" while the CLI, which looks at `ok` alone, said
/// "Tool - parameters unavailable". One call, two verdicts -- and because CASES has no
/// noParams fixture, nothing here noticed. The verdict now comes from the
/// terminal status on both sides; only the GUI adds the tool's name (B-16),
/// which the terminal row gets from the table instead.
#[test]
fn a_call_without_printable_arguments_is_not_a_failed_row_on_either_side() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let fixtures: [(&str, &str); 2] = [
        ("mcp__bili__status", "{}"),
        ("mcp__bili__run_bili", r#"{"args":["schema"]}"#),
    ];
    let cases: Vec<String> = fixtures
        .iter()
        .map(|(name, args)| format!(r#"{{"name":{name:?},"args":{args}}}"#))
        .collect();
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
var cases = [{cases}];
var out = [];
cases.forEach(function (c) {{
  out.push(self.CloseToolCard.toolLine(c.name, c.args, 'ok', null));
}});
print(out.join('\n'));
"#,
        table = table,
        js = js,
        cases = cases.join(",")
    );
    let gui: Vec<String> = common::eval(&script)
        .lines()
        .map(|l| l.to_string())
        .collect();
    assert_eq!(gui.len(), fixtures.len(), "one line per fixture: {gui:?}");

    for (i, (name, args)) in fixtures.iter().enumerate() {
        let cli = close_cli::tool_row::tool_row_text(name, args, true, None);
        for (side, row) in [("gui", &gui[i]), ("cli", &cli)] {
            // v3.0.11: a SUCCESSFUL call never says parameters unavailable.
            assert!(
                !row.contains("parameters unavailable"),
                "{side} {name}: a successful call must never say parameters unavailable: {row:?}"
            );
            assert!(
                row.contains(" done"),
                "{side} {name}: with no object name the row names the call and its state: {row:?}"
            );
            assert!(
                !row.contains("failed") && !row.contains("failed"),
                "{side} {name}: status is ok, so the row must carry no failure mark: {row:?}"
            );
        }
        // v3.0.10: BOTH sides name the tool. The GUI has since B-16; the
        // terminal used to print the class word (Ran / Tool), which named no
        // call at all. The tail still comes from the shared table, so the
        // verdict and the wording have one source.
        assert!(gui[i].contains(name), "gui {name}: lost the tool name: {:?}", gui[i]);
        assert!(cli.contains(name), "cli {name}: lost the tool name: {cli:?}");
        assert_eq!(gui[i], cli, "one call, two sentences");
    }
}

/// The character that stands in for the icon comes from the same table, so a
/// class cannot have a glyph in one front end and none in the other.
#[test]
fn the_terminal_glyph_matches_the_row_class() {
    assert_eq!(close_cli::tool_row::row_icon("run_shell"), "❯");
    assert_eq!(close_cli::tool_row::row_icon("think"), "◇");
    assert_eq!(close_cli::tool_row::row_icon("read_file"), "↳");
    assert_eq!(close_cli::tool_row::row_icon("write_file"), "✎");
    assert_eq!(close_cli::tool_row::row_icon("grep_files"), "⌕");
    assert_eq!(close_cli::tool_row::row_icon("spawn_agent"), "◆");
}

/// A failed call says failed on both sides, and neither puts a `·` in the row.
///
/// v3.0.9: a failed row names only the object + the failure reason; it no
/// longer opens with the completion verb Ran (the call did not execute).
#[test]
fn a_failed_row_reads_the_same_on_both_sides() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let script = format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('run_shell', {{\"command\":\"make\"}}, 'error', 'boom'));"
    );
    let gui = common::eval(&script);
    // R24-A: a failed call says why on the SAME line, and both front ends
    // say it the same way - one table, two front ends.
    let cli = close_cli::tool_row::tool_row_text("run_shell", r#"{"command":"make"}"#, false, Some("boom"));
    assert_eq!(cli, gui);
    assert_eq!(cli, "make · failed: boom");
    assert!(cli.contains("failed"), "{cli}");
    assert!(!cli.contains("Ran "), "a failed call must not claim completion: {cli}");
    assert!(!cli.contains('\n'), "one line, always: {cli}");
}

/// v3.1.1: a failed exec call (non-zero exit) plus a long output carrying a
/// truncation amount must still print only "object · failed: exit code N" on BOTH
/// sides -- never "Ran", never a line/byte count from the result.
#[test]
fn a_failed_exec_row_shows_the_exit_code_and_no_output_amount_on_both_sides() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let result = "exit_code=7\nstdout:\nline 1\nline 2\nline 3\n[output truncated, original_length=1234]";
    let script = format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('run_shell', {{\"command\":\"make\"}}, 'error', {result:?}));"
    );
    let gui = common::eval(&script);
    let cli = close_cli::tool_row::tool_row_text(
        "run_shell",
        r#"{"command":"make"}"#,
        false,
        Some(result),
    );
    assert_eq!(gui, cli, "GUI and CLI must agree on a failed exec row");
    assert_eq!(gui, "make · failed: exit 7", "got: {gui:?}");
    assert!(!gui.contains("Ran "), "failed exec claimed completion: {gui:?}");
    assert!(!gui.contains("1234"), "failed row leaked an output amount: {gui:?}");
    assert!(!gui.contains(" lines"), "failed row leaked a line count: {gui:?}");
}

/// v3.1.1: a failed read whose RESULT text contains several lines (and could
/// look like a line count) must never say "all N lines" on either side.
#[test]
fn a_failed_read_with_a_multi_line_result_never_prints_a_line_count_on_both_sides() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let result = "Error: io error\nline 2\nline 3\nline 4";
    let args = r#"{"path":"/tmp/a.txt"}"#;
    let script = format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('read_file', {args}, 'error', {result:?}));"
    );
    let gui = common::eval(&script);
    let cli = close_cli::tool_row::tool_row_text("read_file", args, false, Some(result));
    assert_eq!(gui, cli);
    assert_eq!(gui, "a.txt · failed: io error", "got: {gui:?}");
    assert!(!gui.contains(" all "), "failed read claimed a whole-file count: {gui:?}");
    assert!(!gui.contains("3 lines") && !gui.contains("4 lines"), "line count leaked: {gui:?}");
}

/// v3.0.9: every built-in tool's FAILED row names the object + failure reason
/// only — never a completion verb, never a count derived from the error text —
/// and the GUI and CLI print the same sentence for every one of them.
fn builtin_fixture_args(name: &str) -> &'static str {
    match name {
        "python_exec" | "cargo_exec" | "run_shell" => r#"{"command":"echo hi"}"#,
        "read_file" => r#"{"path":"/tmp/a.txt"}"#,
        "write_file" => r#"{"path":"/tmp/a.txt","content":"a\nb"}"#,
        "edit_file" | "multi_edit" | "smart_apply" | "smart_patch" | "apply_patch" => {
            r#"{"path":"/src/a.rs","patch":"@@ -1 +1 @@\n-a\n+b"}"#
        }
        "grep_files" | "smart_grep" => r#"{"pattern":"needle"}"#,
        "list_dir" | "directory_tree" | "glob_files" => r#"{"path":"/tmp"}"#,
        "find_symbol" | "find_references" => r#"{"name":"main"}"#,
        "web_search" => r#"{"query":"rust"}"#,
        "fetch_page" => r#"{"url":"https://example.com/a"}"#,
        "spawn_agent" => r#"{"task":"check deps"}"#,
        "consult_advisor" => r#"{"model":"model-x"}"#,
        "todo_write" => r#"{"todos":[{"t":1}]}"#,
        "ask_user" => r#"{"question":"continue?"}"#,
        "tool_help" => r#"{"name":"run_shell"}"#,
        "use_skill" => r#"{"name":"pdf"}"#,
        "view_task" => r#"{"id":"t-42"}"#,
        "generate_image" => r#"{"prompt":"a red square"}"#,
        "delete_file" => r#"{"path":"/tmp/old.txt"}"#,
        "workspace_open" | "workspace_act" | "workspace_read" => {
            r#"{"action":"open","target":"http://localhost"}"#
        }
        _ => r#"{"name":"x"}"#,
    }
}

#[test]
fn every_builtin_tool_failed_row_says_object_and_reason_only() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let err = "Error: binary file not supported";
    let ok = "hello";
    let names = &close_core::tools::BUILTIN_TOOL_NAMES;
    assert!(names.len() >= 40, "builtin list must be the real registry");
    let cases: Vec<String> = names
        .iter()
        .map(|n| {
            format!(
                r#"{{"name":{n:?},"args":{}}}"#,
                builtin_fixture_args(n)
            )
        })
        .collect();
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
var cases = [{cases}];
var out = [];
cases.forEach(function (c) {{
  out.push(c.name + '::error::' + self.CloseToolCard.toolLine(c.name, c.args, 'error', {err:?}));
  out.push(c.name + '::ok::' + self.CloseToolCard.toolLine(c.name, c.args, 'ok', {ok:?}));
}});
print(out.join(String.fromCharCode(10)));
"#,
        table = table,
        js = js,
        cases = cases.join(","),
        err = err,
        ok = ok
    );
    let gui_out = common::eval(&script);
    let gui_rows: Vec<(&str, &str, &str)> = gui_out
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| {
            let mut it = l.splitn(3, "::");
            (
                it.next().unwrap_or(""),
                it.next().unwrap_or(""),
                it.next().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(gui_rows.len(), names.len() * 2, "one row per tool per state");

    for name in names {
        let args = builtin_fixture_args(name);
        let gui_err = gui_rows
            .iter()
            .find(|(n, s, _)| *n == *name && *s == "error")
            .map(|(_, _, r)| *r)
            .unwrap_or("");
        let gui_ok = gui_rows
            .iter()
            .find(|(n, s, _)| *n == *name && *s == "ok")
            .map(|(_, _, r)| *r)
            .unwrap_or("");
        let cli_err = close_cli::tool_row::tool_row_text(name, args, false, Some(err));
        let cli_ok = close_cli::tool_row::tool_row_text(name, args, true, Some(ok));
        assert_eq!(
            gui_err, cli_err,
            "{name}: GUI and CLI disagree on the failed row"
        );
        assert_eq!(gui_ok, cli_ok, "{name}: GUI and CLI disagree on the ok row");
        for (side, row) in [("gui", gui_err), ("cli", cli_err.as_str())] {
            assert!(row.contains("failed"), "{side} {name}: failed row must say failed: {row:?}");
            assert!(
                !row.contains(" done") && !row.contains("Edited ") && !row.contains("Read file ") && !row.contains("Ran "),
                "{side} {name}: a failed row must not claim completion: {row:?}"
            );
            assert!(
                !row.chars().any(|c| c.is_ascii_digit()),
                "{side} {name}: a failed row must not carry a number derived from the error text: {row:?}"
            );
            assert!(!row.contains(" all "), "{side} {name}: derived line count leaked: {row:?}");
            assert!(!row.contains('\n'), "{side} {name}: not one line: {row:?}");
            assert!(row.chars().count() <= 80, "{side} {name}: too long: {row:?}");
        }
        for (side, row) in [("gui", gui_ok), ("cli", cli_ok.as_str())] {
            assert!(
                !row.trim().is_empty(),
                "{side} {name}: success row became empty: {row:?}"
            );
            assert!(!row.contains("failed"), "{side} {name}: ok row marked failed: {row:?}");
        }
    }

    // The real regression: read_file on a PNG, rejected as binary. The old row
    // counted the one-line error as "all 1 lines" and said Read file.
    let png_args = r#"{"path":"/Users/example/workspace/astra-video/out/v2-700.png"}"#;
    let png_err = "Error: binary file not supported by read_file; use screenshot/vision path instead";
    let gui = common::eval(&format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('read_file', {png_args}, 'error', {png_err:?}));",
        table = table,
        js = js,
        png_args = png_args,
        png_err = png_err
    ));
    let cli = close_cli::tool_row::tool_row_text("read_file", png_args, false, Some(png_err));
    assert_eq!(gui, cli, "read_file PNG failure must read identically on both sides");
    assert!(gui.starts_with("v2-700.png · failed: "), "got: {gui:?}");
    assert!(!gui.contains("Read file"), "got: {gui:?}");
    assert!(!gui.contains(" all "), "got: {gui:?}");
    assert!(!gui.contains("1 lines"), "got: {gui:?}");
}

/// v3.0.9 success path unchanged: the same read_file with a real one-line
/// result still says Read file ... all 1 lines on both sides.
#[test]
fn read_file_success_row_still_counts_its_result() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let args = r#"{"path":"/tmp/a.txt"}"#;
    let gui = common::eval(&format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('read_file', {args}, 'ok', 'hello'));",
        table = table,
        js = js,
        args = args
    ));
    let cli = close_cli::tool_row::tool_row_text("read_file", args, true, Some("hello"));
    assert_eq!(gui, cli);
    assert_eq!(gui, "Read file a.txt all 1 lines");
}

/// The run summary is the same sentence the GUI header prints.
#[test]
fn the_run_summary_is_the_same_sentence() {
    let calls = [("run_shell", 10u64), ("run_shell", 10), ("read_file", 10)];
    // R24-D: the files a run looked at come before the commands it ran.
    assert_eq!(
        close_cli::tool_row::receipt_for(&calls),
        "viewed 1 files, ran 2 commands"
    );
    // ... and the GUI builds it from the same table.
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let script = format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.summaryLine({{run: 2, read: 1}}));"
    );
    assert_eq!(common::eval(&script), close_cli::tool_row::receipt_for(&calls));
}

// ---------------------------------------------------------------------------
// v3.0.10: the full matrix, not one fixture per tool.
//
// "CLI equals GUI" is only true if it holds for every state a call can be in:
// success, an empty result, no payload at all, and failure. The tests above
// pin one state each; this block runs ALL of them against EVERY built-in tool
// and compares the two sentences character for character.
//
// Truncation is part of the sentence. Both sides cut at the TAIL and cap at 80
// characters (CLI counts chars, GUI counts UTF-16 units — identical for every
// BMP script this product writes), and a failed row reserves room for its
// marker before cutting the head. The fixtures include an over-long command so
// a rule that only one side applies cannot pass.
// ---------------------------------------------------------------------------

/// One state of a call: what the front end is told, and what it must print.
struct State {
    label: &'static str,
    status: &'static str,
    /// The JS literal for the result: null when there is no payload.
    js_result: &'static str,
    /// The same value for the Rust builder.
    cli_result: Option<&'static str>,
}

const STATES: &[State] = &[
    State { label: "ok", status: "ok", js_result: "\"hello\"", cli_result: Some("hello") },
    State { label: "empty", status: "ok", js_result: "\"\"", cli_result: Some("") },
    State { label: "null", status: "ok", js_result: "null", cli_result: None },
    State {
        label: "error",
        status: "error",
        js_result: "\"Error: binary file not supported\"",
        cli_result: Some("Error: binary file not supported"),
    },
];

/// Every built-in tool in every state: same characters on both sides.
#[test]
fn every_builtin_tool_prints_one_sentence_in_every_state() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let names = &close_core::tools::BUILTIN_TOOL_NAMES;

    // One JS evaluation for the whole matrix: the browser is slow to start.
    let mut js_cases: Vec<String> = Vec::new();
    for name in names.iter() {
        let args = builtin_fixture_args(name);
        for state in STATES {
            js_cases.push(format!(
                r#"{{"name":{name:?},"args":{args},"status":{:?},"result":{}}}"#,
                state.status, state.js_result
            ));
        }
    }
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
var cases = [{cases}];
var out = [];
cases.forEach(function (c) {{
  out.push(self.CloseToolCard.toolLine(c.name, c.args, c.status, c.result));
}});
print(out.join(String.fromCharCode(10)));
"#,
        table = table,
        js = js,
        cases = js_cases.join(",")
    );
    let gui_lines: Vec<String> = common::eval(&script).lines().map(|l| l.to_string()).collect();
    assert_eq!(gui_lines.len(), names.len() * STATES.len(), "one line per tool per state");

    let mut bad: Vec<String> = Vec::new();
    let mut at = 0;
    for name in names.iter() {
        let args = builtin_fixture_args(name);
        for state in STATES {
            let gui = &gui_lines[at];
            at += 1;
            let cli = close_cli::tool_row::tool_row_text(
                name,
                args,
                state.status == "ok",
                state.cli_result,
            );
            if *gui != cli {
                bad.push(format!(
                    "{name} [{}]\n  gui: {gui:?}\n  cli: {cli:?}",
                    state.label
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "one call, two sentences — {} disagreements:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The state that has no arguments to print: an empty object.
///
/// This is where the two builders used to diverge most (the GUI names the tool,
/// the CLI reads the class word from the table). Every built-in tool is checked,
/// so a new tool cannot ship with a row that only one front end can read.
#[test]
fn every_builtin_tool_with_empty_arguments_says_the_same_thing() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let names = &close_core::tools::BUILTIN_TOOL_NAMES;
    let cases: Vec<String> = names
        .iter()
        .map(|n| format!(r#"{{"name":{n:?},"args":"{{}}"}}"#))
        .collect();
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
var cases = [{cases}];
var out = [];
cases.forEach(function (c) {{
  out.push(self.CloseToolCard.toolLine(c.name, c.args, 'ok', null));
}});
print(out.join(String.fromCharCode(10)));
"#,
        table = table,
        js = js,
        cases = cases.join(",")
    );
    let gui: Vec<String> = common::eval(&script).lines().map(|l| l.to_string()).collect();
    assert_eq!(gui.len(), names.len());

    let mut bad: Vec<String> = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let cli = close_cli::tool_row::tool_row_text(name, "{}", true, None);
        if gui[i] != cli {
            bad.push(format!("{name}\n  gui: {:?}\n  cli: {cli:?}", gui[i]));
        }
        // Whatever the sentence, an unreadable argument object is not a failure.
        assert!(
            !gui[i].contains("failed") && !cli.contains("failed"),
            "{name}: an unreadable argument object is not a failed call: gui {:?} cli {cli:?}",
            gui[i]
        );
        // v3.0.11: a successful call never says parameters unavailable on either side.
        assert!(
            !gui[i].contains("parameters unavailable") && !cli.contains("parameters unavailable"),
            "{name}: success must never say parameters unavailable: gui {:?} cli {cli:?}",
            gui[i]
        );
    }
    assert!(bad.is_empty(), "{} disagreements:\n{}", bad.len(), bad.join("\n"));
}

/// A command long enough to be cut: the two sides must cut it the same way.
#[test]
fn a_long_row_is_truncated_the_same_way_on_both_sides() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let args = r#"{"command":"cargo test --workspace --all-features --no-default-features -- --test-threads=1 --nocapture --exact some::long::test::name"}"#;
    for status in ["ok", "error"] {
        let script = format!(
            "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('run_shell', {args}, {status:?}, 'boom'));"
        );
        let gui = common::eval(&script);
        let cli = close_cli::tool_row::tool_row_text(
            "run_shell",
            args,
            status == "ok",
            Some("boom"),
        );
        assert_eq!(gui, cli, "a cut row must cut the same way ({status})");
        assert!(gui.chars().count() <= 80, "the row is capped at 80: {gui:?}");
        assert!(gui.ends_with('…') || gui.contains("failed"), "the cut is at the tail: {gui:?}");
    }
}

/// A tool that is not in the built-in list: the same sentence too.
#[test]
fn an_unknown_tool_with_no_summary_names_the_call_on_both_sides() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
print(self.CloseToolCard.toolLine('some_future_tool', '{{"x":1}}', 'ok', null));
"#
    );
    let gui = common::eval(&script);
    let cli = close_cli::tool_row::tool_row_text("some_future_tool", r#"{"x":1}"#, true, None);
    assert_eq!(gui, cli);
    assert_eq!(gui, "some_future_tool done");
}

/// The run summary, the turn receipt and the rate: zero counts included.
#[test]
fn the_run_summary_and_turn_receipt_agree_even_when_they_are_empty() {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let script = format!(
        r#"
var self = {{}};
var currentLang = 'en';
{table}
{js}
print(JSON.stringify({{
  zero: self.CloseToolCard.summaryLine({{}}),
  one: self.CloseToolCard.summaryLine({{run: 2, read: 1}}),
  rate: self.CloseToolCard.rateText(304),
  t1200: self.CloseToolCard.turnReceiptText(1200),
  t475000: self.CloseToolCard.turnReceiptText(475000),
  t0: self.CloseToolCard.turnReceiptText(0)
}}));
"#
    );
    let gui = common::eval(&script);

    // A summary with nothing in it is empty on both sides: a template that says
    // "0 commands" is not a report.
    assert_eq!(close_cli::tool_row::receipt_for(&[]), "");
    assert_eq!(
        close_cli::tool_row::receipt_for(&[("run_shell", 1), ("run_shell", 1), ("read_file", 1)]),
        "viewed 1 files, ran 2 commands"
    );
    assert_eq!(close_cli::tool_row::turn_receipt_text(1200), "1s total");
    assert_eq!(close_cli::tool_row::turn_receipt_text(475000), "7m 55s total");
    assert_eq!(close_cli::tool_row::turn_receipt_text(0), "");

    // ... and the browser's own JSON must carry the identical values.
    for expect in [
        "\"zero\":\"\"",
        "\"one\":\"viewed 1 files, ran 2 commands\"",
        "\"rate\":\"304 token/s\"",
        "\"t1200\":\"1s total\"",
        "\"t475000\":\"7m 55s total\"",
        "\"t0\":\"\"",
    ] {
        assert!(gui.contains(expect), "the GUI lost {expect}: {gui}");
    }
}

/// One rate sentence, not two: the metrics line and the table say the same.
#[test]
fn the_rate_sentence_has_one_source() {
    for lang in ["zh", "en"] {
        let from_table = close_core::tool_text::table().text(lang, "rate", &[("n", "304")]);
        assert_eq!(from_table, "304 token/s", "{lang}: the table's rate sentence");
    }
    // The built-in UI catalogue is the English dictionary under lang/en.json.
    let core = web("lang/en.json");
    let hits: Vec<&str> = core
        .lines()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("\"metrics.rate\""))
        .collect();
    assert_eq!(hits.len(), 1, "one entry in the English catalogue: {hits:?}");
    for line in hits {
        assert!(
            line.contains("\"{n} token/s\""),
            "the metrics line must print the table's rate sentence: {line:?}"
        );
    }
}


// ---------------------------------------------------------------------------
// v3.0.11: preview remnants, result-name fallback, read_file range parity and
// the unknown-tool summary now print ONE sentence on both front ends.
// ---------------------------------------------------------------------------

fn one_gui_line(name: &str, args_json: &str, status: &str, result_js: &str) -> String {
    let table = web("tool_text.js");
    let js = web("tool_card.js");
    let script = format!(
        "var self = {{}};
var currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine({name:?}, {args_json}, {status:?}, {result_js}));"
    );
    common::eval(&script).trim().to_string()
}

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
    serde_json::json!({
        "preview": r#"{"append":true,"content":"/* ======== \u4e16\u754c\u6570\u636e ======== */\nconst W=120,H=90,\u2026"#
    })
    .to_string()
}

const SCREENSHOT_RESULT: &str =
    "wrote 18046 bytes to /Users/me/Desktop/theo-town-web.html (appended)";

/// The user's exact 3.0.10 screenshot case: GUI and CLI both name the file and
/// neither says parameters unavailable.
#[test]
fn v311_screenshot_preview_renders_the_same_row_on_both_sides() {
    let args = screenshot_preview_complete();
    let cli = close_cli::tool_row::tool_row_text("write_file", &args, true, Some(SCREENSHOT_RESULT));
    let gui = one_gui_line("write_file", &args, "ok", &format!("{SCREENSHOT_RESULT:?}"));
    assert_eq!(gui, cli, "one call, two sentences");
    assert!(gui.contains("theo-town-web.html"), "lost the file name: {gui:?}");
    assert!(!gui.contains("parameters unavailable"), "success must never say parameters unavailable: {gui:?}");
    assert!(gui.starts_with("Edited "), "{gui:?}");
}

/// A prefix that truly cannot be parsed (no path inside) but the call
/// succeeded: both sides take ONLY the file name from the result text.
#[test]
fn v311_unparseable_preview_success_takes_result_name_only_on_both_sides() {
    let args = screenshot_preview_truncated();
    let cli = close_cli::tool_row::tool_row_text("write_file", &args, true, Some(SCREENSHOT_RESULT));
    let gui = one_gui_line("write_file", &args, "ok", &format!("{SCREENSHOT_RESULT:?}"));
    assert_eq!(gui, cli, "one call, two sentences");
    assert!(gui.contains("theo-town-web.html"), "lost the result file name: {gui:?}");
    assert!(!gui.contains("parameters unavailable"), "success must never say parameters unavailable: {gui:?}");
    assert!(!gui.contains("18046"), "no number is taken from the result: {gui:?}");
    assert_eq!(gui, "Edited theo-town-web.html ? ?");
}

/// Failure keeps the 3.0.9 rule on both sides: object (if the prefix has it)
/// plus the reason, no completion verb, no number from the error text.
#[test]
fn v311_failed_preview_remnant_matches_on_both_sides() {
    let args = screenshot_preview_complete();
    let cli = close_cli::tool_row::tool_row_text("write_file", &args, false, Some("Error: permission denied"));
    let gui = one_gui_line("write_file", &args, "error", r#""Error: permission denied""#);
    assert_eq!(gui, cli, "one call, two sentences");
    assert_eq!(gui, "theo-town-web.html · failed: permission denied");
    assert!(!gui.contains("Edited "), "{gui:?}");
    assert!(!gui.contains("parameters unavailable"), "{gui:?}");

    // No path in the prefix: the failed row names the tool + reason only.
    let truncated = screenshot_preview_truncated();
    let cli2 = close_cli::tool_row::tool_row_text("write_file", &truncated, false, Some("Error: permission denied"));
    let gui2 = one_gui_line("write_file", &truncated, "error", r#""Error: permission denied""#);
    assert_eq!(gui2, cli2, "one call, two sentences");
    assert_eq!(gui2, "write_file · failed: permission denied");
}

/// read_file's REAL schema fields (start_line/end_line) and the legacy
/// offset/limit fallback print the same range on both sides; offset=0,
/// limit=0 must not underflow.
#[test]
fn v311_read_file_range_is_the_same_sentence_on_both_sides() {
    let cases: [(&str, &str); 5] = [
        (r#"{"path":"/tmp/a.txt","start_line":12,"end_line":40}"#, "Read file a.txt lines 12–40"),
        (r#"{"path":"/tmp/a.txt","start_line":12}"#, "Read file a.txt lines 12–…"),
        (r#"{"path":"/tmp/a.txt","end_line":40}"#, "Read file a.txt lines 1–40"),
        (r#"{"path":"/tmp/a.txt","offset":12,"limit":29}"#, "Read file a.txt lines 12–40"),
        (r#"{"path":"/tmp/a.txt","offset":0,"limit":0}"#, "Read file a.txt lines 0–0"),
    ];
    let mut bad: Vec<String> = Vec::new();
    for (args, expected) in cases {
        let cli = close_cli::tool_row::tool_row_text("read_file", args, true, Some("hi"));
        let gui = one_gui_line("read_file", args, "ok", r#""hi""#);
        if cli != gui || cli != expected {
            bad.push(format!(
                "{args}\n  expected: {expected:?}\n  gui: {gui:?}\n  cli: {cli:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "read_file range diverged:\n{}", bad.join("\n"));
}

/// Unknown tools (MCP etc.) use the SAME key order, prefixes and rejection
/// rules as the GUI's summarizeArgs.
#[test]
fn v311_unknown_tool_summary_matches_gui() {
    let cases: [(&str, &str); 9] = [
        (r#"{"command":"ls -la"}"#, "Tool $ ls -la"),
        (r#"{"cmd":"pwd"}"#, "Tool $ pwd"),
        (r#"{"path":"/tmp/a.py","command":"ls"}"#, "Tool $ ls"),
        (r#"{"code":"x = 1"}"#, "Tool code: x = 1"),
        (r#"{"pattern":"TODO"}"#, "Tool pattern: TODO"),
        (r#"{"query":"find thing"}"#, "Tool query: find thing"),
        (r#"{"goal":"ship it"}"#, "Tool ship it"),
        (r#"{"task":"do it"}"#, "Tool do it"),
        (r#"{"options":{"deep":true}}"#, "some_future_tool done"),
    ];
    let mut bad: Vec<String> = Vec::new();
    for (args, expected) in cases {
        let cli = close_cli::tool_row::tool_row_text("some_future_tool", args, true, None);
        let gui = one_gui_line("some_future_tool", args, "ok", "null");
        if cli != gui || cli != expected {
            bad.push(format!(
                "{args}\n  expected: {expected:?}\n  gui: {gui:?}\n  cli: {cli:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "unknown-tool summary diverged:\n{}", bad.join("\n"));
}
