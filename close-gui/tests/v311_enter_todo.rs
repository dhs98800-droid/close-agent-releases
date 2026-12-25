//! v3.1.1 — the two reported bugs, pinned at the shipped code:
//!
//!  1. Ctrl+Enter did not send on macOS when the user pressed Command+Enter
//!     (the v3.0.10 cleanup dropped the metaKey arm). Ctrl+Enter must still
//!     send, Command+Enter must send on macOS, Enter/Shift+Enter stay newline,
//!     and an open IME composition must never submit.
//!  2. A refused completion claim used to be forced to `in_progress`, so a
//!     list whose model sent [completed(claimed), in_progress, pending, ...]
//!     rendered its first TWO rows as "in progress". The ledger must keep the
//!     refused step pending and never invent a second in-progress row.
//!
//! The shipped JS is executed in-process by boa (close-gui/tests/common); the
//! ledger is the real close_core::plan_ledger.

mod common;

use std::path::{Path, PathBuf};

use close_core::plan_ledger::{Plan, PlanRequest, TodoItem, TodoStatus};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("close-gui sits in the repo root")
        .to_path_buf()
}

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("source lost {needle}"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut line_comment = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if quote.is_none() && c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            line_comment = true;
            i += 2;
            continue;
        }
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                b'"' | b'\'' | b'`' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[start..=i].to_string();
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

/// The callback body of the shipped `on(taskInput, "keydown", function (e) { ... });`.
fn composer_keydown_body(shell: &str) -> String {
    let marker = "on(taskInput, \"keydown\", function (e) {";
    let start = shell
        .find(marker)
        .expect("app-shell.js lost the composer keydown binding");
    let after = start + marker.len();
    let bytes = shell.as_bytes();
    let mut depth = 1i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut line_comment = false;
    let mut i = after;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if quote.is_none() && c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            line_comment = true;
            i += 2;
            continue;
        }
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                b'"' | b'\'' | b'`' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return shell[after..i].to_string();
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated composer keydown callback");
}

#[test]
fn composer_keydown_sends_on_ctrl_enter_and_command_enter_but_not_ime() {
    let body = composer_keydown_body(&web("app-shell.js"));
    let script = format!(
        r#"
var sends = 0;
var prevents = 0;
function sendTask() {{ sends += 1; }}
var handler = function (e) {{ {body} }};
function fire(over) {{
  var e = {{
    key: "Enter", keyCode: 13, ctrlKey: false, metaKey: false,
    shiftKey: false, altKey: false, isComposing: false,
    preventDefault: function () {{ prevents += 1; }}
  }};
  for (var k in over) e[k] = over[k];
  handler(e);
}}
fire({{}});
fire({{ ctrlKey: true }});
fire({{ metaKey: true }});
fire({{ shiftKey: true }});
fire({{ ctrlKey: true, isComposing: true }});
fire({{ ctrlKey: true, keyCode: 229 }});
fire({{ key: "a", ctrlKey: true }});
print(JSON.stringify({{ sends: sends, prevents: prevents }}));
"#
    );
    let out = common::eval(&script);
    let v: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("handler returned {out:?} ({e})"));
    assert_eq!(
        v["sends"].as_u64(),
        Some(2),
        "exactly Ctrl+Enter and Command+Enter must send (Enter/Shift+Enter/newline and IME must not): {out}"
    );
    assert_eq!(
        v["prevents"].as_u64(),
        Some(2),
        "only the two send chords may cancel the default: {out}"
    );
}

#[test]
fn side_chat_composer_ignores_ime_composition() {
    let side = web("side-chat.js");
    let start = side
        .find("S.host.addEventListener(\"keydown\", function (ev) {")
        .expect("side-chat.js lost its composer keydown handler");
    let block = &side[start..(start + 600).min(side.len())];
    assert!(
        block.contains("ev.isComposing || ev.keyCode === 229"),
        "the side-chat Enter handler must not submit while an IME composition is open:\n{block}"
    );
    assert!(
        block.contains("ev.shiftKey"),
        "Shift+Enter must remain a newline in the side chat"
    );
}

fn items(rows: &[(&str, TodoStatus)]) -> Vec<TodoItem> {
    rows.iter()
        .map(|(c, s)| TodoItem {
            content: (*c).to_string(),
            status: *s,
        })
        .collect()
}

