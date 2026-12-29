//! v3.1.1 (G07) red/green probe — only APIs that exist on the old tree.
//!
//! Dropping this file onto main (492a863, 3.1.0) must COMPILE and FAIL: the old
//! `close tools` lacks bg_*/recall, the old TUI treats /history ./search etc as
//! unknown commands, and the old help overlay lists keys only. On the fixed
//! branch the same assertions pass.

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

use std::path::PathBuf;
use std::process::Command;

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use crate::tui::app::App;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-g07-probe-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn new_app() -> App {
    let (to_agent, _sent) = std::sync::mpsc::channel();
    let (_events, from_agent) = std::sync::mpsc::channel();
    App::new(to_agent, from_agent, crate::style::Style::detect())
}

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

#[test]
fn probe_close_tools_lists_bg_and_recall() {
    let dir = unique_dir("tools");
    let home = dir.join("home");
    let data = dir.join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_close"))
        .arg("tools")
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .output()
        .expect("run close tools");
    assert!(out.status.success(), "close tools failed");
    let stdout = String::from_utf8_lossy(&out.stdout);
    for wanted in ["bg_start", "bg_read", "bg_append", "bg_stop", "bg_list", "recall"] {
        assert!(
            stdout.contains(wanted),
            "close tools output is missing {wanted}:\n{stdout}"
        );
    }
}

#[test]
fn probe_tui_expanded_commands_are_not_unknown() {
    let commands = [
        "/provider",
        "/plan",
        "/history",
        "/search foo",
        "/compact",
        "/changes",
        "/jobs list",
        "/export md",
        "/workspace",
        "/mcp",
        "/allowlist",
        "/usage",
        "/doctor",
    ];
    for cmd in commands {
        let mut app = new_app();
        assert!(app.handle_command(cmd));
        assert!(
            !app.status.contains("Unknown command"),
            "{cmd} is still unknown: {}",
            app.status
        );
        assert!(
            !app.status.contains("has no handler"),
            "{cmd} has no handler: {}",
            app.status
        );
    }
}

#[test]
fn probe_unknown_command_suggests_nearest_command() {
    let mut app = new_app();
    assert!(app.handle_command("/histroy"));
    assert!(
        app.status.contains("Did you mean /history?"),
        "no suggestion for a typo: {}",
        app.status
    );
}

#[test]
fn probe_help_overlay_lists_slash_commands() {
    let mut app = new_app();
    assert!(app.handle_command("/help"));
    let all = frame_of(&mut app, 100, 72).join("\n");
    // v5.0.0: the CLI/TUI is English only, so the section heading is "Commands".
    assert!(all.contains("Commands"), "help has no Commands section:\n{all}");
    assert!(all.contains("/compact"), "help does not list /compact:\n{all}");
    // Scroll with the real key path (the old App has no help_scroll field).
    for _ in 0..120 {
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        ));
    }
    let tail = frame_of(&mut app, 100, 40).join("\n");
    assert!(tail.contains("/doctor"), "help does not list /doctor:\n{tail}");
}
