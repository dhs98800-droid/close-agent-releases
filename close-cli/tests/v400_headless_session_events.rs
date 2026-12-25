//! v4.0.0 (P1-2 / P2-9) — headless (close ask, shared with serve/sdk/acp)
//! writes the session_events write-ahead checkpoints + turn lifecycle, and a
//! checkpoint failure blocks the tool body. Crash recovery closes an
//! interrupted headless turn with unknown tool outcome.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use close_gui::db::Db;

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY",
        "CLOSE_OPENAI_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1");
}

fn config_for(base_url: &str, cache: &Path) -> String {
    format!(
        r#"providers = []

[model]
provider = "custom"
base_url = "{base_url}"
api_key = "test-key"
model_name = "stub-model"
wire_api = "openai"

[kernel]
max_tasks = 10
mem_limit_mb = 64

[runtime]
log_level = "warn"
cache_dir = "{}"
workers = 2

[plugins]
builtin_paths = []
user_paths = []
auto_load = false

[tools]
intercept = "off"
judge_enabled = false
sandbox = "workspace"
"#,
        cache.display().to_string().replace('\\', "\\\\")
    )
}

fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
}

fn respond_sse(stream: &mut TcpStream, payload: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    write_chunk(stream, &format!("data: {payload}\n\n"));
    write_chunk(stream, "data: [DONE]\n\n");
    let _ = stream.write_all(b"0\r\n\r\n");
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let start = pos + 4;
            while buf.len() < start + len {
                let n = stream.read(&mut tmp).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            return Some(String::from_utf8_lossy(&buf).to_string());
        }
    }
}

fn text_payload(text: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{}}},\"finish_reason\":\"stop\"}}]}}",
        serde_json::to_string(text).unwrap()
    )
}