#[test]
fn refused_completion_never_invents_a_second_in_progress_row() {
    // The exact reported shape: 5 rows, the model marked row 1 completed
    // (without evidence) and row 2 in_progress, rows 3-5 pending. Only row 2
    // was truly in progress.
    let mut plan = Plan::new("v311-five-rows");
    let report = plan
        .apply(&PlanRequest {
            items: items(&[
                ("盘点目录", TodoStatus::Completed),
                ("整理文件", TodoStatus::InProgress),
                ("生成清单", TodoStatus::Pending),
                ("读回验证", TodoStatus::Pending),
                ("汇报结果", TodoStatus::Pending),
            ]),
            reason: String::new(),
        })
        .expect("creation");
    assert_eq!(
        plan.items.iter().map(|i| i.status).collect::<Vec<_>>(),
        vec![
            TodoStatus::Pending,
            TodoStatus::InProgress,
            TodoStatus::Pending,
            TodoStatus::Pending,
            TodoStatus::Pending,
        ],
        "a refused completion must stay pending, not become in_progress:\n{}",
        report.render
    );
    assert_eq!(report.progress.in_progress, 1, "{}", report.render);
    assert_eq!(
        report.render.matches("[>]").count(),
        1,
        "only the truly in-progress item may render [>]:\n{}",
        report.render
    );
    assert!(report.render.contains("1. [ ] 盘点目录"), "{}", report.render);
    assert!(report.render.contains("2. [>] 整理文件"), "{}", report.render);

    // Moving on from an already in-progress row without evidence must not
    // leave the old row running beside the new one.
    let mut plan2 = Plan::new("v311-advance");
    plan2
        .apply(&PlanRequest {
            items: items(&[
                ("step one", TodoStatus::InProgress),
                ("step two", TodoStatus::Pending),
                ("step three", TodoStatus::Pending),
            ]),
            reason: String::new(),
        })
        .unwrap();
    let report2 = plan2
        .apply(&PlanRequest {
            items: items(&[
                ("step one", TodoStatus::Completed),
                ("step two", TodoStatus::InProgress),
                ("step three", TodoStatus::Pending),
            ]),
            reason: String::new(),
        })
        .unwrap();
    assert_eq!(plan2.progress().in_progress, 1, "{}", report2.render);
    assert_eq!(plan2.items[0].status, TodoStatus::Pending, "{}", report2.render);
    assert_eq!(plan2.items[1].status, TodoStatus::InProgress, "{}", report2.render);
}

fn gui_plan_parser(src: &str) -> String {
    ["planItemText", "planItemStatus", "planItemsFromArgs", "planItemsFromResult"]
        .iter()
        .map(|n| js_function(src, n))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn gui_parser_reads_the_accepted_ledger_render_as_one_in_progress() {
    let mut plan = Plan::new("v311-gui-parse");
    let report = plan
        .apply(&PlanRequest {
            items: items(&[
                ("盘点目录", TodoStatus::Completed),
                ("整理文件", TodoStatus::InProgress),
                ("生成清单", TodoStatus::Pending),
                ("读回验证", TodoStatus::Pending),
                ("汇报结果", TodoStatus::Pending),
            ]),
            reason: String::new(),
        })
        .unwrap();
    let src = web("app-tools.js");
    let script = format!(
        "{parsers}\nvar rows = planItemsFromResult({ans});\nprint(JSON.stringify(rows));\n",
        parsers = gui_plan_parser(&src),
        ans = serde_json::to_string(&report.render).unwrap(),
    );
    let out = common::eval(&script);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("parser returned {out:?} ({e})"));
    let statuses: Vec<&str> = rows
        .iter()
        .map(|r| r["status"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        statuses,
        vec!["pending", "in_progress", "pending", "pending", "pending"],
        "the GUI panel/strip must show exactly one running row: {out}"
    );
}

#[test]
fn cli_tui_follows_the_ledger_result_and_shift_enter_newline() {
    let app = std::fs::read_to_string(repo_root().join("close-cli/src/tui/app.rs"))
        .expect("close-cli/src/tui/app.rs");
    let m = std::fs::read_to_string(repo_root().join("close-cli/src/tui/mod.rs"))
        .expect("close-cli/src/tui/mod.rs");
    assert!(
        app.contains("pub fn parse_todos_result("),
        "the TUI must parse the ledger's ACCEPTED checklist from the result"
    );
    assert!(
        app.contains("AgentEvent::TodoList"),
        "the TUI must apply the result-derived checklist"
    );
    assert!(
        m.contains("parse_todos_result(result)") && m.contains("AgentEvent::TodoList"),
        "the worker's tool trace must send the accepted checklist to the TUI"
    );
    assert!(
        app.contains("pub fn composer_enter_action(")
            && app.contains("KeyModifiers::SHIFT")
            && app.contains("composer_enter_action(m)"),
        "the TUI composer must send on Enter/Ctrl+Enter and newline on Shift+Enter/Alt+Enter"
    );
}
