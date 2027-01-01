//! v5.3.1 — the Linux/TUI fixes, exercised the way a person uses them.
//!
//! Every test here drives the shipped terminal code: the same modules the
//! binary compiles (`#[path]` points at the real files), a real `App`, and
//! real key events. The sandbox findings these tests pin down:
//!
//! * `/panels` used to print a table and stop; the desktop app opens its
//!   panels from a palette, so the terminal now opens them from a list.
//! * a failure used to land in the dim status line, where the next event
//!   wiped it; it now lands in a visible toast under the composer.
//! * a pasted file path is the terminal's version of the desktop app's
//!   dropped file.
//! * a model profile can be added and edited from the terminal, and the
//!   chosen profile is remembered across restarts.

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

use tui::app::{App, Mode};
use tui::render::render_app;

fn harness() -> (App, std::sync::mpsc::Receiver<tui::UserInput>) {
    let (to_agent, sent) = channel::<tui::UserInput>();
    let (_events, from_agent) = channel::<tui::app::AgentEvent>();
    (App::new(to_agent, from_agent, style::Style::detect()), sent)
}

/// An app plus the sender the worker would use, so a test can hand it an
/// event exactly the way the real worker does.
fn harness_with_events() -> (
    App,
    std::sync::mpsc::Receiver<tui::UserInput>,
    std::sync::mpsc::Sender<tui::app::AgentEvent>,
) {
    let (to_agent, sent) = channel::<tui::UserInput>();
    let (events, from_agent) = channel::<tui::app::AgentEvent>();
    (
        App::new(to_agent, from_agent, style::Style::detect()),
        sent,
        events,
    )
}

