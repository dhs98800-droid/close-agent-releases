//! v3.2: CLI/GUI parity for the session event log commands.
//!
//! Drives the real close binary against a throwaway data root, seeding the
//! same SQLite database the desktop app uses through the shared close_gui Db.

use std::path::{Path, PathBuf};
use std::process::Command;

use close_gui::db::Db;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("close-cli-slog-{tag}-{}-{n}", std::process::id()));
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

fn run_in(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .output()
        .expect("the close binary must run")
}

fn seed_db(data: &Path) -> PathBuf {
    let path = data.join("close.db");
    let ts = "2026-01-01T00:00:00Z";
    let db = Db::open_at(&path).unwrap();
    db.create_session("s", "Demo session", ts).unwrap();
    db.begin_turn("s", ts).unwrap();
    let u1 = db.add_message("s", "user", "first question", None, ts).unwrap();
    db.add_message("s", "assistant", "first answer", None, ts).unwrap();
    db.checkpoint_before_request(
        "s",
        1,
        Some(serde_json::json!({"provider":"p","model":"m","wire_api":"openai"})),
        ts,
    )
    .unwrap();
    db.add_message("s", "user", "second question", None, ts).unwrap();
    db.end_turn(
        "s",
        "completed",
        Some(serde_json::json!({"prompt_tokens": 12, "completion_tokens": 5})),
        ts,
    )
    .unwrap();
    // Leave ids discoverable for later assertions.
    let _ = u1;
    path
}

