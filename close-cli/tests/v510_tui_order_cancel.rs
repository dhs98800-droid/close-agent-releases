//! v5.1.0 — TUI transcript ordering (true arrival order) and Ctrl+C commit-once.
//!
//! Bug 1: Ctrl+C after a tool call re-pushed the cumulative answer (or the
//! previous turn's assistant row) so the last paragraph appeared twice.
//! Bug 2: a turn with >= 2 tool calls hoisted every tool to the first tool's
//! position, pushing assistant text written between calls below the whole tool
//! list. These tests drive the real App/render and assert both live frames and
//! replayed history.

#[path = "../src/style.rs"]
mod style;
#[path = "../src/term_probe.rs"]
mod term_probe;
#[path = "../src/parity.rs"]
mod parity;
#[path = "../src/log_sink.rs"]
mod log_sink;
#[path = "../src/tui/mod.rs"]
mod tui;

use std::sync::mpsc::channel;

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use tui::app::{AgentEvent, App};
use tui::render::render_app;
use tui::store::Store;
use tui::UserInput;

fn app() -> App {
    let (tx, _rx) = channel::<UserInput>();
    let (_t, ev) = channel::<AgentEvent>();
    App::new(tx, ev, style::Style::resolve(false))
}

fn frame_sized(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    t.draw(|f| render_app(f, app)).expect("draw");
    let buf = t.backend().buffer();
    (0..h)
        .map(|y| {
            let mut line = String::new();
            let mut skip = false;
            for x in 0..w {
                if skip {
                    skip = false;
                    continue;
                }
                let sym = buf[(x, y)].symbol();
                line.push_str(sym);
                if style::display_width(sym) >= 2 {
                    skip = true;
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

fn frame(app: &mut App) -> Vec<String> {
    frame_sized(app, 132, 60)
}

fn screen(f: &[String]) -> String {
    f.join("\n")
}

fn pos(f: &[String], needle: &str) -> usize {
    f.iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("missing {needle:?} in:\n{}", screen(f)))
}

fn occurrences(s: &str, needle: &str) -> usize {
    s.matches(needle).count()
}

fn ctrl_c(a: &mut App) {
    a.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('c'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
}

fn tool_row_meta(name: &str, args: &str, call_id: &str) -> serde_json::Value {
    serde_json::json!([{
        "name": name,
        "status": "ok",
        "call_id": call_id,
        "args": args,
        "result": "ok",
        "error": serde_json::Value::Null
    }])
}

#[test]
fn multi_round_text_tool_text_tool_text_keeps_true_order_live_and_on_replay() {
    let mut a = app();
    a.submit_with("go");
    a.apply_event(AgentEvent::Delta("First paragraph.".into()));
    a.apply_event(AgentEvent::ToolCallStarted {
        tool: "read_file".into(),
        args: r#"{"path":"a.txt"}"#.into(),
    });
    a.apply_event(AgentEvent::ToolCall(
        "read_file".into(),
        r#"{"path":"a.txt"}"#.into(),
        true,
        5,
        None,
    ));
    // Text after the first tool streams live below it.
    a.apply_event(AgentEvent::Delta("Second paragraph.".into()));
    let f = frame(&mut a);
    assert!(pos(&f, "First paragraph.") < pos(&f, "Read file a.txt"));
    assert!(pos(&f, "Read file a.txt") < pos(&f, "Second paragraph."));
    // A second tool starts: the text already on screen stays ABOVE the live
    // "Running ..." summary (it used to jump below the tool list).
    a.apply_event(AgentEvent::ToolCallStarted {
        tool: "run_shell".into(),
        args: r#"{"command":"echo hi"}"#.into(),
    });
    let f = frame(&mut a);
    let p1 = pos(&f, "First paragraph.");
    let read_head = pos(&f, "Read 1 file");
    let p2 = pos(&f, "Second paragraph.");
    let running = pos(&f, "Running echo hi");
    assert!(p1 < read_head && read_head < p2, "{}", screen(&f));
    assert!(p2 < running, "live tool summary must follow shown prose:\n{}", screen(&f));
    // Tool 2 completes: its block stays between paragraph 2 and paragraph 3.
    a.apply_event(AgentEvent::ToolCall(
        "run_shell".into(),
        r#"{"command":"echo hi"}"#.into(),
        true,
        5,
        None,
    ));
    a.apply_event(AgentEvent::Delta("Final paragraph.".into()));
    let f = frame(&mut a);
    assert!(
        pos(&f, "First paragraph.") < pos(&f, "Read 1 file")
            && pos(&f, "Read 1 file") < pos(&f, "Second paragraph.")
            && pos(&f, "Second paragraph.") < pos(&f, "Ran 1 command")
            && pos(&f, "Ran 1 command") < pos(&f, "Final paragraph."),
        "collapsed live order must be text -> tool -> text -> tool -> text:\n{}",
        screen(&f)
    );
    a.apply_event(AgentEvent::Done {
        answer: "First paragraph.Second paragraph.Final paragraph.".into(),
        steps: 3,
        tool_calls: 2,
        duration_ms: 40,
    });
    let f = frame(&mut a);
    assert!(
        pos(&f, "First paragraph.") < pos(&f, "Read 1 file")
            && pos(&f, "Read 1 file") < pos(&f, "Second paragraph.")
            && pos(&f, "Second paragraph.") < pos(&f, "Ran 1 command")
            && pos(&f, "Ran 1 command") < pos(&f, "Final paragraph."),
        "completed live order:\n{}",
        screen(&f)
    );

    // ---- replay from the session database (the same rows the worker stores:
    // assistant paragraph, tool row, assistant paragraph, tool row, final) ---
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    let sid = "sess-order";
    let ts = "2026-12-28T00:00:00Z";
    {
        let db = close_gui::db::Db::open_at(&path).unwrap();
        db.create_session(sid, "order replay", ts).unwrap();
        db.add_message(sid, "user", "go", None, ts).unwrap();
        db.add_message(sid, "assistant", "First paragraph.", None, ts).unwrap();
        db.add_message(
            sid,
            "tool",
            "read_file ok",
            Some(&tool_row_meta("read_file", r#"{"path":"a.txt"}"#, "c1")),
            ts,
        )
        .unwrap();
        db.add_message(sid, "assistant", "Second paragraph.", None, ts).unwrap();
        db.add_message(
            sid,
            "tool",
            "run_shell ok",
            Some(&tool_row_meta("run_shell", r#"{"command":"echo hi"}"#, "c2")),
            ts,
        )
        .unwrap();
        db.add_message(sid, "assistant", "Final paragraph.", None, ts).unwrap();
    }
    let mut r = app();
    r.attach_store(Store::open_at(&path).unwrap());
    r.open_session(sid);
    let f = frame(&mut r);
    assert!(
        pos(&f, "First paragraph.") < pos(&f, "Read 1 file")
            && pos(&f, "Read 1 file") < pos(&f, "Second paragraph.")
            && pos(&f, "Second paragraph.") < pos(&f, "Ran 1 command")
            && pos(&f, "Ran 1 command") < pos(&f, "Final paragraph."),
        "replayed collapsed order:\n{}",
        screen(&f)
    );
    // Expanded replay keeps the same interleave with the tool rows inside
    // their own segment (never hoisted above paragraph 2).
    r.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('e'),
        crossterm::event::KeyModifiers::NONE,
    ));
    let f = frame(&mut r);
    assert!(
        pos(&f, "First paragraph.") < pos(&f, "Reads · 1")
            && pos(&f, "Reads · 1") < pos(&f, "Read file a.txt")
            && pos(&f, "Read file a.txt") < pos(&f, "Second paragraph.")
            && pos(&f, "Second paragraph.") < pos(&f, "Commands · 1")
            && pos(&f, "Commands · 1") < pos(&f, "Ran echo hi")
            && pos(&f, "Ran echo hi") < pos(&f, "Final paragraph."),
        "replayed expanded order:\n{}",
        screen(&f)
    );
}

fn assistant_rows(path: &std::path::PathBuf, sid: &str) -> Vec<String> {
    let db = close_gui::db::Db::open_at(path).unwrap();
    db.list_messages(sid)
        .unwrap()
        .into_iter()
        .filter(|r| r.role == "assistant" && !r.content.trim().is_empty())
        .map(|r| r.content)
        .collect()
}

#[test]
fn ctrl_c_after_a_tool_never_repeats_the_paragraph_in_screen_or_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    let mut a = app();
    a.attach_store(Store::open_at(&path).unwrap());
    a.submit_with("go");
    let sid = a.session_id.clone().expect("session");
    a.apply_event(AgentEvent::Delta("Step one text.".into()));
    a.apply_event(AgentEvent::ToolCallStarted {
        tool: "read_file".into(),
        args: r#"{"path":"a.txt"}"#.into(),
    });
    // The worker flushes the streamed paragraph before inserting the tool row;
    // simulate that row here so the history check is realistic.
    {
        let db = close_gui::db::Db::open_at(&path).unwrap();
        db.add_message(&sid, "assistant", "Step one text.", None, "2026-12-28T00:00:01Z")
            .unwrap();
    }
    a.apply_event(AgentEvent::ToolCall(
        "read_file".into(),
        r#"{"path":"a.txt"}"#.into(),
        true,
        5,
        None,
    ));
    ctrl_c(&mut a);
    assert!(a.cancel_flag.load(std::sync::atomic::Ordering::SeqCst));
    // Cooperative cancel settles with the cumulative answer that used to be
    // re-pushed as a second assistant row.
    a.apply_event(AgentEvent::Cancelled {
        answer: "Step one text.".into(),
    });
    let f = frame(&mut a);
    let s = screen(&f);
    assert_eq!(
        occurrences(&s, "Step one text."),
        1,
        "the paragraph must appear once live:\n{s}"
    );
    assert_eq!(occurrences(&s, "[interrupted before the turn finished]"), 1, "{s}");
    let rows = assistant_rows(&path, &sid);
    let joined = rows.join("\n");
    assert_eq!(
        occurrences(&joined, "Step one text."),
        1,
        "history must not repeat the paragraph: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.contains("[interrupted before the turn finished]")),
        "history records the stop marker: {rows:?}"
    );

    // Reopening the session shows the same single paragraph + marker.
    let mut r = app();
    r.attach_store(Store::open_at(&path).unwrap());
    r.open_session(&sid);
    let f = frame(&mut r);
    let s = screen(&f);
    assert_eq!(occurrences(&s, "Step one text."), 1, "replayed once:\n{s}");
    assert_eq!(occurrences(&s, "[interrupted before the turn finished]"), 1, "{s}");
}

#[test]
fn ctrl_c_before_any_output_never_repeats_the_previous_turns_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    let mut a = app();
    a.attach_store(Store::open_at(&path).unwrap());
    a.submit_with("first");
    let sid = a.session_id.clone().expect("session");
    a.apply_event(AgentEvent::Delta("Previous final answer.".into()));
    a.apply_event(AgentEvent::Done {
        answer: "Previous final answer.".into(),
        steps: 1,
        tool_calls: 0,
        duration_ms: 5,
    });
    // Turn 2 is interrupted before the model produced anything.
    a.submit_with("second");
    ctrl_c(&mut a);
    a.apply_event(AgentEvent::Cancelled { answer: String::new() });
    let f = frame(&mut a);
    let s = screen(&f);
    assert_eq!(
        occurrences(&s, "Previous final answer."),
        1,
        "the old answer must not be duplicated by turn 2's cancel:\n{s}"
    );
    assert_eq!(occurrences(&s, "[interrupted before the turn finished]"), 1, "{s}");
    let rows = assistant_rows(&path, &sid);
    let joined = rows.join("\n");
    assert_eq!(
        occurrences(&joined, "Previous final answer."),
        1,
        "history keeps the old answer once: {rows:?}"
    );
    assert_eq!(rows.len(), 2, "previous answer + stop marker: {rows:?}");

    let mut r = app();
    r.attach_store(Store::open_at(&path).unwrap());
    r.open_session(&sid);
    let f = frame(&mut r);
    let s = screen(&f);
    assert_eq!(occurrences(&s, "Previous final answer."), 1, "replayed once:\n{s}");
    assert_eq!(occurrences(&s, "[interrupted before the turn finished]"), 1, "{s}");
}

#[test]
fn ctrl_c_during_streaming_commits_the_partial_answer_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    let mut a = app();
    a.attach_store(Store::open_at(&path).unwrap());
    a.submit_with("go");
    let sid = a.session_id.clone().expect("session");
    a.apply_event(AgentEvent::Delta("Partial streamed answer.".into()));
    ctrl_c(&mut a);
    a.apply_event(AgentEvent::Cancelled {
        answer: "Partial streamed answer.".into(),
    });
    let f = frame(&mut a);
    let s = screen(&f);
    assert_eq!(occurrences(&s, "Partial streamed answer."), 1, "{s}");
    assert_eq!(occurrences(&s, "[interrupted before the turn finished]"), 1, "{s}");
    let rows = assistant_rows(&path, &sid);
    let joined = rows.join("\n");
    assert_eq!(occurrences(&joined, "Partial streamed answer."), 1, "{rows:?}");
    assert!(joined.contains("[interrupted before the turn finished]"), "{rows:?}");

    let mut r = app();
    r.attach_store(Store::open_at(&path).unwrap());
    r.open_session(&sid);
    let f = frame(&mut r);
    let s = screen(&f);
    assert_eq!(occurrences(&s, "Partial streamed answer."), 1, "replayed once:\n{s}");
}
