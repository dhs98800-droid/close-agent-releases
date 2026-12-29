//! v3.2 CLI surface: new tool families in `close tools`, the guard view,
//! the deliverables subcommand, and new-tool row text.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-v320-cli-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_close(args: &[&str], dir: &Path, extra_env: &[(&str, &str)]) -> Output {
    let home = dir.join("home");
    let data = dir.join("data");
    std::fs::create_dir_all(&home).ok();
    std::fs::create_dir_all(&data).ok();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    cmd.args(args)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_HOME", &home)
        .env("HOME", &home)
        .env("NO_COLOR", "1");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("close binary runs")
}

fn tool_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let t = line.trim_start();
            t.strip_prefix("› ").map(|rest| rest.trim().to_string())
        })
        .filter(|n| !n.is_empty())
        .collect()
}

#[test]
fn close_tools_lists_the_new_tool_families() {
    let dir = unique_dir("tools");
    let out = run_close(&["tools"], &dir, &[]);
    assert!(out.status.success(), "close tools failed: {:?}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let names = tool_names(&stdout);
    for want in [
        "terminal_open",
        "terminal_send",
        "terminal_read",
        "terminal_signal",
        "terminal_close",
        "terminal_list",
        "run_code",
        "document_read",
        "document_create",
        "document_convert",
        "document_render",
        "document_recalculate",
        "session_search",
        "session_event_search",
        "session_trace",
        "session_event_trace",
        "session_event_read",
        "list_session",
        "list_workspace",
        "job_list",
        "job_output",
        "job_kill",
    ] {
        assert!(names.iter().any(|n| n == want), "close tools missing {want}");
    }
    // Close's own tools stay registered and callable even when they are not on
    // the model-visible surface (self_evolve / calc / json_query / cargo_exec).
    let reg = close_cli::shared::listing_registry().expect("listing registry");
    let guard = reg.read();
    for own in ["self_evolve", "calc", "json_query", "cargo_exec"] {
        assert!(guard.has(own), "Close-unique tool {own} was dropped from the registry");
    }
    assert!(names.iter().any(|n| n == "read_file"));
    // v4.3.0: GUI-only visualization/drawing/panel tools are hidden on the CLI
    // surface; with [tools] cli_gui_tools = "show" the same families appear.
    for hidden in ["present", "generate_image", "workspace_open", "workspace_act", "workspace_read"] {
        assert!(!names.iter().any(|n| n == hidden), "CLI tools must hide {hidden}");
    }
    let mut cfg = close_core::config::Config::default();
    cfg.tools.cli_gui_tools = "show".to_string();
    cfg.save(&dir.join("home").join("config.toml")).unwrap();
    let out = run_close(&["tools"], &dir, &[]);
    assert!(out.status.success(), "close tools (show) failed: {:?}", String::from_utf8_lossy(&out.stderr));
    let shown = tool_names(&String::from_utf8_lossy(&out.stdout));
    for want in ["present", "generate_image", "workspace_open", "workspace_act", "workspace_read"] {
        assert!(shown.iter().any(|n| n == want), "cli_gui_tools=show must list {want}");
    }
}

#[test]
fn close_guard_prints_effective_rules_from_env() {
    let dir = unique_dir("guard");
    let out = run_close(
        &["tools", "--guard", "--json"],
        &dir,
        &[
            ("CLOSE_TOOL_ALLOW", "terminal_read;session_*"),
            ("CLOSE_TOOL_DENY", "job_kill"),
            ("CLOSE_TOOL_ASK", "present"),
            ("CLOSE_PERMISSION_DENY", "rm -rf"),
        ],
    );
    assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).expect("guard json");
    let allow = body["allow_tools"].as_array().unwrap();
    assert!(allow.iter().any(|v| v == "terminal_read"));
    assert!(allow.iter().any(|v| v == "session_*"));
    assert!(body["deny_tools"].as_array().unwrap().iter().any(|v| v == "job_kill"));
    assert!(body["ask_tools"].as_array().unwrap().iter().any(|v| v == "present"));
    assert!(body["deny_commands"].as_array().unwrap().iter().any(|v| v == "rm -rf"));
}

#[test]
fn close_deliverables_lists_presented_files() {
    let dir = unique_dir("deliverables");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let db = close_gui::db::Db::open_at(&data.join("close.db")).unwrap();
    db.create_session("sess-v320", "Work", "2026-01-01T00:00:00Z").unwrap();
    db.add_presented_deliverable(
        "sess-v320",
        2,
        "call-1",
        "/tmp/report.pdf",
        "Final report",
        4096,
        "2026-01-01T00:01:00Z",
    )
    .unwrap();
    let out = run_close(
        &["session", "deliverables", "--id", "sess-v320", "--json"],
        &dir,
        &[],
    );
    assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).expect("deliverables json");
    assert_eq!(body["session_id"], "sess-v320");
    assert_eq!(body["count"], 1);
    assert_eq!(body["presented"][0]["path"], "/tmp/report.pdf");
    assert_eq!(body["presented"][0]["description"], "Final report");
    assert_eq!(body["presented"][0]["bytes"], 4096);
}

#[test]
fn new_tool_rows_render_expected_sentences() {
    let present = close_cli::tool_row::tool_row_text(
        "present",
        r#"{"files":[{"path":"/a.pdf"},{"path":"/b.pdf"}]}"#,
        true,
        Some("Presented /a.pdf"),
    );
    assert_eq!(present, "Presented 2 file(s)");
    let conv = close_cli::tool_row::tool_row_text(
        "document_convert",
        r#"{"input":"/tmp/report.docx","format":"pdf"}"#,
        true,
        Some("Converted"),
    );
    assert_eq!(conv, "Converted report.docx to pdf");
    let term = close_cli::tool_row::tool_row_text(
        "terminal_open",
        r#"{"type":"shell","name":"main"}"#,
        true,
        Some("started"),
    );
    assert_eq!(term, "Opened terminal main");
    let run_code = close_cli::tool_row::tool_row_text(
        "run_code",
        r#"{"code":"1","description":"Count TODO markers"}"#,
        true,
        Some("ok"),
    );
    assert_eq!(run_code, "Ran program Count TODO markers");
    let read = close_cli::tool_row::tool_row_text(
        "session_event_read",
        r#"{"seq":7}"#,
        true,
        Some("ok"),
    );
    assert_eq!(read, "Read event #7");
}
