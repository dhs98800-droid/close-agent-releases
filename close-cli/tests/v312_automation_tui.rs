//! v3.1.2 — TUI automation panel: visible and manageable from the terminal.
//!
//! Drives the real App + renderer with durable schedule / goal / team / webhook
//! state seeded on disk, sends real key events, and asserts both the frame and
//! the resulting store state.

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

use crate::tui::app::{App, Mode};

fn frame_of(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| crate::tui::render::render_app(f, app)).unwrap();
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
                if crate::style::display_width(sym) >= 2 {
                    skip = true;
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn automation_panel_is_visible_and_manages_schedule_goal_team_and_webhooks() {
    let dir = tempfile::tempdir().unwrap();
    let old_data = std::env::var_os("CLOSE_CODE_DATA_DIR");
    std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());

    let sched = close_core::automation::schedule::create(close_core::automation::schedule::ScheduleCreateRequest {
        title: "TUI Ping".into(),
        prompt: "ping".into(),
        timing: close_core::automation::schedule_time::Timing::Every { every_seconds: 60 },
        target: close_core::automation::schedule::ScheduleTarget::Session { session_id: "tui-root".into() },
    })
    .unwrap();
    close_core::automation::goal::create("tui-root", "TUI goal", Some(4)).unwrap();
    close_core::automation::team::create("tui-root", "TUI team task", "details", &[], &[]).unwrap();
    let rule = close_core::automation::webhook::create_rule(
        "TUI hook",
        Some("tui-secret".into()),
        None,
        close_core::automation::webhook::WebhookAction::Notify {
            title: "T".into(),
            message: "M".into(),
        },
    )
    .unwrap();

    let (to_agent, _sent) = channel();
    let (_events, from_agent) = channel();
    let mut app = App::new(to_agent, from_agent, crate::style::Style::detect());
    app.session_id = Some("tui-root".to_string());

    assert!(app.handle_command("/automation"));
    assert_eq!(app.mode, Mode::Automation);
    let frame = frame_of(&mut app, 110, 40).join("\n");
    // v5.0.0: the terminal is English-only; App::new defaults to En and even
    // an explicit Lang::Zh handle resolves to the same English panel title.
    assert!(frame.contains("Automation"), "{frame}");
    assert_eq!(app.lang, close_cli::i18n::Lang::En);
    app.lang = close_cli::i18n::Lang::Zh;
    let frame_zh = frame_of(&mut app, 110, 40).join("\n");
    assert!(frame_zh.contains("Automation"), "{frame_zh}");
    assert!(!frame_zh.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{frame_zh}");
    app.lang = close_cli::i18n::Lang::En;
    let frame_en = frame_of(&mut app, 110, 40).join("\n");
    assert!(frame_en.contains("Automation"), "{frame_en}");
    assert!(frame.contains("TUI Ping"), "{frame}");
    assert!(frame.contains("TUI Ping"), "{frame}");
    assert!(frame.contains("TUI goal"), "{frame}");
    assert!(frame.contains("TUI team task"), "{frame}");
    assert!(frame.contains("TUI hook"), "{frame}");
    assert!(frame.contains("ralph-loop"), "{frame}");

    // Row 0 = schedule: p pauses, p resumes.
    assert_eq!(app.automation_rows[0].kind, "schedule");
    app.handle_key(key(KeyCode::Char('p')));
    let paused = close_core::automation::schedule::view(&sched.id).unwrap().unwrap();
    assert_eq!(paused.status, close_core::automation::schedule::TaskStatus::Paused);
    app.handle_key(key(KeyCode::Char('p')));
    let resumed = close_core::automation::schedule::view(&sched.id).unwrap().unwrap();
    assert_eq!(resumed.status, close_core::automation::schedule::TaskStatus::Active);

    // Move to the team row and claim -> complete.
    let team_idx = app
        .automation_rows
        .iter()
        .position(|r| r.kind == "team")
        .expect("team row");
    while app.automation_sel < team_idx {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.automation_sel, team_idx);
    app.handle_key(key(KeyCode::Enter));
    let claimed = close_core::automation::team::get("tui-root", "task-1").unwrap();
    assert_eq!(claimed["status"], "in_progress");
    app.handle_key(key(KeyCode::Enter));
    let completed = close_core::automation::team::get("tui-root", "task-1").unwrap();
    assert_eq!(completed["status"], "completed");

    // Webhook row toggles enabled/disabled.
    let wh_idx = app
        .automation_rows
        .iter()
        .position(|r| r.kind == "webhook")
        .expect("webhook row");
    while app.automation_sel < wh_idx {
        app.handle_key(key(KeyCode::Down));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(!close_core::automation::webhook::get_rule(&rule.id).unwrap().unwrap().enabled);
    app.handle_key(key(KeyCode::Enter));
    assert!(close_core::automation::webhook::get_rule(&rule.id).unwrap().unwrap().enabled);

    // Goal row: toggle pauses and resumes.
    let goal_idx = app.automation_rows.iter().position(|r| r.kind == "goal").expect("goal row");
    while app.automation_sel > goal_idx {
        app.handle_key(key(KeyCode::Up));
    }
    app.handle_key(key(KeyCode::Char('p')));
    assert_eq!(
        close_core::automation::goal::get("tui-root").unwrap().unwrap().phase,
        close_core::automation::goal::GoalPhase::Paused
    );
    app.handle_key(key(KeyCode::Char('p')));
    assert_eq!(
        close_core::automation::goal::get("tui-root").unwrap().unwrap().phase,
        close_core::automation::goal::GoalPhase::Active
    );

    // Delete the schedule row with two presses of d.
    while app.automation_sel > 0 {
        app.handle_key(key(KeyCode::Up));
    }
    assert_eq!(app.automation_rows[0].kind, "schedule");
    app.handle_key(key(KeyCode::Char('d')));
    assert!(app.automation_confirm_delete);
    app.handle_key(key(KeyCode::Char('d')));
    assert!(close_core::automation::schedule::view(&sched.id).unwrap().is_none());

    // Esc returns to the normal screen.
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.mode, Mode::Normal);

    match old_data {
        Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
        None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
    }
}
