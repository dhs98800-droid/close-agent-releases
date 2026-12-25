//! v4.3.0 CLI regressions: run-surface tool gating and Close unified pause.
//!
//! * `close tools` (the real binary) hides GUI-only visualization / drawing /
//!   panel tools on the CLI surface; `[tools] cli_gui_tools = "show"` overrides
//!   the gate and brings them back.
//! * `close item stop-all <id>` is the terminal face of unified pause: with the
//!   app closed it settles every queued/running/needs_you row to stopped, writes
//!   one brief entry and recomputes the item status.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-v430-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_close(args: &[&str], dir: &Path) -> Output {
    let home = dir.join("home");
    let data = dir.join("data");
    std::fs::create_dir_all(&home).ok();
    std::fs::create_dir_all(&data).ok();
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_HOME", &home)
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary must run")
}

fn tool_names(stdout: &str) -> BTreeSet<String> {
    stdout
        .lines()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix("› ")
                .map(|rest| rest.trim().to_string())
        })
        .filter(|n| !n.is_empty())
        .collect()
}

#[test]
fn close_tools_hides_gui_only_visualization_tools_and_config_show_restores_them() {
    let dir = unique_dir("gate");
    let out = run_close(&["tools"], &dir);
    assert!(
        out.status.success(),
        "close tools failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = tool_names(&String::from_utf8_lossy(&out.stdout));
    assert!(!names.is_empty(), "close tools printed no tools");
    for hidden in ["present", "generate_image", "workspace_open", "workspace_act", "workspace_read"] {
        assert!(
            !names.contains(hidden),
            "CLI surface still advertises GUI-only tool {hidden}"
        );
    }
    for kept in ["read_file", "write_file", "apply_patch", "run_shell", "grep_files", "list_dir", "terminal_open", "ask_user"] {
        assert!(names.contains(kept), "CLI surface lost general tool {kept}");
    }
    // Config override wins: explicit show keeps GUI tools visible in the CLI.
    let home = dir.join("home");
    let mut cfg = close_core::config::Config::default();
    cfg.tools.cli_gui_tools = "show".to_string();
    cfg.save(&home.join("config.toml")).unwrap();
    let out = run_close(&["tools"], &dir);
    assert!(
        out.status.success(),
        "close tools (override show) failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = tool_names(&String::from_utf8_lossy(&out.stdout));
    for shown in ["present", "generate_image", "workspace_open", "workspace_act", "workspace_read"] {
        assert!(
            names.contains(shown),
            "override cli_gui_tools=show did not restore {shown}"
        );
    }
}

#[test]
fn close_item_stop_all_settles_every_dispatched_task_without_the_app() {
    let dir = unique_dir("stop-all");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let db_path = data.join("close.db");
    let item_id;
    {
        let db = close_gui::db::Db::open_at(&db_path).unwrap();
        let item = close_gui::items::create_item(&db, "stop all", "stop every task", "").unwrap();
        item_id = item.id.clone();
        for (i, sid) in ["sess-q", "sess-run", "sess-wait"].iter().enumerate() {
            close_gui::items::dispatch_task(&db, &item_id, sid, &format!("task {i}"), "prompt")
                .unwrap();
        }
        assert!(close_gui::items::mark_task_running(&db, "sess-run").unwrap());
        assert!(close_gui::items::mark_needs_you(&db, "sess-wait", "which file?").unwrap());
    }
    let out = run_close(&["item", "stop-all", &item_id], &dir);
    assert!(
        out.status.success(),
        "close item stop-all failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("3 task(s)"), "report missing count: {stdout}");
    {
        let db = close_gui::db::Db::open_at(&db_path).unwrap();
        let detail = close_gui::items::get_item(&db, &item_id).unwrap().expect("item");
        assert_eq!(detail.tasks.len(), 3);
        for t in &detail.tasks {
            assert_eq!(t.status, close_gui::items::TASK_STOPPED, "{} not stopped", t.session_id);
        }
        assert_eq!(detail.item.status, close_gui::items::ITEM_IN_PROGRESS);
        assert!(
            detail.item.brief.contains("All dispatched tasks stopped by the user (3)"),
            "brief: {}",
            detail.item.brief
        );
    }
}
