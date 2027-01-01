//! v3.0 R2-C: the CLI verbs that had no test, and the rule that keeps the
//! surface in step with the GUI.
//!
//! Two halves:
//!
//! 1. **Fallible** — the real binary, a bad input, a non-zero exit and a readable
//!    error. A verb that prints a friendly line and exits 0 on a missing
//!    session is worse than a missing verb: scripts believe it.
//! 2. **Parity** — every GUI `/api/*` route is either paired with a CLI verb or
//!    listed as GUI-only with a reason. A new route that is in neither list
//!    turns this test red, which is the only way the two surfaces stay in
//!    step without a human remembering to check.

use std::path::PathBuf;
use std::process::{Command, Output};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Run the real binary against a throwaway data root, so a test can never
/// touch the developer's conversations.
fn run(args: &[&str]) -> Output {
    // One throwaway root PER INVOCATION: these tests run in parallel and SQLite
    // takes a write lock, so a shared directory makes unrelated verbs fail with
    // "database is locked" — a test artefact that looks like a product bug.
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-cli-parity-{}-{}",
        std::process::id(),
        seq
    ));
    std::fs::create_dir_all(&dir).ok();
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", &dir)
        .env("CLOSE_CODE_HOME", &dir)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary must run")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn assert_fails(args: &[&str], needle: &str) {
    let o = run(args);
    let code = o.status.code().unwrap_or(-1);
    let err = format!("{}{}", stderr(&o), stdout(&o));
    assert_ne!(code, 0, "`close {}` must fail, it exited 0: {err}", args.join(" "));
    assert!(
        err.to_lowercase().contains(&needle.to_lowercase()),
        "`close {}` failed but the message does not mention {needle:?}: {err}",
        args.join(" ")
    );
}

#[test]
fn session_verbs_reject_an_id_that_does_not_exist() {
    for verb in ["show", "delete", "archive", "fork", "pin"] {
        assert_fails(&["session", verb, "no-such-session-id"], "no-such-session-id");
    }
}

#[test]
fn rename_rejects_an_unknown_session_instead_of_pretending() {
    assert_fails(&["session", "rename", "no-such-session-id", "new title"], "no-such-session-id");
}

#[test]
fn files_cat_rejects_a_missing_file() {
    assert_fails(&["files", "cat", "/definitely/not/here.txt"], "not/here");
}

#[test]
fn undo_rejects_an_unknown_task() {
    // Reach undo_apply itself: there is no "apply" subcommand, and asking clap
    // with ["undo", "apply", ...] only tested that clap rejects an extra
    // positional argument (the unknown task id was never tried at all).
    let o = run(&["undo", "no-such-task-id"]);
    let code = o.status.code().unwrap_or(-1);
    let err = format!("{}{}", stderr(&o), stdout(&o));
    assert_ne!(code, 0, "close undo <unknown> must fail: {err}");
    assert!(
        err.contains("undo failed"),
        "the failure must come from the undo path, not the parser: {err}"
    );
    assert!(
        err.contains("no-such-task-id"),
        "the undo failure must name the task it could not undo: {err}"
    );
    assert!(
        !err.contains("unexpected argument"),
        "clap rejected the command instead of undo running: {err}"
    );
}

