//! v3.0.11 CLI P2 regressions (audit "part 2, P2 -> close-cli" 1-14).
//!
//! Every CLI-level test runs the real close binary against a throwaway
//! config/data root; TUI-only behaviours compile the same source modules the
//! binary compiles (the same #[path] trick tui_scenarios uses) and drive them
//! directly. Nothing here references an API added by the fix, so the file can
//! be dropped onto the unfixed baseline and run red.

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

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-cli-p2-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn clean(cmd: &mut Command) -> &mut Command {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY",
        "CLOSE_OPENAI_API_KEY", "CLOSE_THEME", "CLOSE_CODE_TOOLS_DIR",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1")
}

fn run_in(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .output()
        .expect("the close binary must run")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn run_cli_limited(
    home: &Path,
    data: &Path,
    cwd: &Path,
    args: &[&str],
    limit: Duration,
) -> (Output, bool) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("the close binary must run");
    let start = Instant::now();
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let out = child.wait_with_output().expect("collect after kill");
            return (out, true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    (child.wait_with_output().expect("collect output"), false)
}

fn env_dirs(base: &Path) -> (PathBuf, PathBuf) {
    let home = base.join("home");
    let data = base.join("data");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&data).expect("data");
    (home, data)
}

// ------------------------------------------------------------ #1 skill validate

fn valid_skill_md(name: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: a test pack\n---\n\n# Body\nDo the thing.\n"
    )
}

#[test]
fn skill_validate_empty_directory_fails_instead_of_0_ok() {
    let base = unique_dir("skill-empty");
    let (home, data) = env_dirs(&base);
    let root = base.join("empty");
    std::fs::create_dir_all(&root).unwrap();

    let o = run_in(&home, &data, &base, &["skill", "validate", root.to_str().unwrap()]);
    let out = format!("{}{}", stdout(&o), stderr(&o));
    assert_ne!(
        o.status.code(),
        Some(0),
        "validating an empty directory must not exit 0 with \"0 ok, 0 failed\": {out}"
    );
    assert!(
        out.to_lowercase().contains("no skill pack"),
        "the failure must explain that no skill pack was found: {out}"
    );
}

#[test]
fn skill_validate_reports_subdir_without_skill_md() {
    let base = unique_dir("skill-skip");
    let (home, data) = env_dirs(&base);
    let root = base.join("root");
    std::fs::create_dir_all(root.join("notes")).unwrap();

    // No pack at all: the candidate directory is named (not skipped in
    // silence) and the run fails because nothing was validated.
    let o = run_in(&home, &data, &base, &["skill", "validate", root.to_str().unwrap()]);
    let out = format!("{}{}", stdout(&o), stderr(&o));
    assert_ne!(o.status.code(), Some(0), "no pack validated must fail: {out}");
    assert!(out.contains("notes"), "the subdir missing SKILL.md must be reported: {out}");
    assert!(out.contains("no SKILL.md"), "the report must say why it was skipped: {out}");
    assert!(out.to_lowercase().contains("no skill pack"), "{out}");
}

#[test]
fn skill_validate_accepts_a_valid_pack_beside_an_unrelated_dir() {
    let base = unique_dir("skill-ok");
    let (home, data) = env_dirs(&base);
    let root = base.join("root");
    std::fs::create_dir_all(root.join("pack-a")).unwrap();
    std::fs::write(root.join("pack-a").join("SKILL.md"), valid_skill_md("pack-a")).unwrap();
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();

    let o = run_in(&home, &data, &base, &["skill", "validate", root.to_str().unwrap()]);
    let out = format!("{}{}", stdout(&o), stderr(&o));
    assert_eq!(o.status.code(), Some(0), "a valid pack must pass: {out}");
    assert!(out.contains("pack-a"), "the valid pack must be listed: {out}");
    assert!(out.contains("notes"), "the directory without SKILL.md must still be reported: {out}");
    assert!(out.contains("1 ok, 0 failed"), "{out}");
    assert!(out.contains("1 skipped"), "skipped candidates must be counted separately from failed: {out}");
    assert!(!out.contains(".git"), "hidden metadata dirs are not skill candidates: {out}");
}

// --------------------------------------------------------------- #2 mcp list

