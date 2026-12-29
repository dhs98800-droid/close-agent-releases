//! v5.0.0 — CLI/TUI activity folds, English summaries and narration notes.
//!
//! Drives the real App through AgentEvents and crossterm keys and asserts on
//! the rendered TestBackend frame, the same way tui_scenarios.rs does.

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

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

use close_cli::i18n::Lang;
use tui::activity::{ActivityBlock, Class, FoldReason, FoldSource, TurnStatus};
use tui::app::{AgentEvent, App, MessageRole, Mode};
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
    frame_sized(app, 140, 60)
}

fn screen(f: &[String]) -> String {
    f.join("\n")
}

fn must_contain(f: &[String], needle: &str) {
    assert!(
        f.iter().any(|l| l.contains(needle)),
        "screen never says {needle:?}:\n{}\n",
        screen(f)
    );
}

fn must_not_contain(f: &[String], needle: &str) {
    assert!(
        !f.iter().any(|l| l.contains(needle)),
        "screen still says {needle:?}:\n{}\n",
        screen(f)
    );
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn tool(a: &mut App, name: &str, args: &str, ok: bool) {
    a.apply_event(AgentEvent::ToolCall(name.into(), args.into(), ok, 5, None));
}

#[test]
fn live_tool_start_and_results_update_the_folded_summary() {
    let mut a = app();
    // A tool that just started shows the live "Reading …" fragment.
    a.apply_event(AgentEvent::ToolCallStarted {
        tool: "read_file".into(),
        args: r#"{"path":"src/utils.js"}"#.into(),
    });
    let f = frame(&mut a);
    must_contain(&f, "Reading utils.js");
    assert!(!has_cjk(&screen(&f)));

    // Result clears live; a single completed call stays a normal row.
    tool(&mut a, "read_file", r#"{"path":"src/utils.js"}"#, true);
    let f = frame(&mut a);
    must_contain(&f, "Read file utils.js");
    must_not_contain(&f, "Reading utils.js");

    // Second call started: live "Running cargo test", completed count kept.
    a.apply_event(AgentEvent::ToolCallStarted {
        tool: "run_shell".into(),
        args: r#"{"command":"cargo test"}"#.into(),
    });
    let f = frame(&mut a);
    must_contain(&f, "Read 1 file, Running cargo test");
    must_contain(&f, "e expand");

    // Second call finished: summary accumulates both classes, default folded.
    tool(&mut a, "run_shell", r#"{"command":"cargo test"}"#, true);
    let f = frame(&mut a);
    must_contain(&f, "Read 1 file, Ran 1 command");
    must_contain(&f, "e expand");
    must_not_contain(&f, "Read file utils.js");
    assert_eq!(a.activity_blocks.len(), 1);
    assert!(a.activity_blocks[0].fold.folded);
    assert_eq!(a.activity_blocks[0].fold.source, FoldSource::Default);
}

#[test]
fn thoughts_and_mixed_classes_use_the_fixed_english_order() {
    let mut a = app();
    for i in 0..14 {
        tool(
            &mut a,
            "write_file",
            &format!(r#"{{"path":"src/f{i}.rs","content":"a\nb"}}"#),
            true,
        );
    }
    for i in 0..6 {
        tool(&mut a, "read_file", &format!(r#"{{"path":"src/r{i}.rs"}}"#), true);
    }
    for _ in 0..27 {
        a.apply_event(AgentEvent::ReasoningDelta("thinking".into()));
        a.apply_event(AgentEvent::Delta("step".into()));
    }
    tool(&mut a, "run_shell", r#"{"command":"cargo test"}"#, true);
    tool(&mut a, "web_search", r#"{"query":"activity"}"#, true);
    a.apply_event(AgentEvent::Done {
        answer: "done".into(),
        steps: 2,
        tool_calls: 20,
        duration_ms: 10,
    });
    let f = frame(&mut a);
    // v5.1.0: a turn is rendered as one activity block per contiguous
    // thinking/tool run (true arrival order), so the 27 thinking runs and the
    // 20 tool calls are summarised in their own segments. Each segment still
    // uses the fixed English class order and singular/plural templates.
    let head = f
        .iter()
        .find(|l| l.contains("Edited 14 files"))
        .unwrap_or_else(|| panic!("no activity head: {}", screen(&f)));
    assert!(head.contains("Read 6 files"), "{head}");
    assert!(head.contains("Thought 27 times"), "{head}");
    let tail = f
        .iter()
        .find(|l| l.contains("Ran 1 command"))
        .unwrap_or_else(|| panic!("no second segment head: {}", screen(&f)));
    assert!(tail.contains("Searched once"), "{tail}");
    let all = screen(&f);
    assert!(!has_cjk(&all));
}

#[test]
fn user_expand_survives_later_events_and_shows_sections() {
    let mut a = app();
    for i in 0..6 {
        a.apply_event(AgentEvent::ToolCallStarted {
            tool: "write_file".into(),
            args: format!(r#"{{"path":"src/m{i}.rs","content":"a\nb\nc"}}"#),
        });
        tool(&mut a, "write_file", &format!(r#"{{"path":"src/m{i}.rs","content":"a\nb\nc"}}"#), true);
    }
    let f = frame(&mut a);
    must_contain(&f, "Edited 6 files");
    assert_eq!(a.activity_blocks[0].fold.reason, Some(FoldReason::LongEdits));
    assert_eq!(a.activity_blocks[0].fold.source, FoldSource::Auto);

    // e expands the latest block when none is focused.
    a.handle_key(key('e'));
    assert_eq!(a.activity_blocks[0].fold.source, FoldSource::User);
    assert!(!a.activity_blocks[0].fold.folded);
    let f = frame(&mut a);
    must_contain(&f, "Edits · 6");
    must_contain(&f, "src/m0.rs");
    must_contain(&f, "e collapse");

    // A later event must NOT fold the block back (user override wins).
    tool(&mut a, "run_shell", r#"{"command":"cargo test"}"#, true);
    let f = frame(&mut a);
    must_contain(&f, "Edits · 6");
    must_contain(&f, "Commands · 1");
    assert!(!a.activity_blocks[0].fold.folded);
    assert_eq!(a.activity_blocks[0].fold.source, FoldSource::User);
    let block_key = a.activity_blocks[0].key.clone();
    assert_eq!(a.fold_overrides.get(&block_key), Some(&Some(true)));

    // e again collapses and records the user choice.
    a.handle_key(key('e'));
    assert!(a.activity_blocks[0].fold.folded);
    assert_eq!(a.fold_overrides.get(&block_key), Some(&Some(false)));
}

#[test]
fn bracket_keys_focus_blocks_and_error_or_cancel_auto_folds() {
    let mut a = app();
    let mut h = a;
    // Turn 1: two calls -> folded default.
    h.submit_with("first");
    tool(&mut h, "read_file", r#"{"path":"a.txt"}"#, true);
    tool(&mut h, "run_shell", r#"{"command":"echo hi"}"#, true);
    // Turn 2: thinking only, then cancelled.
    h.submit_with("second");
    h.apply_event(AgentEvent::ReasoningDelta("consider".into()));
    h.apply_event(AgentEvent::Cancelled { answer: String::new() });
    assert_eq!(h.activity_blocks.len(), 2);
    assert_eq!(h.activity_blocks[1].status, TurnStatus::Cancelled);
    assert!(h.activity_blocks[1].fold.folded);
    assert_eq!(h.activity_blocks[1].fold.reason, Some(FoldReason::Cancelled));

    h.handle_key(key(']'));
    assert_eq!(h.focused_block, Some(0));
    h.handle_key(key(']'));
    assert_eq!(h.focused_block, Some(1));
    h.handle_key(key('['));
    assert_eq!(h.focused_block, Some(0));
    let f = frame(&mut h);
    must_contain(&f, "❯ ");
    must_contain(&f, "Cancelled");
    // Esc collapses everything and clears focus.
    h.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(h.focused_block, None);

    // Error turn folds automatically with the Failed prefix.
    h.submit_with("third");
    tool(&mut h, "read_file", r#"{"path":"b.txt"}"#, true);
    h.apply_event(AgentEvent::Error("boom".into()));
    let b = h.activity_blocks.last().unwrap();
    assert_eq!(b.status, TurnStatus::Failed);
    assert!(b.fold.folded);
    let f = frame(&mut h);
    must_contain(&f, "Failed, Read 1 file");
}

#[test]
fn fold_expansion_is_kept_when_switching_and_reopening_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    let sid = "sess-fold";
    let ts = "2026-12-28T00:00:00Z";
    {
        let db = close_gui::db::Db::open_at(&path).unwrap();
        db.create_session(sid, "fold replay", ts).unwrap();
        db.add_message(sid, "user", "audit the tree", None, ts).unwrap();
        for (i, (name, args)) in [
            ("read_file", r#"{"path":"src/a.rs"}"#),
            ("read_file", r#"{"path":"src/b.rs"}"#),
        ]
        .iter()
        .enumerate()
        {
            let meta = serde_json::json!([{
                "name": name,
                "status": "ok",
                "call_id": format!("c{i}"),
                "args": args,
                "result": "ok",
                "error": serde_json::Value::Null
            }]);
            db.add_message(sid, "tool", &format!("{name} ok"), Some(&meta), ts).unwrap();
        }
        db.add_message(sid, "assistant", "finished", None, ts).unwrap();
    }
    let mut a = app();
    a.attach_store(Store::open_at(&path).unwrap());
    // Default replay: two calls fold into the English head.
    a.open_session(sid);
    let f = frame(&mut a);
    must_contain(&f, "Read 2 files");
    must_contain(&f, "e expand");
    must_not_contain(&f, "Read file a.rs");

    // Focus and expand, then leave and reopen the same session.
    a.handle_key(key(']'));
    assert_eq!(a.focused_block, Some(0));
    a.handle_key(key('e'));
    let block_key = a.activity_blocks[0].key.clone();
    assert_eq!(block_key, "sess-fold:0");
    assert_eq!(a.fold_overrides.get(&block_key), Some(&Some(true)));
    let f = frame(&mut a);
    must_contain(&f, "Reads · 2");
    must_contain(&f, "Read file a.rs");
    must_contain(&f, "e collapse");

    a.new_session();
    assert_eq!(a.mode, Mode::Normal);
    a.open_session(sid);
    let f = frame(&mut a);
    must_contain(&f, "Reads · 2");
    must_contain(&f, "Read file b.rs");
    must_contain(&f, "e collapse");
    assert_eq!(a.activity_blocks[0].fold.source, FoldSource::User);
    assert!(!a.activity_blocks[0].fold.folded);
}

#[test]
fn narration_renders_as_a_quiet_note_and_is_deduped_and_capped() {
    let mut a = app();
    // Two tools first so the activity summary exists; notes never count.
    tool(&mut a, "read_file", r#"{"path":"src/lib.rs"}"#, true);
    tool(&mut a, "run_shell", r#"{"command":"cargo test"}"#, true);
    a.apply_event(AgentEvent::Narration("Reading the parser first".into()));
    a.apply_event(AgentEvent::Narration("Reading the parser first".into()));
    let f = frame(&mut a);
    let notes: Vec<&String> = f.iter().filter(|l| l.contains("✎ Note:")).collect();
    assert_eq!(notes.len(), 1, "same text is deduped: {}", screen(&f));
    assert!(notes[0].contains("  ✎ Note: Reading the parser first"), "{notes:?}");
    assert!(
        !f.iter().any(|l| l.contains("Read 1 file, Ran 1 command") && l.contains("Note")),
        "narration must not enter the activity counts"
    );
    // Per-turn cap: three notes total, extras dropped.
    a.apply_event(AgentEvent::Narration("Second note".into()));
    a.apply_event(AgentEvent::Narration("Third note".into()));
    a.apply_event(AgentEvent::Narration("Fourth note".into()));
    let f = frame(&mut a);
    let notes = f.iter().filter(|l| l.contains("✎ Note:")).count();
    assert_eq!(notes, 3, "at most 3 narrations per turn: {}", screen(&f));
    must_not_contain(&f, "Fourth note");

    // Replay: role=system "[narration] {...}" rows enter the timeline.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("n.db");
    let sid = "sess-note";
    let ts = "2026-12-28T00:00:00Z";
    {
        let db = close_gui::db::Db::open_at(&path).unwrap();
        db.create_session(sid, "note replay", ts).unwrap();
        db.add_message(sid, "user", "go", None, ts).unwrap();
        db.add_message(
            sid,
            "system",
            r#"[narration] {"text":"Replayed note","call_id":null}"#,
            None,
            ts,
        )
        .unwrap();
        db.add_message(sid, "assistant", "done", None, ts).unwrap();
    }
    let mut b = app();
    b.attach_store(Store::open_at(&path).unwrap());
    b.open_session(sid);
    let f = frame(&mut b);
    must_contain(&f, "  ✎ Note: Replayed note");
}

#[test]
fn narration_wire_json_and_activity_rules_are_pinned() {
    assert_eq!(
        tui::parse_narration_json(
            r#"{"type":"narration","task_id":"t","call_id":"c1","text":"Reading config"}"#
        )
        .as_deref(),
        Some("Reading config")
    );
    assert_eq!(tui::parse_narration_json(r#"{"type":"narration","text":"  "}"#), None);
    assert_eq!(tui::parse_narration_json(r#"{"type":"reflection","text":"x"}"#), None);

    // Summary order / singulars / +N more / partial args.
    let mut b = ActivityBlock::new("s", 1);
    for i in 0..14 {
        b.tool_finished(
            "write_file",
            &format!(r#"{{"path":"src/f{i}.rs","content":"a\nb"}}"#),
            true,
            None,
        );
    }
    for i in 0..6 {
        b.tool_finished("read_file", &format!(r#"{{"path":"src/r{i}.rs"}}"#), true, None);
    }
    for _ in 0..27 {
        b.record_think_seg();
    }
    b.live = Some(tui::activity::LiveActivity::new("read", "utils.js"));
    assert_eq!(
        b.summary(),
        "Edited 14 files, Read 6 files, Thought 27 times, Reading utils.js"
    );
    b.tool_finished("run_shell", r#"{"command":"cargo test"}"#, true, None);
    b.tool_finished("web_search", r#"{"query":"x"}"#, true, None);
    b.live = Some(tui::activity::LiveActivity::new("read", "utils.js"));
    let s = b.summary();
    assert!(s.contains("+1 more"), "{s}");
    assert!(s.ends_with("Reading utils.js"), "{s}");

    let mut p = ActivityBlock::new("s", 2);
    p.tool_finished("run_shell", "not-json", true, None);
    assert!(p.summary().contains("(partial args)"));

    let mut fail = ActivityBlock::new("s", 3);
    fail.tool_finished("run_shell", r#"{"command":"false"}"#, false, None);
    fail.tool_finished("run_shell", r#"{"command":"false"}"#, false, None);
    assert_eq!(fail.auto_reason(0), Some(FoldReason::Failures));
    fail.finish(TurnStatus::Failed);
    assert!(fail.summary().starts_with("Failed, 2 failed"), "{}", fail.summary());

    // Rules latch once; a user override is never overridden again.
    let mut l = ActivityBlock::new("s", 4);
    for _ in 0..8 {
        l.tool_started("read_file", r#"{"path":"a.rs"}"#);
    }
    l.apply_rules(None, 0);
    assert!(l.fold.folded);
    assert_eq!(l.fold.reason, Some(FoldReason::LongCalls));
    assert_eq!(l.fold.source, FoldSource::Auto);
    l.apply_rules(Some(true), 0);
    assert!(!l.fold.folded);
    l.apply_rules(None, 0);
    assert!(!l.fold.folded, "user expansion wins over later rules");
    l.apply_rules(Some(false), 0);
    assert!(l.fold.folded);

    // One call is not a block; two calls default-fold.
    let mut one = ActivityBlock::new("s", 5);
    one.tool_finished("read_file", r#"{"path":"a.rs"}"#, true, None);
    one.apply_rules(None, 0);
    assert!(!one.fold.folded && !one.is_block_mode());
    let mut two = ActivityBlock::new("s", 6);
    two.tool_finished("read_file", r#"{"path":"a.rs"}"#, true, None);
    two.tool_finished("run_shell", r#"{"command":"cargo test"}"#, true, None);
    two.apply_rules(None, 0);
    assert!(two.fold.folded);
    assert_eq!(two.summary(), "Read 1 file, Ran 1 command");
    // Module derivation for a relative path.
    let mut m = ActivityBlock::new("s", 7);
    m.tool_finished("read_file", r#"{"path":"close-cli/src/main.rs"}"#, true, None);
    assert!(m.stats.modules.contains_key("close-cli"));
    assert_eq!(Class::ORDER[0], Class::Edit);
    let _ = Lang::En;
}