fn tool_call_payload(id: &str, name: &str, args: &serde_json::Value) -> String {
    serde_json::json!({
        "id": "chatcmpl",
        "object": "chat.completion",
        "created": 1,
        "model": "fake",
        "choices": [{
            "index": 0,
            "delta": {
                "role": "assistant",
                "tool_calls": [{
                    "index": 0,
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": serde_json::to_string(args).unwrap() }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    })
    .to_string()
}

fn scripted_server(payloads: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = Arc::new(Mutex::new(payloads));
    let index = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(_raw) = read_request(&mut s) else { continue };
            let list = script.lock().unwrap();
            let i = index.fetch_add(1, Ordering::SeqCst);
            let payload = list
                .get(i)
                .or_else(|| list.last())
                .cloned()
                .unwrap_or_else(|| text_payload("done\n[DONE]"));
            drop(list);
            respond_sse(&mut s, &payload);
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

struct Fixture {
    _root: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
    cwd: PathBuf,
    launcher: PathBuf,
}

impl Fixture {
    fn new(tag: &str, base: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join(format!("home-{tag}"));
        let data = root.path().join(format!("data-{tag}"));
        let cwd = root.path().join(format!("cwd-{tag}"));
        let launcher = root.path().join(format!("launcher-{tag}"));
        let cache = root.path().join("cache");
        for d in [&home, &data, &cwd, &launcher, &cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(home.join("config.toml"), config_for(base, &cache)).unwrap();
        Self { _root: root, home, data, cwd, launcher }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
        clean(&mut cmd);
        cmd.args(args)
            .current_dir(&self.launcher)
            .env("CLOSE_CODE_HOME", &self.home)
            .env("CLOSE_CODE_DATA_DIR", &self.data)
            .env("CLOSE_CODE_KEYRING", "memory");
        cmd
    }
}

fn seed_session(data: &Path, id: &str) -> PathBuf {
    let path = data.join("close.db");
    let db = Db::open_at(&path).unwrap();
    db.create_session(id, "Headless events session", "2026-01-01T00:00:00Z").unwrap();
    path
}

#[test]
fn headless_ask_writes_turn_checkpoints_and_tool_call_events() {
    let base = scripted_server(vec![
        tool_call_payload(
            "call-1",
            "write_file",
            &serde_json::json!({"path": "note.txt", "content": "from headless"}),
        ),
        text_payload("done\n[DONE]"),
    ]);
    let fx = Fixture::new("events", &base);
    seed_session(&fx.data, "s-events");
    let cwd_s = fx.cwd.to_string_lossy().to_string();
    let out = fx
        .cmd(&["ask", "--session", "s-events", "--json", "-C", &cwd_s, "--steps", "4", "write the note"])
        .output()
        .expect("run close ask");
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // P2-9: -C cwd is the tool workspace; the launcher process cwd is untouched.
    assert_eq!(
        std::fs::read_to_string(fx.cwd.join("note.txt")).unwrap(),
        "from headless"
    );
    assert!(!fx.launcher.join("note.txt").exists());

    let db = Db::open_at(&fx.data.join("close.db")).unwrap();
    let events = db.session_events("s-events", None, None, Some(10_000)).unwrap();
    let types: Vec<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    assert!(types.contains(&"turn/start"), "missing turn/start: {types:?}");
    assert!(
        types.contains(&"step/start") || types.iter().any(|t| *t == "checkpoint"),
        "missing step/checkpoint event: {types:?}"
    );
    assert!(types.contains(&"tool/call"), "missing tool/call: {types:?}");
    assert!(
        types.iter().any(|t| *t == "turn/end"),
        "missing turn/end: {types:?}"
    );
    let has_model_checkpoint = events.iter().any(|e| {
        e.event_type == "checkpoint" && e.data["kind"].as_str() == Some("model_request")
    });
    assert!(has_model_checkpoint, "missing model_request checkpoint: {events:?}");
    // The turn is closed (completed), not left open for crash recovery.
    let last_end = events
        .iter()
        .rev()
        .find(|e| e.event_type == "turn/end")
        .expect("turn/end event");
    assert_eq!(last_end.data["reason"]["kind"], "completed", "{last_end:?}");
}

#[test]
fn headless_checkpoint_failure_blocks_the_tool_body() {
    let base = scripted_server(vec![
        tool_call_payload(
            "call-1",
            "write_file",
            &serde_json::json!({"path": "blocked.txt", "content": "must not exist"}),
        ),
        text_payload("done\n[DONE]"),
    ]);
    let fx = Fixture::new("checkpoint", &base);
    let db_path = seed_session(&fx.data, "s-checkpoint");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_tool_checkpoint BEFORE INSERT ON session_events \
             WHEN NEW.type = 'tool/call' \
             BEGIN SELECT RAISE(ABORT, 'checkpoint boom'); END;",
        )
        .unwrap();
    }
    let cwd_s = fx.cwd.to_string_lossy().to_string();
    let out = fx
        .cmd(&["ask", "--session", "s-checkpoint", "--json", "-C", &cwd_s, "--steps", "4", "write the note"])
        .output()
        .expect("run close ask");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("checkpoint before tool dispatch failed") || stdout.contains("checkpoint boom"),
        "checkpoint failure must reach the tool result: status={:?} stdout={stdout} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !fx.cwd.join("blocked.txt").exists(),
        "the tool body must not run when its checkpoint fails"
    );
}

#[cfg(unix)]
#[test]
fn killed_headless_turn_recovers_unknown_tool_outcome() {
    let base = scripted_server(vec![tool_call_payload(
        "call-sleep",
        "run_shell",
        &serde_json::json!({"command": "sleep 20"}),
    )]);
    let fx = Fixture::new("crash", &base);
    let db_path = seed_session(&fx.data, "s-crash");
    let cwd_s = fx.cwd.to_string_lossy().to_string();
    let mut child = fx
        .cmd(&["ask", "--session", "s-crash", "--json", "-C", &cwd_s, "--steps", "4", "sleep forever"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn close ask");
    // Wait until the write-ahead tool/call event is durable, then kill the
    // process mid-tool (simulated crash).
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_call = false;
    while Instant::now() < deadline {
        if let Ok(conn) = rusqlite::Connection::open(&db_path) {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM session_events WHERE session_id='s-crash' AND type='tool/call'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if count > 0 {
                saw_call = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(saw_call, "headless turn must persist tool/call before running the tool");

    // Opening the database runs recover_stale_sessions: the dead process's
    // open turn/tool are closed with unknown outcome, never replayed.
    let db = Db::open_at(&db_path).unwrap();
    let events = db.session_events("s-crash", None, None, Some(10_000)).unwrap();
    let unknown = events.iter().any(|e| {
        e.event_type == "tool/result"
            && e.data["status"] == "unknown"
            && e.data["error_code"] == "TOOL_OUTCOME_UNKNOWN"
    });
    assert!(unknown, "recovery must synthesize an unknown tool/result: {events:?}");
    let interrupted = events.iter().any(|e| {
        e.event_type == "turn/end" && e.data["reason"]["kind"] == "interrupted"
    });
    assert!(interrupted, "recovery must close the open turn as interrupted: {events:?}");
    let calls = events.iter().filter(|e| e.event_type == "tool/call").count();
    assert_eq!(calls, 1, "recovery must not replay the tool");
}

#[test]
fn headless_source_has_no_process_wide_set_current_dir() {
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/headless.rs"),
    )
    .unwrap();
    // Look for real code lines, not comments that describe the removed call.
    let code_calls_chdir = src.lines().any(|l| {
        let t = l.trim();
        !t.starts_with("//") && (t.contains("set_current_dir(") || t.contains("CWD_LOCK"))
    });
    assert!(
        !code_calls_chdir,
        "P2-9: headless.rs must pass cwd per call, never call set_current_dir / CWD_LOCK"
    );
}