/// The verbs that shipped without a test. Each is exercised for real: either it
/// succeeds and prints something, or it fails with a readable error — never a
/// silent zero.
#[test]
fn the_previously_untested_verbs_either_answer_or_explain() {
    let cases: Vec<Vec<&str>> = vec![
        vec!["jobs"],
        vec!["changes"],
        vec!["files", "ls"],
        vec!["tools"],
        vec!["models", "list"],
        vec!["allowlist"],
        vec!["plan"],
        vec!["usage"],
        vec!["tasks"],
        vec!["settings", "show"],
    ];
    for args in cases {
        let o = run(&args);
        let out = format!("{}{}", stdout(&o), stderr(&o));
        let code = o.status.code().unwrap_or(-1);
        // Success must print something; failure must say why. Silence is the
        // one outcome a CLI verb may not produce.
        assert!(
            !out.trim().is_empty(),
            "`close {}` printed nothing (exit {code})",
            args.join(" ")
        );
        if code != 0 {
            assert!(
                out.to_lowercase().contains("error")
                    || out.to_lowercase().contains("fail")
                    || out.contains("\u{4e0d}\u{518d}")
                    || out.contains("\u{6ca1}\u{6709}")
                    || out.to_lowercase().contains("cannot")
                    || out.to_lowercase().contains("unknown"),
                "`close {}` failed with an unreadable message: {out}",
                args.join(" ")
            );
        }
    }
}

/// GUI route -> the CLI verb that covers the same capability.
const PAIRS: &[(&str, &str)] = &[
    // v5.3.1: the GUI dictionary endpoints share the same store and schema as
    // the `close lang` family (and the TUI /language command).
    ("/api/i18n/status", "lang"),
    ("/api/i18n/bootstrap", "lang"),
    ("/api/i18n/export", "lang"),
    ("/api/i18n/import", "lang"),
    ("/api/i18n/activate", "lang"),
    ("/api/i18n/reset", "lang"),
    ("/api/sessions", "session"),
    ("/api/session", "session"),
    ("/api/history", "session"),
    ("/api/jobs", "jobs"),
    ("/api/changes", "changes"),
    ("/api/plan", "plan"),
    ("/api/allowlist", "allowlist"),
    // v4.2.0: the command-prefix allow/deny table is its own CLI verb family.
    ("/api/permission/rules", "permission"),
    // v4.2.0: every Settings-panel pane that used to be GUI-only.
    ("/api/image", "image"),
    ("/api/image/test", "image"),
    ("/api/vendors", "vendor"),
    ("/api/net/egress", "net"),
    ("/api/update/status", "update"),
    // v3.2: sandbox status, permission presets/approval, project trust.
    ("/api/sandbox/status", "sandbox"),
    ("/api/permissions", "permission"),
    ("/api/project/trust", "trust"),
    ("/api/tools", "tools"),
    ("/api/models", "models"),
    ("/api/model", "models"),
    ("/api/profiles", "models"),
    ("/api/profile/active", "models"),
    // v3.2: service tree + layered profile HMR on both front ends.
    ("/api/services", "services"),
    ("/api/profile/reload", "profile"),
    ("/api/reasoning", "models"),
    ("/api/usage", "usage"),
    ("/api/files", "files"),
    ("/api/items", "item"),
    ("/api/chat", "ask"),
    ("/api/settings", "settings"),
    ("/api/undo", "undo"),
    ("/api/advisor", "advisor"),
    ("/api/close", "close"),
    // v5.3.1: the session's user-visible git worktree - `close worktree`,
    // `close ask --worktree` and `close session new --worktree`.
    ("/api/worktree", "worktree"),
    // v5.1.0: Atelier mission view — `close mission list/show/read/events/promotions`.
    ("/api/atelier/missions", "mission"),
    ("/api/atelier/mission", "mission"),
    ("/api/update", "update"),
    // v3.1.2 automation: every family has a CLI verb with the same durable store.
    ("/api/schedule", "schedule"),
    ("/api/goal", "goal"),
    ("/api/team", "team"),
    ("/api/workflows", "workflow"),
    ("/api/webhooks", "webhook"),
    // v4.0.0: long-term memory store — one CLI verb family for both routes.
    ("/api/memory", "memory"),
    ("/api/memory/delete", "memory"),
    // v4.1.0: installed skills + routing metadata — `close skill list`/`show`/`match`.
    ("/api/skills", "skill"),
];

