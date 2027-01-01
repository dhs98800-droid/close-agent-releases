//! v3.1.1 (G07) — the TUI slash-command surface.
//!
//! These tests compile the same source modules the binary compiles (the
//! `#[path]` pattern `tui_scenarios` uses) and drive `App::handle_command`
//! against real SQLite stores, real journal/config data and the real renderer.
//! They cover: registry/completion/help/unknown hints, and every expanded
//! command's real backend.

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
use std::sync::mpsc::{channel, Receiver};

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use crate::tui::app::{App, Mode};
use crate::tui::commands;
use crate::tui::store::Store;
use crate::tui::UserInput;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-g07-tui-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn new_app() -> (App, Receiver<UserInput>) {
    let (to_agent, sent) = channel();
    let (_events, from_agent) = channel();
    (App::new(to_agent, from_agent, crate::style::Style::detect()), sent)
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

fn last_system_text(a: &App) -> String {
    a.messages
        .iter()
        .rev()
        .find(|m| m.role == crate::tui::app::MessageRole::System)
        .map(|m| m.content.clone())
        .unwrap_or_default()
}

fn app_with_store(tag: &str) -> (App, Receiver<UserInput>, tempfile::TempDir, PathBuf, String) {
    let dir = unique_dir(tag);
    let path = dir.join("sessions.db");
    let store = Store::open_at(&path).expect("store");
    let id = store.create("Test conversation").expect("create");
    let (mut app, sent) = new_app();
    app.attach_store(store);
    app.session_id = Some(id.clone());
    app.session_title = "Test conversation".to_string();
    (app, sent, tempfile::tempdir().unwrap(), path, id)
}

#[test]
fn command_registry_is_well_formed_and_has_the_expanded_set() {
    let mut names = std::collections::BTreeSet::new();
    for c in commands::COMMANDS {
        assert!(
            names.insert(c.name.to_string()),
            "duplicate slash command name: /{}",
            c.name
        );
        assert!(
            c.name.chars().all(|ch| ch.is_ascii_lowercase() || ch == '-'),
            "command name must be lowercase ascii: {}",
            c.name
        );
        assert!(
            c.usage.starts_with('/'),
            "usage must start with '/': {}",
            c.usage
        );
        assert!(!c.summary.trim().is_empty(), "/{} has no summary", c.name);
        for a in c.aliases {
            assert!(
                !names.contains(*a),
                "alias '{a}' collides with another command"
            );
        }
    }
    for wanted in [
        "help", "new", "clear", "sessions", "load", "save", "rename", "delete", "model",
        "provider", "settings", "think", "effort", "plan", "history", "search", "compact",
        "tools", "changes", "jobs", "undo", "redo", "export", "workspace", "mcp", "allowlist",
        "usage", "doctor", "quit",
    ] {
        assert!(
            names.contains(wanted),
            "expected command /{wanted} is not registered"
        );
    }
    assert_eq!(commands::find("/quit").map(|c| c.name), Some("quit"));
    assert_eq!(commands::find("q").map(|c| c.name), Some("quit"));
    assert_eq!(commands::find("resume").map(|c| c.name), Some("load"));
    assert!(commands::find("not-a-command").is_none());
}

#[test]
fn completion_and_unknown_command_suggestions_work() {
    let hits: Vec<&str> = commands::suggestions("/co").iter().map(|c| c.name).collect();
    assert!(hits.contains(&"compact"), "suggestions /co = {hits:?}");
    assert!(
        commands::suggestions("/load 1").is_empty(),
        "arguments must not be treated as a command prefix"
    );
    assert_eq!(
        commands::next_completion("/he").as_deref(),
        Some("/help")
    );
    assert_eq!(commands::next_completion("/ch").as_deref(), Some("/changes"));
    assert_eq!(commands::next_completion("/cl").as_deref(), Some("/clear"));
    assert_eq!(commands::next_completion("/co").as_deref(), Some("/compact"));
    assert_eq!(commands::next_completion("/compact"), None);
    assert_eq!(commands::next_completion("/qu").as_deref(), Some("/quit"));

    let (mut app, _sent) = new_app();
    assert!(app.handle_command("/histroy"));
    assert!(
        app.status.contains("Unknown command: /histroy"),
        "{}",
        app.status
    );
    assert!(
        app.status.contains("Did you mean /history?"),
        "unknown command must suggest the nearest real one: {}",
        app.status
    );
    assert!(app.handle_command("/zzzz"));
    assert!(app.status.contains("Type /help"), "{}", app.status);
}

#[test]
fn help_overlay_lists_commands_and_scrolls_to_the_last_one() {
    let (mut app, _sent) = new_app();
    assert!(app.handle_command("/help"));
    assert_eq!(app.mode, Mode::Help);
    let all = frame_of(&mut app, 100, 84).join("\n");
    assert!(all.contains("Keys"), "{all}");
    assert!(all.contains("Commands"), "{all}");
    assert!(all.contains("/compact"), "{all}");
    assert!(all.contains("/changes"), "{all}");

    // End scroll reaches the last commands + footer hint.
    app.help_scroll = usize::MAX / 2;
    let tail = frame_of(&mut app, 100, 24).join("\n");
    // v5.3.1: the command table grew (/panels, /models, /copy, /archive,
    // /cruise), so the last screen now ends on the queue and Cruise entries.
    assert!(tail.contains("/followup"), "tail: {tail}");
    assert!(tail.contains("/cruise"), "tail: {tail}");
    assert!(tail.contains("/quit"), "tail: {tail}");
    assert!(tail.contains("j k scroll"), "tail: {tail}");

    // /help <command> explains one entry.
    assert!(app.handle_command("/help compact"));
    assert_eq!(app.status, "help: /compact");
    assert!(last_system_text(&app).contains("/compact — Compress older context"));
    assert!(app.handle_command("/help nope"));
    assert!(app.status.contains("No such command: nope"), "{}", app.status);
}

#[test]
fn every_registered_command_has_a_handler() {
    for c in commands::COMMANDS {
        let (mut app, _sent) = new_app();
        let keep_open = app.handle_command(&format!("/{}", c.name));
        assert_eq!(
            keep_open,
            c.name != "quit",
            "/{} return value changed unexpectedly",
            c.name
        );
        assert!(
            !app.status.contains("Unknown command"),
            "/{} was not recognised: {}",
            c.name,
            app.status
        );
        assert!(
            !app.status.contains("has no handler"),
            "/{} is in the registry but has no handler",
            c.name
        );
    }
}

#[test]
fn history_reads_the_store_and_validates_its_argument() {
    let (mut app, _sent, _td, _path, _id) = app_with_store("history");
    let id = app.session_id.clone().unwrap();
    {
        let store = app.store.as_ref().unwrap();
        store.append(&id, "user", "first memory in the thread").unwrap();
        store.append(&id, "assistant", "second answer in the thread").unwrap();
    }
    assert!(app.handle_command("/history 1"));
    assert_eq!(app.status, "history: 2 message(s)");
    let note = last_system_text(&app);
    assert!(note.contains("second answer in the thread"), "{note}");
    assert!(!note.contains("first memory in the thread"), "{note}");

    assert!(app.handle_command("/history 0"));
    assert!(app.status.contains("usage: /history"), "{}", app.status);
    assert!(app.handle_command("/history abc"));
    assert!(app.status.contains("usage: /history"), "{}", app.status);

    let (mut no_store, _sent) = new_app();
    assert!(no_store.handle_command("/history"));
    assert!(
        no_store.status.contains("No conversation yet"),
        "{}",
        no_store.status
    );
}

#[test]
fn search_finds_titles_and_fts_messages() {
    let (mut app, _sent, _td, _path, _id) = app_with_store("search");
    let id = app.session_id.clone().unwrap();
    {
        let store = app.store.as_ref().unwrap();
        store.append(&id, "user", "the purple zebra escaped from the parser").unwrap();
    }
    assert!(app.handle_command("/search zebra"));
    assert!(app.status.contains("message(s)"), "{}", app.status);
    assert!(
        last_system_text(&app).contains("purple zebra"),
        "{}",
        last_system_text(&app)
    );

    assert!(app.handle_command("/search Test"));
    assert!(
        last_system_text(&app).contains("Test conversation"),
        "{}",
        last_system_text(&app)
    );

    assert!(app.handle_command("/search nothingmatcheshere"));
    assert!(last_system_text(&app).contains("no matches"));
    assert!(app.handle_command("/search"));
    assert_eq!(app.status, "usage: /search <query>");
}

#[test]
fn plan_shows_the_stored_plan_and_switches_mode() {
    let (mut app, sent, _td, _path, id) = app_with_store("plan");
    {
        let store = app.store.as_ref().unwrap();
        store.save_plan(&id, "1. do the thing\n2. verify the thing").unwrap();
    }
    assert!(app.handle_command("/plan"));
    assert!(app.status.contains("plan mode: build"), "{}", app.status);
    let note = last_system_text(&app);
    assert!(note.contains("do the thing"), "{note}");
    assert!(last_system_text(&app).contains("verify the thing"));

    assert!(app.handle_command("/plan on"));
    assert!(app.plan_mode);
    assert!(matches!(sent.try_recv().unwrap(), UserInput::Plan(true)));
    assert!(app.status.contains("Plan mode"), "{}", app.status);

    assert!(app.handle_command("/plan off"));
    assert!(!app.plan_mode);
    assert!(matches!(sent.try_recv().unwrap(), UserInput::Plan(false)));

    assert!(app.handle_command("/plan maybe"));
    assert!(app.status.contains("usage: /plan"), "{}", app.status);
}

#[test]
fn changes_reports_the_journal_or_an_honest_empty_state() {
    let (mut app, _sent) = new_app();
    assert!(app.handle_command("/changes"));
    assert!(app.status.starts_with("changes:"), "{}", app.status);
    let note = last_system_text(&app);
    assert!(
        note.contains("Changes") || note.contains("No file changes recorded"),
        "{note}"
    );
    assert!(app.handle_command("/changes nope"));
    assert!(app.status.contains("usage: /changes"), "{}", app.status);
}

#[test]
fn jobs_lists_shows_stops_and_rejects_unknown_ids() {
    let (mut app, sent, _td, path, id) = app_with_store("jobs");
    let log_path = unique_dir("jobs-log").join("job.log");
    std::fs::write(&log_path, "hello from the background job\n").unwrap();
    {
        let db = close_gui::db::Db::open_at(&path).unwrap();
        let insert = close_gui::db::BgJobInsert {
            id: "bg-11111111-2222-3333-4444-555555555555".to_string(),
            session_id: id.clone(),
            task_id: Some("bgjob:1".into()),
            parent_job_id: None,
            depth: 0,
            kind: "proc".into(),
            tool: Some("run_shell".into()),
            args_json: Some("{}".into()),
            prompt: None,
            started_at: "2026-01-01T00:00:00Z".into(),
            deadline_at: None,
            on_finish: "silent".into(),
            on_deadline: "kill".into(),
            wake_prompt: None,
            output_path: Some(log_path.to_string_lossy().to_string()),
            read_only: false,
            cwd: None,
        };
        db.bg_insert_job(&insert, None).expect("insert job");
    }

    assert!(app.handle_command("/jobs"));
    assert_eq!(app.status, "jobs: 1");
    let note = last_system_text(&app);
    assert!(note.contains("bg-11111111"), "{note}");
    assert!(note.contains("run_shell"), "{note}");

    assert!(app.handle_command("/jobs show bg-11111111"));
    let shown = last_system_text(&app);
    assert!(shown.contains("hello from the background job"), "{shown}");
    assert!(shown.contains("proc/run_shell"), "{shown}");

    assert!(app.handle_command("/jobs stop bg-11111111"));
    assert!(app.status.contains("Stopping background job"), "{}", app.status);
    match sent.try_recv().unwrap() {
        UserInput::StopJob(job) => assert_eq!(job, "bg-11111111-2222-3333-4444-555555555555"),
        other => panic!("expected StopJob, got {other:?}"),
    }

    assert!(app.handle_command("/jobs show no-such-job"));
    assert!(app.status.contains("No background job matches"), "{}", app.status);
    assert!(app.handle_command("/jobs bogus-subcommand"));
    assert!(app.status.contains("usage: /jobs"), "{}", app.status);
}

#[test]
fn export_writes_a_real_file_in_json_and_markdown() {
    let (mut app, _sent, _td, _path, id) = app_with_store("export");
    {
        let store = app.store.as_ref().unwrap();
        store.append(&id, "user", "export me please").unwrap();
    }
    let out_dir = unique_dir("export-out");
    let md = out_dir.join("session.md");
    assert!(app.handle_command(&format!("/export md {}", md.display())));
    assert!(app.status.starts_with("exported to"), "{}", app.status);
    let text = std::fs::read_to_string(&md).expect("markdown export written");
    assert!(text.contains("Test conversation"), "{text}");
    assert!(text.contains("export me please"), "{text}");

    let json_path = out_dir.join("session.json");
    assert!(app.handle_command(&format!("/export json {}", json_path.display())));
    let parsed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json_path).expect("json written"))
            .expect("valid json");
    assert_eq!(parsed["session"]["title"], "Test conversation");

    assert!(app.handle_command("/export xml"));
    assert!(app.status.contains("usage: /export"), "{}", app.status);

    let (mut no_session, _sent) = new_app();
    assert!(no_session.handle_command("/export md"));
    assert!(
        no_session.status.contains("No conversation to export yet"),
        "{}",
        no_session.status
    );
}

