//! v3.1.2 — CLI/TUI Chinese input, full-width commands and slash-command routing.
//!
//! These tests compile the real TUI modules (same #[path] pattern as
//! tui_scenarios.rs) and fail on the pre-fix baseline for behavioural reasons:
//!   * `／help` / `／ｈｅｌｐ` stayed "Unknown command" instead of opening Help;
//!   * a full-width answer digit (`１`) was ignored in the ask card;
//!   * `/你好` was routed as an unknown slash command instead of a message
//!     (source rule checked in close-gui/tests/v311_ime_shortcuts.rs).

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

use tui::app::{AgentEvent, App, Mode};
use tui::UserInput;

fn app() -> App {
    let (to_agent, _sent) = channel::<UserInput>();
    let (_events, from_agent) = channel::<AgentEvent>();
    App::new(to_agent, from_agent, style::Style::detect())
}

#[test]
fn fullwidth_slash_commands_reach_the_real_command() {
    let mut a = app();
    assert!(
        a.handle_command("／help"),
        "a full-width slash command must be handled, not fall through"
    );
    assert_eq!(a.mode, Mode::Help, "／help must open Help");

    let mut b = app();
    assert!(b.handle_command("／ｈｅｌｐ"), "full-width letters must fold to ASCII");
    assert_eq!(b.mode, Mode::Help);

    let mut c = app();
    assert!(
        !c.handle_command("／quit"),
        "／quit must quit just like /quit"
    );
}

#[test]
fn fullwidth_digit_answers_the_ask_card() {
    let mut a = app();
    let (reply_tx, reply_rx) = channel();
    a.apply_event(AgentEvent::Ask {
        question: "要哪一个？".into(),
        options: vec!["旧方案".into(), "新方案".into()],
        reply: reply_tx,
    });
    a.handle_key(KeyEvent::new(KeyCode::Char('１'), KeyModifiers::NONE));
    assert!(a.ask.is_none(), "１ must select option 1");
    assert_eq!(reply_rx.try_recv().unwrap().unwrap(), "旧方案");
}