#[test]
fn mcp_list_exits_non_zero_when_a_server_fails() {
    let base = unique_dir("mcp-fail");
    let (home, data) = env_dirs(&base);
    std::fs::write(
        home.join("mcp.json"),
        r#"{"mcpServers":{"broken":{"command":"/definitely/not/a/real/close-mcp-server"}}}"#,
    )
    .unwrap();

    let o = run_in(&home, &data, &base, &["mcp", "list"]);
    let out = format!("{}{}", stdout(&o), stderr(&o));
    assert!(
        out.contains("fail  broken"),
        "the failing server must still be listed: {out}"
    );
    assert_ne!(
        o.status.code(),
        Some(0),
        "a failed MCP server must make `close mcp list` exit non-zero: {out}"
    );
}

// ------------------------------------------------------------ #3 undo path

#[test]
fn undo_unknown_task_reaches_undo_and_names_the_task() {
    let base = unique_dir("undo");
    let (home, data) = env_dirs(&base);

    let o = run_in(&home, &data, &base, &["undo", "no-such-task-id"]);
    let err = format!("{}{}", stderr(&o), stdout(&o));
    assert_ne!(o.status.code(), Some(0), "close undo <unknown> must fail: {err}");
    assert!(
        err.contains("undo failed"),
        "the failure must come from undo_apply: {err}"
    );
    assert!(
        err.contains("no-such-task-id"),
        "the undo failure must name the task: {err}"
    );
    assert!(
        !err.contains("unexpected argument"),
        "clap rejected the command instead of undo running: {err}"
    );
}

// ----------------------------------------------------------- #4 update install

