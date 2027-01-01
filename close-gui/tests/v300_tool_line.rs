//! v3.0 R6-A: the one line a tool call gets, executed for real.
//!
//! The line is produced by a pure function, so it can be pinned without a DOM:
//! tool_card.js is evaluated in boa with the SHARED table (tool_text.js,
//! generated from close-core/data/tool-text.json) and toolLine is called with
//! the same fixtures the UI would build from a real event.
//!
//! R6 changed what a row says: it answers "what happened, to what" and nothing
//! else. No `·` separators, no exit code, no duration — those moved to the
//! expanded pane first line and to the run receipt. The assertions below are the
//! sentence a reviewer reads on screen, not a paraphrase of it.

mod common;

fn web(name: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("web")
            .join(name),
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn tool_card_js() -> String {
    web("tool_card.js")
}

fn tool_text_js() -> String {
    web("tool_text.js")
}

struct Case {
    name: &'static str,
    args: &'static str,
    result: &'static str,
}

const CASES: &[Case] = &[
    Case { name: "run_shell", args: r#"{"command":"cargo test --workspace"}"#, result: "exit code: 0" },
    Case { name: "read_file", args: r#"{"path":"/Users/x/app.js","offset":12,"limit":29}"#, result: "..." },
    // v3.0 R6-A: the file is literally X so the new assertion reads exactly
    // `Edited X +3 ?` -- a name, a count, nothing else.
    Case { name: "write_file", args: r#"{"path":"/tmp/X","content":"a\nb\nc"}"#, result: "wrote 3 lines" },
    Case { name: "apply_patch", args: r#"{"path":"/src/a.rs","patch":"@@ -1 +1 @@"}"#, result: "applied" },
    Case { name: "grep_files", args: r#"{"pattern":"parseConfig"}"#, result: "a.rs:1: fn parseConfig\nb.rs:2: x\nc.rs:3: y" },
    Case { name: "list_dir", args: r#"{"path":"/tmp/p2-task"}"#, result: "a\nb\nc\nd\ne" },
    Case { name: "find_symbol", args: r#"{"name":"main"}"#, result: "src/a.rs:10: fn main\nsrc/b.rs:20: fn main" },
    Case { name: "find_references", args: r#"{"name":"parse"}"#, result: "1\n2\n3" },
    Case { name: "web_search", args: r#"{"query":"rust async runtime"}"#, result: "t1\nu1\ns1\nt2\nu2\ns2\nt3\nu3\ns3" },
    Case { name: "fetch_page", args: r#"{"url":"https://example.com/docs/page"}"#, result: "body" },
    Case { name: "spawn_agent", args: r#"{"task":"\u68c0\u67e5\u4f9d\u8d56\u91cc\u6709\u6ca1\u6709\u5df2\u77e5\u6f0f\u6d1e"}"#, result: "session a1b2c3d4-e5f6" },
    Case { name: "consult_advisor", args: r#"{"model":"gpt-6.2-sol"}"#, result: "verdict: ok" },
    Case { name: "todo_write", args: r#"{"todos":[{"t":1},{"t":2},{"t":3},{"t":4},{"t":5}]}"#, result: "ok" },
    Case { name: "ask_user", args: r#"{"question":"\u8981\u8986\u76d6\u65e7\u6587\u4ef6\u5417\uff1f"}"#, result: "yes" },
    Case { name: "tool_help", args: r#"{"name":"run_shell"}"#, result: "help" },
    Case { name: "use_skill", args: r#"{"name":"pdf"}"#, result: "loaded" },
    Case { name: "view_task", args: r#"{"id":"t-42"}"#, result: "running" },
    Case { name: "generate_image", args: r#"{"prompt":"a red square on white","size":"512x512"}"#, result: "saved" },
    Case { name: "delete_file", args: r#"{"path":"/tmp/old.txt"}"#, result: "trashed" },
    Case { name: "workspace_open", args: r#"{"action":"open","target":"http://127.0.0.1"}"#, result: "ok" },
    Case { name: "workspace_read", args: r#"{"action":"read","target":"/tmp/a"}"#, result: "ok" },
];

/// Every verb a row may start with. The list is the table literal heads, kept
/// here so a new sentence cannot slip in without a reviewer seeing it.
const VERBS: &[&str] = &[
    "Ran", "Read", "Edited", "Searched", "Listed", "Looked up symbol", "Looked up references",
    "Searched the web", "Opened", "Consulted advisor", "Updated the plan", "Asked the user",
    "Looked up tool", "Used skill", "Generated an image", "Deleted", "Workspace", "Tool", "Thinking",
];

fn run_all() -> Vec<(String, String, String)> {
    let js = tool_card_js();
    let table = tool_text_js();
    let cases_json: Vec<String> = CASES
        .iter()
        .map(|c| format!(r#"{{"name":{:?},"args":{},"result":{:?}}}"#, c.name, c.args, c.result))
        .collect();
    let script = format!(
        r#"
var self = {{}};
{table}
{js}
var cases = [{cases}];
var out = [];
cases.forEach(function (c) {{
  var a = c.args;
  out.push(c.name + '::ok::' + self.CloseToolCard.toolLine(c.name, a, 'ok', c.result));
  out.push(c.name + '::error::' + self.CloseToolCard.toolLine(c.name, a, 'error', 'Error: boom happened here'));
}});
print(out.join('\n'));
"#,
        table = table,
        js = js,
        cases = cases_json.join(",")
    );
    common::eval(&script)
        .lines()
        .filter(|l| l.contains("::"))
        .map(|l| {
            let mut it = l.splitn(3, "::");
            (
                it.next().unwrap_or("").to_string(),
                it.next().unwrap_or("").to_string(),
                it.next().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn row(rows: &[(String, String, String)], name: &str, state: &str) -> String {
    rows.iter()
        .find(|(n, s, _)| n == name && s == state)
        .map(|(_, _, l)| l.clone())
        .unwrap_or_default()
}

#[test]
fn every_line_obeys_the_hard_rules() {
    let rows = run_all();
    assert_eq!(rows.len(), CASES.len() * 2, "21 tools x 2 states");
    for (name, state, line) in &rows {
        assert!(!line.contains('\n'), "{name}/{state} wrapped: {line:?}");
        assert!(
            line.chars().count() <= 80,
            "{name}/{state} is {} chars: {line:?}",
            line.chars().count()
        );
        assert!(!line.trim().is_empty(), "{name}/{state} is empty");
        // R6-A rule 1: no separators inside a row. R24-A: a FAILED row
        // carries one - the marker "· failed: <reason>" at the end of the same
        // line. A successful row carries none.
        if state == "error" {
            assert!(
                line.contains("\u{b7} failed"),
                "{name}/{state} must say failed on the same line: {line:?}"
            );
        } else {
            assert!(!line.contains('·'), "{name}/{state} still carries a separator: {line:?}");
        }
        // R24-B: "{}" is not an argument object. No row may print it.
        assert!(!line.contains("{}"), "{name}/{state} printed an empty object: {line:?}");
        // R6-A rule 2: the exit code left the row.
        assert!(!line.contains("exit"), "{name}/{state} still carries an exit code: {line:?}");
        // A sub-agent envelope is named after the real sub-session, so its row
        // starts with that name instead of a verb.
        let envelope = line.contains(" started the task") || line.contains(" finished the task");
        if state == "error" {
            // v3.0.9: a failed row names only the object + the failure reason.
            // It must never open with a completion verb (Read / Ran ...).
            assert!(
                !VERBS.iter().any(|v| line.starts_with(v)),
                "{name}/{state} claims completion on a failed call: {line:?}"
            );
            assert!(
                line.contains("failed"),
                "{name}: a failed call must say failed: {line:?}"
            );
        } else {
            assert!(
                envelope || VERBS.iter().any(|v| line.starts_with(v)),
                "{name}/{state} does not start with a fixed verb: {line:?}"
            );
        }
    }
}

#[test]
fn the_three_examples_from_the_spec_render_literally() {
    let rows = run_all();
    assert_eq!(row(&rows, "run_shell", "ok"), "Ran cargo test --workspace");
    assert_eq!(
        row(&rows, "read_file", "ok"),
        "Read file app.js lines 12\u{2013}40"
    );
    assert_eq!(
        row(&rows, "grep_files", "ok"),
        "Searched parseConfig 3 hits"
    );
}

/// v3.0 R6-A / R7-A: an edit row carries the added and the removed lines,
/// written as ↓ +N (green) and ↑ -M (red). R7 makes the honesty rule explicit:
/// a number the call did not carry is `?`, never a zero nobody measured.
#[test]
fn an_edit_says_edited_with_its_real_line_counts() {
    let rows = run_all();
    // 3 lines written, and the payload does not say what they replaced.
    assert_eq!(row(&rows, "write_file", "ok"), "Edited X +3 ?");
    let patch = row(&rows, "apply_patch", "ok");
    assert!(patch.starts_with("Edited a.rs "), "{patch:?}");
    assert!(patch.ends_with("? ?"), "a header-only hunk has no counts: {patch:?}");
}

/// v3.0 R7-A: with a real diff in the payload the two numbers are the diff's
/// own counts, and they are the SAME numbers the CLI prints (byte for byte,
/// below in v300_tool_line_cli).
#[test]
fn a_real_patch_reports_its_own_added_and_removed_lines() {
    let table = tool_text_js();
    let js = tool_card_js();
    // The patch is joined in JS on purpose: a Rust string literal in a script
    // is one escaping bug away from a syntax error that hides the real verdict.
    let script = format!(
        "var self = {{}};\n{table}\n{js}\nvar patch = ['@@ -1,2 +1,3 @@','--- a/a.rs','+++ b/a.rs','-old one','-old two','+new one','+new two','+new three',''].join(String.fromCharCode(10));\nprint(self.CloseToolCard.toolLine('apply_patch', {{path: '/src/a.rs', patch: patch}}, 'ok', null));"
    );
    let line = common::eval(&script);
    assert!(line.contains("+3"), "three added lines: {line:?}");
    assert!(line.contains("-2"), "two removed lines: {line:?}");
}

/// v3.0 R6-A: the group header is a sentence, comma-joined, no duration.
#[test]
fn the_group_header_is_one_sentence_in_a_fixed_order() {
    let table = tool_text_js();
    let js = tool_card_js();
    let script = format!(
        "var self = {{}};\n{table}\n{js}\nprint(self.CloseToolCard.summaryLine({{think: 2, run: 3}}));\nprint(self.CloseToolCard.summaryLine({{run: 3, think: 2, read: 1}}));\nprint('[' + self.CloseToolCard.summaryLine({{}}) + ']');"
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "2 thoughts, ran 3 commands");
    assert_eq!(
        lines[1],
        "2 thoughts, viewed 1 files, ran 3 commands"
    );
    assert_eq!(lines[2], "[]", "a run with nothing countable says nothing");
    assert!(!lines[0].contains('·'), "the header must not carry a separator");
    assert!(
        !lines[0].contains("ms") && !lines[0].contains("seconds"),
        "the header must not carry a duration"
    );
}

#[test]
fn the_numbers_come_from_the_arguments_not_from_a_guess() {
    let rows = run_all();
    assert!(row(&rows, "read_file", "ok").contains("lines 12\u{2013}40"));
    assert!(row(&rows, "todo_write", "ok").contains("5 items"));
    assert!(row(&rows, "list_dir", "ok").contains("5 items"));
    assert!(row(&rows, "web_search", "ok").contains("3 results"));
    assert!(row(&rows, "consult_advisor", "ok").contains("gpt-6.2-sol"));
    assert!(row(&rows, "generate_image", "ok").contains("a red square on white"));
    assert!(row(&rows, "view_task", "ok") == "Read task output");
}

/// R6-A rule 3: a long command keeps its HEAD and ends with one ellipsis; the
/// old row cut the middle, which hid the binary and the flag at once.
#[test]
fn a_long_command_is_cut_at_the_tail_not_the_middle() {
    let table = tool_text_js();
    let js = tool_card_js();
    let cmd = "cargo test --workspace --all-features -- --nocapture --test-threads=1 --exact some::long::name";
    let script = format!(
        r#"
var self = {{}};
{table}
{js}
print(self.CloseToolCard.toolLine('run_shell', {{command: {cmd:?}}}, 'ok', null));
"#,
        table = table,
        js = js,
        cmd = cmd
    );
    let line = common::eval(&script);
    assert!(
        line.starts_with("Ran cargo test --workspace"),
        "{line:?}"
    );
    assert!(line.ends_with('…'), "a cut row ends with one ellipsis: {line:?}");
    assert!(line.chars().count() <= 80, "{line:?}");
}

#[test]
fn an_unknown_tool_still_renders_a_line() {
    let table = tool_text_js();
    let js = tool_card_js();
    let script = format!(
        "var self = {{}};\n{table}\n{js}\nprint(self.CloseToolCard.toolLine('mystery_tool', {{a:1}}, 'ok', null));"
    );
    let line = common::eval(&script);
    // v3.0.8 (B-16): the row used to open with the generic "Tool" because the
    // template carried no {name} and .tool-name is hidden by the stylesheet,
    // so nothing on screen said which tool it was. The head is now the
    // event's own name. v3.0.11: a successful call never says parameters unavailable.
    assert!(line.starts_with("mystery_tool"), "{line:?}");
    assert!(!line.contains("parameters unavailable"), "{line:?}");
    assert!(line.contains("done"), "{line:?}");
    assert!(line.chars().count() <= 80, "{line:?}");
}

/// The GUI does not own a copy of the sentences: `tool_text.js` is generated
/// from the same JSON close-cli reads, and this fails the moment they differ.
#[test]
fn the_embedded_table_is_the_canonical_one_byte_for_byte() {
    let js = tool_text_js();
    let canonical = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../close-core/data/tool-text.json"),
    )
    .expect("canonical table");
    let start = js.find("var CloseToolText = ").expect("marker") + "var CloseToolText = ".len();
    let end = js.find(";\nif (typeof window").expect("tail marker");
    assert_eq!(
        js[start..end].trim_end(),
        canonical.trim_end(),
        "regenerate: cargo run -p close-core --example gen_tool_text"
    );
}

/// R6 judgment: twenty rows fit in 460px. The number is computed from the
/// stylesheet, not eyeballed — a padding or line-height change fails here.
#[test]
fn twenty_rows_fit_in_four_hundred_and_sixty_pixels() {
    let css = web("style.css");
    let marker = "v3.0 R6-A: the tool row";
    let at = css.find(marker).expect("the R6 row block must exist");
    let block = &css[at..];
    let block = &block[..block.find("\n\n\n").unwrap_or(block.len())];
    let grab = |needle: &str| -> f32 {
        let i = block.find(needle).unwrap_or_else(|| panic!("{needle} must be in the row block"));
        let rest = &block[i + needle.len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        digits.parse::<f32>().unwrap_or_else(|_| panic!("{needle} must be a number"))
    };
    let line = grab("min-height: ");
    let pad = grab("padding: ");
    let per_row = line + 2.0 * pad;
    assert!(
        per_row * 20.0 <= 460.0,
        "a row is {per_row}px, so twenty rows need {}px (> 460)",
        per_row * 20.0
    );
    assert!(line >= 16.0, "a 16px icon needs a 20px row, not {line}px");
}

/// v4.0.0 QA (F3): the dark theme is back as an explicit, user-selectable
/// appearance (settings.theme = light | dark | auto). It lives in the ONE
/// html[data-theme="dark"] override block, and "auto" follows the OS through
/// prefers-color-scheme in app-shell.js — no media query leaks into the
/// stylesheet and no component grows its own private theme branch.
#[test]
fn dark_theme_is_one_override_block_and_auto_follows_the_os() {
    let css = web("style.css");
    assert!(
        css.contains("html[data-theme=\"dark\"] {"),
        "the dark token block must exist"
    );
    assert_eq!(
        css.matches("prefers-color-scheme").count(),
        0,
        "the stylesheet stays selector-driven; the OS query lives in app-shell.js"
    );
    let app = close_gui::server::app_js_source();
    assert!(
        app.contains("prefers-color-scheme: dark"),
        "auto theme must resolve through the OS media query"
    );
    assert!(
        app.contains("matchMedia(\"(prefers-color-scheme: dark)\")"),
        "the live OS change listener must be bound"
    );
}