/// GUI routes that have no CLI verb ON PURPOSE, with the reason. Adding a route
/// here is a decision; leaving a new route out of both lists fails the test.
const GUI_ONLY: &[(&str, &str)] = &[
    ("/api/events", "the browser's event stream; the CLI is not a GUI"),
    ("/api/state", "runtime snapshot for the window chrome"),
    ("/api/asset", "serves a file to the webview"),
    ("/api/approve", "answers an in-flight approval from the webview"),
    ("/api/ask", "answers an in-flight ask_user question"),
    ("/api/cancel", "stops the turn the window is watching"),
    ("/api/client-log", "page-side failures, by definition browser-only"),
    ("/api/deliverables", "the window's per-conversation index; `changes` covers the data"),
    ("/api/subagents", "live worker list for the rail"),
    ("/api/hardware", "shown in the window's settings"),
    ("/api/platform", "capabilities for the webview"),
    ("/api/web/info", "web-mode facts for the standalone browser shell (served by close web)"),
    (
        "/api/compact",
        "manual fold + checkpoint of the active conversation from the command palette; \
         CLI turns compact automatically through the same engine, so there is no separate verb",
    ),
    ("/api/folders", "sidebar grouping is a window feature; the CLI lists flat"),
    ("/api/cli/open", "opens a terminal window"),
    ("/api/hanging/kill", "kills a process the window is showing"),
    ("/api/sound", "UI sound asset"),
    ("/api/task/estimate", "the difficulty chip"),
    ("/api/tokenizer", "token counting for the window's counter"),
    ("/api/upload", "drag-and-drop upload from the webview"),
    ("/api/session/active", "which conversation the window is showing"),
    ("/api/session/truncate", "rewinds the window's transcript"),
    (
        "/api/workbench",
        "the window's tab layout (which panels are open, their URLs and scroll); \
         a terminal has no tabs, so there is nothing for a CLI verb to act on",
    ),
    // v3.0 R8-F1/F2: the two panes the workbench gained. Both are window state,
    // not data a command line can show or change — the same reason the tab
    // layout above is here.
    (
        "/api/canvas",
        "the canvas's placed cards (which files are on the grid and where); \
         a terminal has no canvas, so there is nothing for a CLI verb to act on",
    ),
    (
        "/api/sidechat",
        "the side pane's own conversation state (which session is docked there); \
         the CLI runs one conversation at a time, so it has nothing to restore",
    ),
    // v3.1.2 follow-up: the three routes G04's first-run wizard added. They are
    // steps of a GUI dialog (probe local runtimes, test an unsaved connection,
    // pick a folder); provider settings live in config.toml / `close models`.
    ("/api/setup/local", "first-run wizard probe; provider settings are shared with `close models`"),
    ("/api/setup/test", "first-run wizard connection test; it stores nothing"),
    ("/api/setup/folders", "folder picker for the GUI wizard's workspace field"),
    // v3.0.6: found red while working on the interrupt/shell-edit scenarios —
    // the route existed with no CLI answer and no stated reason. It serves the
    // before-half of a diff the window draws. The terminal reaches the same
    // bytes without a verb: `close changes --json` prints `backup_path` (the file
    // holding the pre-image), `backup_status` and `undoable` per entry
    // (`changes_json_rows` in close-cli/src/parity.rs), and `close undo <task>`
    // restores from that same file (`journal::apply_undo`). A route is window-
    // only here because its DATA is already on the CLI surface, not because the
    // terminal cannot see it.
    (
        "/api/preimage",
        "`close changes --json` already prints the pre-image file per entry \
         (backup_path, with backup_status and undoable) and `close undo <task>` \
         restores from it, so a second verb would only re-read the same bytes",
    ),
    // v5.3.1: sub-agent handles live in the RUNNING process's memory. A GUI
    // route can reach this process's children; a separate `close` CLI process
    // has its own empty registry, so a CLI verb would only ever answer "no
    // child". The terminal's equivalent entry is the SAME four model tools
    // (list_agents / send_message / wait_agent / interrupt_agent), which run
    // inside whichever process the agent (CLI, TUI or GUI) is in.
    (
        "/api/agents",
        "process-local sub-agent handles: the same four tools (list_agents, \
         send_message, wait_agent, interrupt_agent) are on the CLI and TUI \
         model surface in the process that owns the children",
    ),
];