/// Minimal loopback app: answers status/download/check for update install.
/// `state` and `error` are what GET /api/update/status reports.
fn serve_update(state: &'static str, error: Option<&'static str>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end: Option<usize> = None;
            let mut content_len = 0usize;
            loop {
                let n = match s.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        for line in head.lines() {
                            let low = line.to_ascii_lowercase();
                            if low.starts_with("content-length:") {
                                content_len = line
                                    .split(':')
                                    .nth(1)
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                                    .unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(h) = header_end {
                    if buf.len() >= h + content_len {
                        break;
                    }
                }
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let first = head.lines().next().unwrap_or("");
            let body = if first.contains("/api/update/status") {
                let err_json = match error {
                    Some(e) => format!("\"{e}\""),
                    None => "null".to_string(),
                };
                format!(
                    "{{\"ok\":true,\"state\":\"{state}\",\"version\":\"9.9.9\",\"platform\":\"test-platform\",\"blocked\":false,\"error\":{err_json},\"progress\":{{\"done\":0,\"total\":0}}}}"
                )
            } else if first.contains("/api/update/download") {
                "{\"ok\":true,\"started\":true}".to_string()
            } else if first.contains("/api/update/check") {
                "{\"ok\":true,\"version\":\"9.9.9\",\"state\":\"available\"}".to_string()
            } else {
                "{\"ok\":true}".to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    port
}

fn write_runtime_json(data: &Path, port: u16) {
    std::fs::create_dir_all(data).unwrap();
    let body = format!(
        r#"{{"port":{port},"token":"test-token","pid":424242,"version":"3.0.11"}}"#
    );
    std::fs::write(data.join("runtime.json"), body).unwrap();
}

#[test]
fn update_install_exits_when_the_app_stops_reporting_a_busy_state() {
    let base = unique_dir("update-stall");
    let (home, data) = env_dirs(&base);
    let port = serve_update("available", None);
    write_runtime_json(&data, port);

    let (out, timed_out) = run_cli_limited(
        &home,
        &data,
        &base,
        &["update", "install"],
        Duration::from_secs(8),
    );
    let combined = format!("{}{}", stdout(&out), stderr(&out));
    assert!(
        !timed_out,
        "close update install kept polling state=available with no error for 8s instead of exiting: {combined}"
    );
    assert!(
        !out.status.success(),
        "a non-busy state with no error is a failure, not a success: {combined}"
    );
    assert!(
        combined.contains("available") && combined.contains("no error"),
        "the failure must name the state and the missing error: {combined}"
    );
}

#[test]
fn update_install_exits_when_the_app_reports_an_error() {
    let base = unique_dir("update-error");
    let (home, data) = env_dirs(&base);
    let port = serve_update("available", Some("simulated failure"));
    write_runtime_json(&data, port);

    let (out, timed_out) = run_cli_limited(
        &home,
        &data,
        &base,
        &["update", "install"],
        Duration::from_secs(8),
    );
    let combined = format!("{}{}", stdout(&out), stderr(&out));
    assert!(!timed_out, "an error status must end the poll loop: {combined}");
    assert!(!out.status.success(), "a failed update must exit non-zero: {combined}");
    assert!(
        combined.contains("the update failed: simulated failure"),
        "the reported error must be shown: {combined}"
    );
}

// ------------------------------------------------------------ #7 --json

#[test]
fn settings_parent_json_flag_prints_json_for_show() {
    let base = unique_dir("settings-json");
    let (home, data) = env_dirs(&base);

    let o = run_in(&home, &data, &base, &["settings", "--json", "show"]);
    let out = stdout(&o);
    assert!(o.status.success(), "close settings --json show must succeed: {out}{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("close settings --json show must print JSON, got {out:?} ({e})"));
    assert!(v.get("model").is_some(), "JSON must carry the settings sheet keys: {out}");
    assert!(v.get("thinking").is_some(), "{out}");
}

#[test]
fn undo_task_json_flag_prints_json_failure() {
    let base = unique_dir("undo-json");
    let (home, data) = env_dirs(&base);

    let o = run_in(&home, &data, &base, &["undo", "no-such-task-id", "--json"]);
    assert_ne!(o.status.code(), Some(0), "unknown task still fails: {}", stdout(&o));
    let out = stdout(&o);
    let v: serde_json::Value = serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("close undo <task> --json must print JSON, got {out:?} ({e})"));
    assert_eq!(v["ok"], serde_json::Value::Bool(false), "{out}");
    assert_eq!(v["task_id"], serde_json::Value::String("no-such-task-id".into()), "{out}");
    assert!(
        v["error"].as_str().unwrap_or("").contains("undo failed"),
        "the JSON error must come from undo: {out}"
    );
}

// --------------------------------------------------- #8 trace non-ASCII id

#[test]
fn trace_prefix_slice_is_char_safe_for_a_non_ascii_session_id() {
    let base = unique_dir("trace-utf8");
    let (home, data) = env_dirs(&base);
    let id = "\u{4f1a}\u{8bdd}\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}";
    {
        let db = close_gui::db::Db::open_at(&data.join("close.db")).expect("open db");
        db.create_session(id, "unicode session", "2026-01-01T00:00:00Z")
            .expect("create session");
    }

    let o = run_in(
        &home,
        &data,
        &base,
        &["ask", "--provider", "mock", "--session", id, "--trace", "hi"],
    );
    let err = stderr(&o);
    let out = stdout(&o);
    assert!(
        o.status.success(),
        "ask --trace with a non-ASCII session id must not panic (status {:?}): stdout={out} stderr={err}",
        o.status.code()
    );
    assert!(!err.contains("panicked"), "the byte slice panicked: {err}");
    assert!(
        err.contains("[resume] session=\u{4f1a}\u{8bdd}\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}"),
        "the trace line must show the first 8 characters: {err}"
    );
}

// ---------------------------------------- #9 rename blank / archive existence

fn created_id(out: &Output) -> String {
    stdout(out)
        .lines()
        .find_map(|l| l.trim().strip_prefix("id:").map(|s| s.trim().to_string()))
        .unwrap_or_else(|| panic!("session new did not print an id: {}", stdout(out)))
}

#[test]
fn session_rename_rejects_blank_and_archive_checks_existence_not_title() {
    let base = unique_dir("session-rename");
    let (home, data) = env_dirs(&base);

    let created = run_in(&home, &data, &base, &["session", "new", "--title", ""]);
    assert!(created.status.success(), "create: {}", stderr(&created));
    let empty_id = created_id(&created);

    for blank in ["", "   "] {
        let o = run_in(&home, &data, &base, &["session", "rename", &empty_id, blank]);
        let out = format!("{}{}", stdout(&o), stderr(&o));
        assert_ne!(
            o.status.code(),
            Some(0),
            "renaming to {blank:?} must be rejected like the GUI 400 empty_title: {out}"
        );
        assert!(
            out.to_lowercase().contains("title must not be empty"),
            "the refusal must match the GUI wording: {out}"
        );
    }

    // The session still exists with an empty title; archive must use existence,
    // not the old "session_title is empty => not found" proxy.
    let archived = run_in(&home, &data, &base, &["session", "archive", &empty_id]);
    let out = format!("{}{}", stdout(&archived), stderr(&archived));
    assert!(
        archived.status.success(),
        "a conversation with an empty title must still be archivable: {out}"
    );

    // A normal rename trims like the GUI does.
    let created = run_in(&home, &data, &base, &["session", "new", "--title", "old"]);
    let id = created_id(&created);
    let renamed = run_in(&home, &data, &base, &["session", "rename", &id, "  renamed  "]);
    assert!(renamed.status.success(), "rename: {}", stderr(&renamed));
    let listed = run_in(&home, &data, &base, &["session", "list", "--json"]);
    let rows: serde_json::Value = serde_json::from_str(&stdout(&listed)).expect("session list json");
    let row = rows
        .as_array()
        .and_then(|a| a.iter().find(|r| r["id"].as_str() == Some(id.as_str())))
        .expect("renamed session in list");
    assert_eq!(row["title"].as_str(), Some("renamed"), "title must be trimmed: {row}");
}

// ---------------------------------------------------- #12 eval resilience

#[test]
fn eval_run_records_a_bad_task_file_as_failed_and_keeps_going() {
    let base = unique_dir("eval-bad");
    let (home, data) = env_dirs(&base);
    let project = base.join("project");
    let tasks = project.join("evals/tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(
        tasks.join("a_good.json"),
        r#"{"id":"good-one","kind":"unknown-kind"}"#,
    )
    .unwrap();
    std::fs::write(tasks.join("b_bad.json"), "{ this is not json").unwrap();
    std::fs::create_dir_all(tasks.join("c_unreadable.json")).unwrap();
    std::fs::write(
        tasks.join("d_good2.json"),
        r#"{"id":"good-two","kind":"unknown-kind"}"#,
    )
    .unwrap();
    let report_path = base.join("report.json");

    let o = run_in(
        &home,
        &data,
        &project,
        &["eval", "run", "--json", report_path.to_str().unwrap()],
    );
    let out = stdout(&o);
    let err = stderr(&o);
    let text = std::fs::read_to_string(&report_path).unwrap_or_else(|e| {
        panic!(
            "eval must still write the report when one task file is bad (exit {:?}): stdout={out} stderr={err} ({e})",
            o.status.code()
        )
    });
    let report: serde_json::Value = serde_json::from_str(&text).expect("report JSON");
    let tasks_out = report["tasks"].as_array().expect("tasks array");
    let ids: Vec<&str> = tasks_out.iter().filter_map(|t| t["id"].as_str()).collect();
    assert!(ids.contains(&"good-one"), "good task recorded: {ids:?}");
    assert!(
        ids.contains(&"good-two"),
        "a bad task file must not stop later tasks: {ids:?}"
    );

    let bad = tasks_out
        .iter()
        .find(|t| t["id"].as_str() == Some("b_bad"))
        .expect("malformed task recorded as failed");
    assert_eq!(bad["passed"], serde_json::Value::Bool(false));
    assert_eq!(bad["skipped"], serde_json::Value::Bool(false));
    assert!(
        bad["detail"].as_str().unwrap_or("").to_lowercase().contains("json"),
        "the malformed file must say why: {}",
        bad["detail"]
    );

    let unreadable = tasks_out
        .iter()
        .find(|t| t["id"].as_str() == Some("c_unreadable"))
        .expect("unreadable task recorded as failed");
    assert_eq!(unreadable["passed"], serde_json::Value::Bool(false));
    assert_eq!(unreadable["skipped"], serde_json::Value::Bool(false));
    assert!(
        !unreadable["detail"].as_str().unwrap_or("").is_empty(),
        "the unreadable task must carry a reason"
    );

    assert_eq!(report["summary"]["failed"], serde_json::json!(2), "{text}");
    assert_ne!(
        o.status.code(),
        Some(0),
        "a failed task still makes the eval exit non-zero: {out}{err}"
    );
    assert!(err.contains("2 of 2 eval task(s) failed"), "stderr={err}");
}

// ---------------------------------------------------------------- #14 snapshots

#[test]
fn tui_scenario_snapshots_use_portable_temp_dir() {
    let src = include_str!("tui_scenarios.rs");
    assert!(
        !src.contains("\"/tmp/close-tui-scenarios\""),
        "tui_scenarios must not hardcode /tmp/close-tui-scenarios"
    );
    assert!(
        src.contains("std::env::temp_dir()"),
        "tui_scenarios must derive the snapshot directory from std::env::temp_dir()"
    );
}

// ---------------------------------------------------------- TUI-only behaviour

mod tui_p2 {
    use super::unique_dir;
    use crate::tui::app::{AgentEvent, App, MessageRole};
    use crate::tui::render::render_app;
    use crate::tui::store::Store;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::sync::mpsc::channel;

    fn frame_of(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_app(f, app)).unwrap();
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

    fn app() -> App {
        let (to_agent, _sent) = channel();
        let (_events, from_agent) = channel();
        App::new(to_agent, from_agent, crate::style::Style::detect())
    }

    // #5 /load 0, overflow and out-of-range must not open the first row.
    #[test]
    fn tui_load_zero_huge_and_unknown_do_not_open_the_first_conversation() {
        let dir = unique_dir("tui-load");
        let store = Store::open_at(&dir.join("sessions.db")).expect("open store");
        let first = store.create("first conversation").expect("create");
        store.append(&first, "user", "hello").expect("append");
        let second = store.create("second conversation").expect("create");
        store.append(&second, "user", "hello again").expect("append");

        let mut a = app();
        a.attach_store(store);
        for arg in [
            "/load 0",
            "/load 99999999999999999999999999999999999999",
            "/load 99",
            "/load no-such-id",
        ] {
            a.session_id = None;
            a.status.clear();
            assert!(a.handle_command(arg));
            assert_eq!(
                a.session_id, None,
                "{arg} opened a conversation instead of reporting none"
            );
            assert_eq!(
                a.status, "No such conversation — /sessions lists them",
                "{arg} must report no such conversation"
            );
        }

        // A valid 1-based index still opens a real conversation.
        assert!(a.handle_command("/load 1"));
        assert!(a.session_id.is_some(), "/load 1 must still open a conversation");
    }

    // #6 free-text ask runs cooked, where Esc is not a key; Ctrl+C is.
    #[test]
    fn tui_free_text_ask_prompt_names_ctrl_c_not_esc() {
        let (to_agent, _sent) = channel();
        let (events, from_agent) = channel();
        let mut a = App::new(to_agent, from_agent, crate::style::Style::detect());
        let (reply, _rx) = channel();
        events
            .send(AgentEvent::Ask {
                question: "What is your name?".into(),
                options: vec![],
                reply,
            })
            .expect("send ask");
        a.drain_events();
        let f = frame_of(&mut a, 80, 24);
        let all = f.join("\n");
        // v5.0.0: the CLI/TUI is English only.
        assert!(all.contains("Enter submit answer"), "{all}");
        assert!(
            all.contains("Ctrl+C interrupt"),
            "the free-text prompt is read cooked; Ctrl+C is the interrupt it honours: {all}"
        );
        assert!(
            !all.contains("Esc interrupt"),
            "Esc is not delivered in cooked mode, so the hint must not promise it: {all}"
        );
    }

    // #10 >65535 lines must saturate, not wrap to 0.
    #[test]
    fn tui_transcript_longer_than_u16_max_still_scrolls_to_the_tail() {
        let mut a = app();
        // Exactly 65536 wrapped lines: HEADMARK at 0, and the last 16 lines
        // (indices 65520..=65535) say TAILMARK. The u16 scroll coordinate ends
        // near 65535 - area.top(), so any visible tail row is a TAILMARK.
        let mut rows: Vec<String> = Vec::with_capacity(65536);
        rows.push("HEADMARK".to_string());
        for _ in 1..65520 {
            rows.push("x".to_string());
        }
        for _ in 0..16 {
            rows.push("TAILMARK".to_string());
        }
        let body = rows.join("\n");
        a.push_msg_for_test(MessageRole::Assistant, &body);
        let f = frame_of(&mut a, 80, 20);
        let all = f.join("\n");
        assert!(
            all.contains("TAILMARK"),
            "a 65536-line transcript must scroll near its tail, not wrap to the top: {all}"
        );
        assert!(
            !all.contains("HEADMARK"),
            "the wrapped line count showed the very first line as the tail: {all}"
        );
    }

    // #11 a config save error must not be reported as "no active model profile".
    #[test]
    fn tui_reasoning_save_failure_reports_the_error_not_a_missing_profile() {
        let base = unique_dir("tui-think");
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), "this is not valid toml = [\n").unwrap();

        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("CLOSE_CODE_HOME");
        std::env::set_var("CLOSE_CODE_HOME", &home);
        let mut a = app();
        assert!(a.handle_command("/think on"));
        let status = a.status.clone();
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        assert!(
            !status.contains("no active model profile"),
            "a config read/save error was reported as missing profile: {status}"
        );
        assert!(
            status.contains("could not save"),
            "the real save error must be shown: {status}"
        );
    }
}

// -------------------------------------------------- v3.1.1 QA fixes (P2/G3)

#[test]
fn undo_accepts_a_unique_short_task_id_and_changes_clears_undoable() {
    let base = unique_dir("undo-short");
    let (home, data) = env_dirs(&base);
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let target = ws.join("made-by-agent.txt");
    std::fs::write(&target, "created by the turn\n").unwrap();

    let full = "abcdef12-3456-7890-abcd-ef1234567890";
    let jdir = data.join("close_journal").join(full);
    std::fs::create_dir_all(&jdir).unwrap();
    let manifest = serde_json::json!({
        "task_id": full,
        "changes": [{
            "path": target.to_string_lossy(),
            "kind": "created",
            "backup_path": null,
            "backup_status": "new_file",
            "origin": "declared"
        }],
        "unprotected": [],
        "trashed": [],
        "snapshot_truncated": false,
        "applied": false
    });
    std::fs::write(
        jdir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let changes_before = run_in(&home, &data, &ws, &["changes", "--json"]);
    assert!(
        changes_before.status.success(),
        "changes --json failed: {}{}",
        stdout(&changes_before),
        stderr(&changes_before)
    );
    let before: serde_json::Value =
        serde_json::from_str(&stdout(&changes_before)).expect("changes --json must be JSON");
    assert_eq!(before[0]["undoable"], serde_json::json!(true), "{before}");

    let short = &full[..8];
    let undone = run_in(&home, &data, &ws, &["undo", short]);
    assert!(
        undone.status.success(),
        "close undo <short id> must succeed: {}{}",
        stdout(&undone),
        stderr(&undone)
    );
    assert!(
        !target.exists(),
        "undo via short id must remove the declared creation"
    );

    let changes_after = run_in(&home, &data, &ws, &["changes", "--json"]);
    assert!(changes_after.status.success(), "{}", stderr(&changes_after));
    let after: serde_json::Value =
        serde_json::from_str(&stdout(&changes_after)).expect("changes --json after undo");
    for row in after.as_array().unwrap_or(&Vec::new()) {
        assert_ne!(
            row["undoable"],
            serde_json::json!(true),
            "an applied manifest must not still claim undoable:true: {after}"
        );
    }
}

#[test]
fn ask_rejects_empty_and_whitespace_input_without_creating_a_turn() {
    let base = unique_dir("ask-empty");
    let (home, data) = env_dirs(&base);
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    {
        let db = close_gui::db::Db::open_at(&data.join("close.db")).expect("open db");
        db.create_session("sess-empty", "empty input guard", "2026-01-01T00:00:00Z")
            .expect("create session");
    }
    for input in ["", "   ", "\n\t\n"] {
        let o = run_in(
            &home,
            &data,
            &ws,
            &["ask", "--provider", "mock", "--session", "sess-empty", input],
        );
        let out = format!("{}{}", stdout(&o), stderr(&o));
        assert_ne!(
            o.status.code(),
            Some(0),
            "empty ask input {input:?} must be refused, got exit 0: {out}"
        );
        assert!(
            out.to_lowercase().contains("empty message"),
            "the refusal must say the message is empty: {out}"
        );
    }
    let db = close_gui::db::Db::open_at(&data.join("close.db")).expect("reopen db");
    let rows = db.list_messages("sess-empty").expect("list messages");
    assert!(
        rows.is_empty(),
        "empty/whitespace ask input must not write a user turn: {rows:?}"
    );
}