#[test]
fn workspace_mcp_allowlist_usage_and_doctor_read_real_backends() {
    let (mut app, _sent, _td, _path, _id) = app_with_store("diag");
    for (cmd, header) in [
        ("/workspace", "Workspace"),
        ("/mcp", "MCP"),
        ("/allowlist", "Allowlist"),
        ("/usage", "Usage"),
        ("/doctor", "Doctor"),
    ] {
        assert!(app.handle_command(cmd));
        let note = last_system_text(&app);
        assert!(note.contains(header), "{cmd} note did not mention {header}: {note}");
    }
    assert!(app.status.starts_with("Doctor:"), "{}", app.status);
    let doctor = last_system_text(&app);
    assert!(doctor.contains("[ok] sandbox:"), "{doctor}");
    assert!(doctor.contains("[ok] database:"), "{doctor}");
    assert!(doctor.contains("[ok] tools:"), "{doctor}");
}

#[test]
fn tools_and_compact_route_to_the_worker() {
    let (mut app, sent) = new_app();
    assert!(app.handle_command("/tools"));
    assert!(app.status.contains("Listing"), "{}", app.status);
    assert!(matches!(sent.try_recv().unwrap(), UserInput::Tools(None)));

    assert!(app.handle_command("/tools bg_start"));
    assert!(app.status.contains("bg_start"), "{}", app.status);
    match sent.try_recv().unwrap() {
        UserInput::Tools(Some(name)) => assert_eq!(name, "bg_start"),
        other => panic!("expected Tools(Some), got {other:?}"),
    }

    assert!(app.handle_command("/compact"));
    assert!(app.status.contains("Nothing to compact yet"), "{}", app.status);
    app.session_id = Some("s-compact".into());
    assert!(app.handle_command("/compact"));
    assert!(matches!(sent.try_recv().unwrap(), UserInput::Compact));
}