fn routes_in_server() -> Vec<String> {
    let mut src = std::fs::read_to_string(repo().join("close-gui/src/server.rs")).expect("server.rs");
    let dir = repo().join("close-gui/src/server");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .expect("server module dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("rs"))
        .collect();
    files.sort();
    for f in files {
        src.push_str(&std::fs::read_to_string(&f).expect("server module file"));
    }
    let mut out = Vec::new();
    let mut rest = src.as_str();
    // `.route(` may be followed by a newline before the path (the long chain is
    // wrapped), so scan the marker and then skip whitespace to the quote.
    while let Some(at) = rest.find(".route(") {
        rest = &rest[at + ".route(".len()..];
        let trimmed = rest.trim_start();
        if let Some(after) = trimmed.strip_prefix('"') {
            if let Some(end) = after.find('"') {
                let path = &after[..end];
                if path.starts_with("/api/") {
                    out.push(path.to_string());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Every GUI route must be represented on BOTH sides of the table.
#[test]
fn every_gui_route_has_a_cli_answer_or_a_stated_reason() {
    let routes = routes_in_server();
    assert!(routes.len() > 20, "the route scan found almost nothing: {routes:?}");
    let mut missing = Vec::new();
    for r in &routes {
        // A route with a sub-path (`/api/sessions/{id}`) is covered by its
        // family, which is how `session show/delete/...` map.
        let family = r.trim_end_matches(|c: char| c == '{' || c.is_ascii_alphabetic() || c == '}' || c == '_' || c == '/' && false);
        let covered = PAIRS
            .iter()
            .chain(GUI_ONLY.iter())
            .any(|(p, _)| r == p || r.starts_with(&format!("{p}/")));
        if !covered {
            missing.push(r.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "these GUI routes have neither a CLI verb nor a stated reason: {missing:?}"
    );
}

/// And every pair points at something that really exists on both sides.
#[test]
fn every_pair_exists_on_both_sides() {
    let routes = routes_in_server();
    let main_rs = std::fs::read_to_string(repo().join("close-cli/src/main.rs")).expect("main.rs");
    for (route, verb) in PAIRS {
        assert!(
            routes.iter().any(|r| r == route || r.starts_with(&format!("{route}/"))),
            "{route} is in the table but not in the GUI router"
        );
        assert!(
            main_rs.contains(&format!("name = \"{verb}\"")),
            "{verb} is in the table but not in the CLI command enum"
        );
    }
}

/// v3.0.3 F1: `close settings set max_turn_secs 0` then `show` must read 0, and
/// the bad values must be REFUSED with a sentence — never clamped.
/// v5.3.1: the old 24-hour cap is gone; values above it are accepted as written.
#[test]
fn max_turn_secs_round_trips_and_refuses_bad_values() {
    let dir = std::env::temp_dir().join(format!("close-cli-turn-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok();
    let run_in = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_close"))
            .args(args)
            .env("CLOSE_CODE_DATA_DIR", &dir)
            .env("CLOSE_CODE_HOME", &dir)
            .env("NO_COLOR", "1")
            .output()
            .expect("the close binary must run")
    };
    let show = || {
        let o = run_in(&["settings", "show", "--json"]);
        assert!(o.status.success(), "settings show failed: {}", stderr(&o));
        serde_json::from_str::<serde_json::Value>(&stdout(&o)).expect("settings show --json")
    };

    let set = run_in(&["settings", "set", "max_turn_secs", "0"]);
    assert!(set.status.success(), "set 0 failed: {}", stderr(&set));
    assert_eq!(
        show()["max-turn-secs"].as_str(),
        Some("0s"),
        "show must read back 0 (0 = no limit)"
    );

    let set = run_in(&["settings", "set", "max_turn_secs", "3600"]);
    assert!(set.status.success(), "set 3600 failed: {}", stderr(&set));
    assert_eq!(show()["max-turn-secs"].as_str(), Some("3600s"));

    // v5.3.1: no upper bound - values above the old 24-hour cap are accepted
    // and round-trip exactly as written.
    for secs in ["86401", "604800", "31536000"] {
        let set = run_in(&["settings", "set", "max_turn_secs", secs]);
        assert!(set.status.success(), "set {secs} failed: {}", stderr(&set));
        assert_eq!(show()["max-turn-secs"].as_str(), Some(format!("{secs}s").as_str()));
    }

    // Back to a finite ceiling for the refusal cases.
    let set = run_in(&["settings", "set", "max_turn_secs", "3600"]);
    assert!(set.status.success(), "set 3600 failed: {}", stderr(&set));

    // Each refusal names the rule and leaves the stored value alone.
    for (bad, needle) in [
        ("-5", "negative"),
        ("abc", "whole number"),
    ] {
        // A leading "-5" is read as a flag by clap, which refuses it too; the
        // "--" form is what reaches the value parser, so that is the case that
        // proves OUR sentence is the one a user sees.
        let o = run_in(&["settings", "set", "--", "max_turn_secs", bad]);
        assert!(!o.status.success(), "set {bad} must fail");
        let err = format!("{}{}", stderr(&o), stdout(&o));
        assert!(
            err.to_lowercase().contains(needle),
            "the error for {bad} must mention {needle:?}: {err}"
        );
        assert_eq!(
            show()["max-turn-secs"].as_str(),
            Some("3600s"),
            "a refused value must not be stored (no silent clamp to the cap)"
        );
    }
}

/// v3.0.5 (B-14): the task-list FAB switch is on the CLI too, and it round
/// trips. The GUI writes the same key, so a script and the settings pane can
/// never disagree about it.
#[test]
fn the_todo_fab_switch_round_trips_through_settings() {
    let dir = std::env::temp_dir().join(format!("close-cli-todo-fab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok();
    let run_in = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_close"))
            .args(args)
            .env("CLOSE_CODE_DATA_DIR", &dir)
            .env("CLOSE_CODE_HOME", &dir)
            .env("NO_COLOR", "1")
            .output()
            .expect("the close binary must run")
    };
    let show = || {
        let o = run_in(&["settings", "show", "--json"]);
        assert!(o.status.success(), "settings show failed: {}", stderr(&o));
        serde_json::from_str::<serde_json::Value>(&stdout(&o)).expect("settings show --json")
    };

    // Out of the box: ON (the FAB is resident).
    assert_eq!(
        show()["todo-fab"].as_str(),
        Some("on"),
        "a fresh install must report the task-list button as on"
    );

    let set = run_in(&["settings", "set", "todo-fab", "off"]);
    assert!(set.status.success(), "set off failed: {}", stderr(&set));
    assert_eq!(show()["todo-fab"].as_str(), Some("off"));

    let set = run_in(&["settings", "set", "todo-fab", "on"]);
    assert!(set.status.success(), "set on failed: {}", stderr(&set));
    assert_eq!(show()["todo-fab"].as_str(), Some("on"));

    // A word that is neither on nor off is refused, and the stored value stays.
    let o = run_in(&["settings", "set", "todo-fab", "maybe"]);
    assert!(!o.status.success(), "an unknown value must fail");
    let err = format!("{}{}", stderr(&o), stdout(&o));
    assert!(
        err.to_lowercase().contains("todo-fab"),
        "the refusal must name the key: {err}"
    );
    assert_eq!(
        show()["todo-fab"].as_str(),
        Some("on"),
        "a refused value must not be stored"
    );
}