/// The config directory is process-wide, so the two tests that write one
/// take turns.
fn config_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The text of every rendered row.
fn frame(app: &mut App) -> Vec<String> {
    const W: u16 = 100;
    const H: u16 = 30;
    let mut t = Terminal::new(TestBackend::new(W, H)).expect("test terminal");
    t.draw(|f| render_app(f, app)).expect("draw");
    let buf = t.backend().buffer();
    (0..H)
        .map(|y| {
            let mut line = String::new();
            let mut skip = false;
            for x in 0..W {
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

/// An isolated config directory, so a test never touches the real one.
fn isolated_config_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("close-v531-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp config dir");
    dir
}

#[test]
fn the_panel_palette_opens_and_enter_opens_a_panel() {
    let (mut app, _sent) = harness();
    assert!(app.handle_command("/panels"), "the command must not quit");
    assert_eq!(app.mode, Mode::Panels, "/panels must open the palette");
    assert!(!app.panels.rows.is_empty(), "the palette must list the panels");
    // The first row is the conversation list, and Enter opens it.
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.mode, Mode::Sessions, "Enter must open the selected panel");
}

#[test]
fn the_panel_palette_lists_every_desktop_panel() {
    let entries = tui::gui_panels::panel_entries();
    assert!(entries.len() >= 20, "the map lost rows: {}", entries.len());
    for e in &entries {
        assert!(!e.panel.is_empty(), "a panel row has no name");
        assert!(!e.commands.is_empty(), "panel '{}' has no command", e.panel);
    }
    // Every panel the terminal can open must name a command that exists.
    for e in &entries {
        if let Some(cmd) = e.runnable {
            assert!(
                tui::commands::find(cmd).is_some(),
                "panel '{}' points at the unknown command '{cmd}'",
                e.panel
            );
        }
    }
}

#[test]
fn a_failure_shows_a_toast_the_user_can_see() {
    let (mut app, _sent, events) = harness_with_events();
    // The event the worker sends when a turn fails.
    let _ = events.send(tui::app::AgentEvent::Error("provider unreachable".to_string()));
    app.drain_events();
    let toast = app.toast_text().expect("a failed turn must raise a toast");
    assert!(toast.contains("provider unreachable"), "{toast}");
    let rows = frame(&mut app);
    assert!(
        rows.iter().any(|r| r.contains("provider unreachable")),
        "the failure must be on screen: {rows:?}"
    );
}

#[test]
fn a_pasted_file_path_becomes_a_file_reference() {
    let dir = isolated_config_dir("paste");
    let file = dir.join("notes.txt");
    std::fs::write(&file, "hello").expect("write");
    let inserted = tui::app::pasted_text_to_insert(file.to_string_lossy().as_ref());
    assert_eq!(inserted, format!("@{}", file.to_string_lossy()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pasted_text_is_pasted_as_text() {
    assert_eq!(tui::app::pasted_text_to_insert("hello\r\nworld"), "hello\nworld");
    assert_eq!(tui::app::pasted_text_to_insert("/no/such/path"), "/no/such/path");
}

#[test]
fn the_clipboard_sequence_is_osc52() {
    let seq = tui::clipboard::osc52_sequence("hello");
    assert!(seq.starts_with("\u{1b}]52;c;"), "{seq:?}");
    assert!(seq.ends_with('\u{7}'), "{seq:?}");
}

#[test]
fn a_model_profile_can_be_added_and_edited_from_the_terminal() {
    let _guard = config_lock();
    let dir = isolated_config_dir("models");
    let added = parity::add_profile_in(
        &dir,
        "work",
        "https://example.invalid/v1",
        "secret-key",
        "model-x",
        Some(128_000),
    )
    .expect("the profile must be added");
    assert!(added.contains("work"), "{added}");
    let cfg_text = std::fs::read_to_string(dir.join("config.toml")).expect("config.toml");
    assert!(cfg_text.contains("work"), "{cfg_text}");
    assert!(cfg_text.contains("model-x"), "{cfg_text}");

    parity::set_profile_field_in(&dir, "work", "context_window", "200000")
        .expect("the field must be written");
    let cfg_text = std::fs::read_to_string(dir.join("config.toml")).expect("config.toml");
    assert!(cfg_text.contains("200000"), "{cfg_text}");

    parity::remove_profile_in(&dir, "work").expect("the profile must be removed");
    let cfg_text = std::fs::read_to_string(dir.join("config.toml")).expect("config.toml");
    assert!(!cfg_text.contains("model-x"), "{cfg_text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_turn_transcript_is_merged_without_losing_history() {
    use close_core::provider::ChatMessage;
    let mut history = vec![
        ChatMessage::system("system contract"),
        ChatMessage::user("build the skeleton"),
    ];
    let mut partial = history.clone();
    partial.push(ChatMessage::assistant("working on it"));
    partial.push(ChatMessage::user("continue please"));
    tui::merge_failed_transcript(&mut history, partial);
    assert_eq!(history.len(), 4, "the partial turn must be kept: {history:?}");
    assert!(history.iter().any(|m| m.content == "continue please"));
    // A compacted history that is not a prefix of the transcript is replaced
    // by the transcript (the newer truth for this turn).
    let mut compacted = vec![ChatMessage::system("summary")];
    let mut second = vec![ChatMessage::user("continue please")];
    second.push(ChatMessage::assistant("done"));
    tui::merge_failed_transcript(&mut compacted, second);
    assert_eq!(compacted.len(), 2);
    assert_eq!(compacted[1].content, "done");
}

#[test]
fn the_chosen_profile_is_remembered_for_the_next_start() {
    let _guard = config_lock();
    let dir = isolated_config_dir("active");
    parity::add_profile_in(
        &dir,
        "work",
        "https://example.invalid/v1",
        "secret-key",
        "model-x",
        None,
    )
    .expect("add");
    assert!(parity::persist_active_profile_in(&dir, "work").expect("persist"));
    let cfg_text = std::fs::read_to_string(dir.join("config.toml")).expect("config.toml");
    assert!(cfg_text.contains("active_profile"), "{cfg_text}");
    assert!(cfg_text.contains("work"), "{cfg_text}");
    let _ = std::fs::remove_dir_all(&dir);
}