#[test]
fn opening_and_creating_conversations_sync_the_worker_session() {
    let (mut app, sent, _td, _path, id) = app_with_store("sync");
    app.open_session(&id);
    let mut got = Vec::new();
    while let Ok(msg) = sent.try_recv() {
        got.push(msg);
    }
    assert!(
        got.iter().any(|m| matches!(m, UserInput::Session(s) if s == &id)),
        "open_session must tell the worker which conversation this is: {got:?}"
    );
    assert!(
        got.iter().any(|m| matches!(m, UserInput::Resume(_))),
        "open_session must still resume history: {got:?}"
    );

    app.new_session();
    let mut got = Vec::new();
    while let Ok(msg) = sent.try_recv() {
        got.push(msg);
    }
    assert!(got
        .iter()
        .any(|m| matches!(m, UserInput::Session(s) if s.is_empty())));
    assert!(got.iter().any(|m| matches!(m, UserInput::Resume(_))));
}

#[test]
fn typing_a_slash_command_shows_a_footer_completion_hint() {
    let (mut app, _sent) = new_app();
    app.mode = Mode::Insert;
    app.input = "/co".to_string();
    let f = frame_of(&mut app, 100, 24).join("\n");
    assert!(f.contains("Tab completes:"), "{f}");
    assert!(f.contains("/compact"), "{f}");
}