#[test]
fn cli_log_telemetry_replay_fork_revert_share_the_event_log() {
    let dir = unique_dir("parity");
    let home = dir.join("home");
    let data = dir.join("data");
    let cwd = dir.join("cwd");
    for d in [&home, &data, &cwd] {
        std::fs::create_dir_all(d).unwrap();
    }
    let path = seed_db(&data);

    // session log --json
    let out = run_in(&home, &data, &cwd, &["session", "log", "s", "--json"]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let log: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json log");
    assert_eq!(log["format_version"], 4);
    let events = log["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["type"] == "user/message"));
    assert!(events.iter().any(|e| e["type"] == "request/header"));
    assert!(events.iter().any(|e| e["type"] == "checkpoint" && e["data"]["kind"] == "model_request"));
    assert!(events.iter().any(|e| e["type"] == "turn/end" && e["data"]["reason"]["kind"] == "completed"));

    // session log --type checkpoint
    let out = run_in(&home, &data, &cwd, &["session", "log", "s", "--type", "checkpoint", "--json"]);
    assert!(out.status.success());
    let cp: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(cp["events"].as_array().unwrap().iter().all(|e| e["type"] == "checkpoint"));

    // session telemetry --json (alias stats)
    let out = run_in(&home, &data, &cwd, &["session", "telemetry", "s", "--json"]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let tele: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(tele["telemetry"]["format_version"], 4);
    assert_eq!(tele["telemetry"]["turns_completed"], 1);
    assert_eq!(tele["telemetry"]["messages_visible"], 3);
    let out = run_in(&home, &data, &cwd, &["session", "stats", "s", "--json"]);
    assert!(out.status.success(), "stats alias must work");

    // session replay --json repairs a wiped projection.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM messages WHERE session_id='s'", []).unwrap();
    }
    let out = run_in(&home, &data, &cwd, &["session", "replay", "s", "--json"]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let rep: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["repaired"], true);
    assert_eq!(rep["message_count"], 3);
    assert_eq!(rep["event_count"], log["events"].as_array().unwrap().len());

    // session show sees the replayed transcript.
    let out = run_in(&home, &data, &cwd, &["session", "show", "s", "--json"]);
    assert!(out.status.success());
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["content"], "first question");

    // fork: child is derived from the event log with a seed marker.
    let out = run_in(&home, &data, &cwd, &["session", "fork", "s"]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let fork_id = stdout
        .lines()
        .find_map(|l| l.split("new conversation:").nth(1).map(|s| s.trim().to_string()))
        .expect("fork prints the new id");
    let out = run_in(&home, &data, &cwd, &["session", "log", &fork_id, "--json"]);
    assert!(out.status.success());
    let fork_log: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(fork_log["header"]["origin"], "fork");
    assert_eq!(fork_log["header"]["parent_session"], "s");
    assert!(fork_log["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "session/end-seed" && e["data"]["inherited"] == true));
    let out = run_in(&home, &data, &cwd, &["session", "show", &fork_id, "--json"]);
    let fork_rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(fork_rows.len(), 3);

    // revert: non-destructive (backup fork) + append-only rewind event.
    let out = run_in(&home, &data, &cwd, &["session", "show", "s", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    let third_id = rows[2]["id"].as_i64().unwrap();
    let out = run_in(&home, &data, &cwd, &["session", "revert", "s", "--from", &third_id.to_string()]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let out = run_in(&home, &data, &cwd, &["session", "log", "s", "--json"]);
    let after: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(after["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "session/truncated"));
    let out = run_in(&home, &data, &cwd, &["session", "show", "s", "--json"]);
    let kept: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(kept.len(), 2);
    let out = run_in(&home, &data, &cwd, &["session", "telemetry", "s", "--json"]);
    let tele: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(tele["telemetry"]["rewind_count"], 1);
}

#[test]
fn cli_open_recovers_interrupted_turn_and_reports_unknown_outcome() {
    let dir = unique_dir("recover");
    let home = dir.join("home");
    let data = dir.join("data");
    let cwd = dir.join("cwd");
    for d in [&home, &data, &cwd] {
        std::fs::create_dir_all(d).unwrap();
    }
    {
        let path = data.join("close.db");
        let ts = "2026-01-01T00:00:00Z";
        let db = Db::open_at(&path).unwrap();
        db.create_session("crashed", "Crashed", ts).unwrap();
    }
    {
        // Seed a crashed tail owned by a DEAD process (the seeding test process
        // is still alive; a live sibling's open turn is never touched). Inserting
        // is allowed on the append-only log; UPDATE/DELETE are refused.
        let conn = rusqlite::Connection::open(&data.join("close.db")).unwrap();
        let ts = "2026-01-01T00:00:00Z";
        let rows = [
            (1i64, "turn/start", serde_json::json!({"turn":1,"owner_pid":999999_i64,"owner_instance":"dead-process"}), None),
            (2i64, "step/start", serde_json::json!({"turn":1,"step":1}), None),
            (3i64, "user/message", serde_json::json!({"message":{"content":"run deploy"}}), Some("append")),
            (4i64, "tool/call", serde_json::json!({"callId":"c9","name":"run_shell","arguments":"{}","args_short":"{}"}), Some("append")),
        ];
        for (seq, ty, data, surface) in rows {
            conn.execute(
                "INSERT INTO session_events (session_id, seq, type, ts, data, surface_op) VALUES ('crashed', ?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![seq, ty, ts, data.to_string(), surface],
            )
            .unwrap();
        }
    }
    let out = run_in(&home, &data, &cwd, &["session", "log", "crashed", "--json"]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let log: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let events = log["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["type"] == "tool/result"
        && e["data"]["status"] == "unknown"
        && e["data"]["error_code"] == "TOOL_OUTCOME_UNKNOWN"));
    assert!(events.iter().any(|e| e["type"] == "turn/end"
        && e["data"]["reason"]["kind"] == "interrupted"));
    assert_eq!(
        events.iter().filter(|e| e["type"] == "tool/call").count(),
        1,
        "recovery must not replay the tool"
    );

    // recover command is idempotent after the open-time recovery.
    let out = run_in(&home, &data, &cwd, &["session", "recover", "crashed", "--json"]);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let rec: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rec["recovered_sessions"], 0);
    assert_eq!(rec["synthetic_events"], 0);

    let out = run_in(&home, &data, &cwd, &["session", "telemetry", "crashed", "--json"]);
    let tele: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(tele["telemetry"]["tool_unknown_outcomes"], 1);
    assert_eq!(tele["telemetry"]["turns_interrupted"], 1);

    let out = run_in(&home, &data, &cwd, &["session", "show", "crashed", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    let tool = rows.iter().find(|r| r["role"] == "tool").unwrap();
    assert_eq!(tool["tool_calls"][0]["status"], "unknown");
}
