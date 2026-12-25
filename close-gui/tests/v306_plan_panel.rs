//! v3.0.6 — the plan strip and the resident list follow the LEDGER, not the model.
//!
//! Before this release both surfaces drew the plan from the ARGUMENTS of
//! todo_write: the strip from event.args.items, and the floating panel from the
//! start event. The arguments are the model's claim. The ledger's ANSWER is the
//! list it accepted after checking every completion against a real action, so
//! the two disagree exactly when a step was claimed done without evidence — and
//! the UI was showing the claim.
//!
//! Two layers here, neither of them a grep for a comment:
//!   1. BEHAVIOURAL — the shipped parsers and the new finish-path sync run in
//!      boa_engine (pure Rust, tests/common), fed the answer strings the Rust
//!      ledger really produces for this fixture;
//!   2. ORDER — the strip and the replay path must consult the result BEFORE
//!      the arguments, because "fall back" and "prefer" are one swap apart.

mod common;

use std::path::PathBuf;

use close_core::plan_ledger::{ActionKind, Plan, PlanRequest, TodoItem, TodoStatus};

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Extract "function name(...) { ... }" by brace matching (strings respected).
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("app source lost {needle}"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    // A one-line comment is skipped too: prose contains apostrophes, and one of
    // them would otherwise open a string that never closes.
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

/// The shipped pure parsers, verbatim, in dependency order.
fn parsers(src: &str) -> String {
    ["planItemText", "planItemStatus", "planItemsFromArgs", "planItemsFromResult"]
        .iter()
        .map(|n| js_function(src, n))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One parsed row, as the panel and the strip see it.
#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
struct Row {
    #[serde(alias = "text")]
    text: String,
    status: String,
}

/// Run the SHIPPED planItemsFromResult over one answer string.
fn parse_with_shipped_js(answer: &str) -> Vec<Row> {
    let src = web("app-tools.js");
    let script = format!(
        "{parsers}\nvar rows = planItemsFromResult({answer});\nprint(JSON.stringify(rows));\n",
        parsers = parsers(&src),
        answer = serde_json::to_string(answer).expect("answer is a string"),
    );
    let out = common::eval(&script);
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("parser returned {out:?} ({e})"))
}

fn req(rows: &[(&str, TodoStatus)]) -> PlanRequest {
    PlanRequest {
        items: rows
            .iter()
            .map(|(c, s)| TodoItem {
                content: (*c).to_string(),
                status: *s,
            })
            .collect(),
        reason: String::new(),
    }
}

/// A plan with all four marks, produced by the real ledger: one step earned
/// (a real file change), one running, one untouched, one cancelled.
fn four_marks() -> (Plan, String) {
    let mut plan = Plan::new("panel-contract");
    plan.apply(&req(&[
        ("edit note.txt", TodoStatus::InProgress),
        ("run the tests", TodoStatus::InProgress),
        ("write docs", TodoStatus::Pending),
        ("drop the mock", TodoStatus::Pending),
    ]))
    .expect("the first plan is a creation, never a structural edit");
    plan.push_action(
        ActionKind::FileChanged,
        "write_file",
        "/w/note.txt",
        true,
        "created",
    );
    let report = plan
        .apply(&req(&[
            ("edit note.txt", TodoStatus::Completed),
            ("run the tests", TodoStatus::InProgress),
            ("write docs", TodoStatus::Pending),
            ("drop the mock", TodoStatus::Cancelled),
        ]))
        .expect("a status-only update needs no reason");
    (plan, report.render)
}

#[test]
fn every_mark_the_ledger_prints_survives_the_panel_parser() {
    let (_plan, render) = four_marks();
    // The producer really printed all four marks, including the two the parser
    // used to get wrong.
    for mark in ["[x]", "[>]", "[ ]", "[-]"] {
        assert!(render.contains(mark), "the ledger must print {mark}: {render}");
    }
    let rows = parse_with_shipped_js(&render);
    assert_eq!(
        rows.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
        vec!["completed", "in_progress", "pending", "cancelled"],
        "a running step must survive: it used to be dropped, which left the list \
         with a hole and the strip counting a plan that never existed. render:\n{render}"
    );
    assert_eq!(
        rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        vec!["edit note.txt", "run the tests", "write docs", "drop the mock"],
        "the evidence line, the progress line and the revision are not steps"
    );
    // The counted progress the user reads comes from the same answer.
    assert!(render.contains("progress 33%"), "{render}");
}

#[test]
fn a_refused_claim_parses_as_the_plan_the_ledger_kept() {
    let mut plan = Plan::new("panel-refused");
    plan.apply(&req(&[
        ("edit note.txt", TodoStatus::InProgress),
        ("write docs", TodoStatus::Pending),
    ]))
    .expect("creation");
    // No action ran, so both completions are refused and the plan is untouched.
    let report = plan
        .apply(&req(&[
            ("edit note.txt", TodoStatus::Completed),
            ("write docs", TodoStatus::Completed),
        ]))
        .expect("a refused completion is a report, not an error");
    assert_eq!(report.rejected.len(), 2, "{}", report.render);
    // The tool appends these bullets after the render; "- step 1 ..." looks like
    // a list row and must NOT be mistaken for one.
    let answer = format!(
        "{}\n\nREFUSED completions (the step was NOT marked done; do the work it names, then tick it again):\n{}",
        report.render,
        report
            .rejected
            .iter()
            .map(|r| format!("- {r}\n"))
            .collect::<String>()
    );
    let rows = parse_with_shipped_js(&answer);
    assert_eq!(rows.len(), 2, "the refusal bullets are prose, not steps: {answer}");
    assert_eq!(
        rows.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
        vec!["in_progress", "pending"],
        "the claim was refused, so nothing may read done — and the pending row must not become a second in_progress: {answer}"
    );
    assert!(answer.contains("progress 0%"), "{answer}");
}

#[test]
fn the_strip_consults_the_result_before_the_arguments() {
    let src = web("app-tools.js");
    let live = js_function(&src, "syncPlanStripFromTool");
    let result_at = live.find("planItemsFromResult(result)").expect(
        "the live strip must read the finished call's result: it is the only list \
         the ledger accepted",
    );
    let args_at = live
        .find("planItemsFromArgs(args)")
        .expect("the arguments stay as a fallback for a result that carries no list");
    assert!(
        result_at < args_at,
        "the result must be consulted FIRST, otherwise a refused completion keeps \
         the strip green:\n{live}"
    );

    let replay = js_function(&src, "replayPlanStrip");
    let replay_result = replay.find("planItemsFromResult(meta.result").expect("replay result");
    let replay_args = replay.find("planItemsFromArgs(meta.args)").expect("replay args");
    assert!(
        replay_result < replay_args,
        "a replayed turn must redraw the accepted list too:\n{replay}"
    );
}

#[test]
fn the_finished_call_corrects_the_resident_list() {
    let src = web("app-tools.js");
    let body = js_function(&src, "syncTodoPanelFromTool");
    for needle in [
        "planItemsFromResult(evt.output)",
        "todoSessionFor(evt)",
        "window.TodoPanel.setTodos(owner, panelRows)",
        "content: r.text",
    ] {
        assert!(body.contains(needle), "syncTodoPanelFromTool lost {needle}:\n{body}");
    }
    assert!(
        body.contains("evt.status !== \"ok\""),
        "a failed call must not rewrite the plan:\n{body}"
    );

    // It is wired to the FINISH event, not the start event: the start event has
    // already written the claim (that line is pinned by v140 and stays).
    // There are two dispatchers (the live one and the replay one), so scan every
    // tool_call_finished block: the correction must sit inside the LIVE one.
    let app = close_gui::server::app_js_source();
    let mut at = 0usize;
    let mut wired = false;
    while let Some(off) = app[at..].find("case \"tool_call_finished\":") {
        let case = at + off;
        let end = app[case..]
            .find("break;")
            .map(|o| case + o)
            .unwrap_or(app.len());
        if app[case..end].contains("syncTodoPanelFromTool(event)") {
            wired = true;
            break;
        }
        at = case + 1;
    }
    assert!(
        wired,
        "the correction must run inside a tool_call_finished case, not on the          start event (that one already wrote the claim)"
    );

    // Behavioural: the shipped function, the real parser, stubbed collaborators.
    let script = format!(
        r#"
var currentSessionId = "s1";
var taskSessionMap = {{}};
var panelCalls = [];
var lightsSeen = [];
var window = {{ TodoPanel: {{ setTodos: function (sid, rows) {{ panelCalls.push({{ sid: sid, rows: rows }}); }} }} }};
function syncPlanLightsFromTodos(rows) {{ lightsSeen.push(rows); }}
{parsers}
{session}
{sync}
syncTodoPanelFromTool({{ name: "todo_write", status: "ok", session_id: "s1", output: {answer} }});
syncTodoPanelFromTool({{ name: "write_file", status: "ok", session_id: "s1", output: {answer} }});
syncTodoPanelFromTool({{ name: "todo_write", status: "error", session_id: "s1", output: {answer} }});
print(JSON.stringify({{ panels: panelCalls, lights: lightsSeen.length }}));
"#,
        parsers = parsers(&src),
        session = js_function(&src, "todoSessionFor"),
        sync = body,
        answer = serde_json::to_string(&four_marks().1).expect("string"),
    );
    let out = common::eval(&script);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{out} ({e})"));
    let panels = v["panels"].as_array().expect("panel calls");
    assert_eq!(
        panels.len(),
        1,
        "exactly one call may reach the panel: a foreign tool and a failed call must not: {out}"
    );
    assert_eq!(panels[0]["sid"], "s1");
    let rows = panels[0]["rows"].as_array().expect("rows");
    assert_eq!(
        rows.iter().map(|r| r["status"].as_str().unwrap_or("")).collect::<Vec<_>>(),
        vec!["completed", "in_progress", "pending", "cancelled"],
        "the panel gets the ACCEPTED list, not the claim: {out}"
    );
    assert_eq!(
        rows[0]["content"], "edit note.txt",
        "TodoPanel.setTodos reads content, so the text field must be renamed: {out}"
    );
    assert_eq!(v["lights"].as_u64(), Some(1), "the in-message card follows too: {out}");
}
