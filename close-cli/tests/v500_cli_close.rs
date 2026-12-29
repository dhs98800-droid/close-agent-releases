//! v5.0.0 — Close mode runs from the CLI with NO GUI process.
//!
//! Every test drives the real `close` binary against an isolated data root
//! (temp CLOSE_CODE_HOME / CLOSE_CODE_DATA_DIR, never ~/.close-code) and a
//! scripted loopback OpenAI-compatible SSE endpoint. No runtime.json / HTTP
//! server / desktop app is started: the CLI's local Close runtime executes the
//! dispatched worker turns itself and settles them in the shared close.db.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!(
        "close-v500-cli-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "CLOSE_APP_SERVER",
        "CLOSE_CODE_API_KEY",
        "CLOSE_OPENAI_API_KEY",
        "DEEPSEEK_API_KEY",
        "OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1");
}

fn close_cmd(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("HOME", home)
        .env("CLOSE_CODE_KEYRING", "memory");
    cmd
}

fn run_env(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    close_cmd(home, data, cwd, args).output().expect("run close")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn config_for(base_url: &str, cache: &str) -> String {
    format!(
        r#"providers = []

[model]
provider = "custom"
base_url = "{base_url}"
api_key = "test-key"
model_name = "stub-model"

[kernel]
max_tasks = 10
mem_limit_mb = 64

[runtime]
log_level = "warn"
cache_dir = "{cache}"
workers = 2

[plugins]
builtin_paths = []
user_paths = []
auto_load = false

[tools]
intercept = "off"
judge_enabled = false
sandbox = "workspace"
"#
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
                    let l = l.to_ascii_lowercase();
                    l.strip_prefix("content-length:")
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
                    "function": {
                        "name": name,
                        "arguments": serde_json::to_string(args).unwrap()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    })
    .to_string()
}

struct Mock {
    base: String,
    events: Arc<Mutex<Vec<String>>>,
    bodies: Arc<Mutex<Vec<String>>>,
    long_started: Arc<AtomicBool>,
}

fn start_mock(long_delay_ms: u64) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let long_started = Arc::new(AtomicBool::new(false));
    let events_srv = events.clone();
    let bodies_srv = bodies.clone();
    let long_srv = long_started.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let events = events_srv.clone();
            let bodies = bodies_srv.clone();
            let long_started = long_srv.clone();
            std::thread::spawn(move || {
                let Some(raw) = read_request(&mut s) else {
                    return;
                };
                let body = raw
                    .split_once("\r\n\r\n")
                    .map(|(_, b)| b.to_string())
                    .unwrap_or_default();
                bodies.lock().unwrap().push(body.clone());
                let payload = decide(&body, long_delay_ms, &events, &long_started);
                respond_sse(&mut s, &payload);
            });
        }
    });
    Mock {
        base: format!("http://127.0.0.1:{port}/v1"),
        events,
        bodies,
        long_started,
    }
}

fn decide(
    body: &str,
    long_delay_ms: u64,
    events: &Mutex<Vec<String>>,
    long_started: &AtomicBool,
) -> String {
    let v: serde_json::Value =
        serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let msgs = v
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    let role = |m: &serde_json::Value| {
        m.get("role").and_then(|r| r.as_str()).unwrap_or("").to_string()
    };
    let content = |m: &serde_json::Value| {
        m.get("content")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string()
    };
    let system: String = msgs
        .iter()
        .filter(|m| role(m) == "system")
        .map(content)
        .collect::<Vec<_>>()
        .join("\n");
    let user_texts: Vec<String> = msgs
        .iter()
        .filter(|m| role(m) == "user")
        .map(content)
        .collect();
    let last_user = user_texts.last().cloned().unwrap_or_default();
    let tool_count = msgs.iter().filter(|m| role(m) == "tool").count();
    if body.contains("[Close system notice]") {
        events.lock().unwrap().push("summary".into());
        return text_payload("Summary: delivered the report.");
    }
    if system.contains("the local orchestrator") {
        if tool_count == 0 {
            events.lock().unwrap().push("tool:close_plan".into());
            let goal = last_user
                .rsplit("\n\n")
                .next()
                .unwrap_or("goal")
                .trim()
                .to_string();
            return tool_call_payload(
                "call_plan",
                "close_plan",
                &serde_json::json!({
                    "goal": goal,
                    "tasks": [{
                        "title": "Write report",
                        "note": "A report file exists with the verified summary"
                    }]
                }),
            );
        }
        if tool_count == 1 {
            events.lock().unwrap().push("tool:close_dispatch".into());
            return tool_call_payload(
                "call_dispatch",
                "close_dispatch",
                &serde_json::json!({ "task": "1" }),
            );
        }
        events.lock().unwrap().push("goal_final".into());
        return text_payload("Dispatched 1 task.");
    }
    let is_worker = user_texts.iter().any(|t| t.contains("[Close item]"));
    if is_worker {
        if long_delay_ms > 0 && body.contains("LONG_TASK") {
            events.lock().unwrap().push("worker_long".into());
            long_started.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(long_delay_ms));
            events.lock().unwrap().push("worker_long_done".into());
            return text_payload("LONG task finished");
        }
        events.lock().unwrap().push("worker".into());
        return text_payload("TASK_DONE_MARKER: report written and verified.");
    }
    events.lock().unwrap().push("other".into());
    text_payload("ok")
}

fn item_list_json(home: &Path, data: &Path, cwd: &Path) -> Vec<serde_json::Value> {
    let out = run_env(home, data, cwd, &["item", "list", "--json"]);
    assert!(
        out.status.success(),
        "item list failed: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout)
        .unwrap_or_else(|e| panic!("item list is not JSON ({e}): {}", stdout(&out)))
}

fn item_show_json(home: &Path, data: &Path, cwd: &Path, id: &str) -> serde_json::Value {
    let out = run_env(home, data, cwd, &["item", "show", id, "--json"]);
    assert!(
        out.status.success(),
        "item show failed: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .unwrap_or_else(|e| panic!("item show is not JSON ({e}): {}", stdout(&out)))
}

fn db_path(data: &Path) -> PathBuf {
    data.join("close.db")
}

#[test]
fn close_local_runs_without_gui_end_to_end() {
    let home = unique_dir("e2e-home");
    let data = unique_dir("e2e-data");
    let cwd = unique_dir("e2e-cwd");
    let cache = unique_dir("e2e-cache");
    let mock = start_mock(0);
    std::fs::write(
        home.join("config.toml"),
        config_for(&mock.base, cache.to_str().unwrap()),
    )
    .unwrap();
    assert!(
        !data.join("runtime.json").exists(),
        "the test must start with no GUI runtime.json"
    );

    let out = run_env(
        &home,
        &data,
        &cwd,
        &["close", "--new", "Write the release report", "--wait"],
    );
    assert!(
        out.status.success(),
        "close --wait failed: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        !data.join("runtime.json").exists(),
        "no GUI runtime.json may be created by the local path"
    );
    let text = stdout(&out);
    assert!(
        text.contains("Summary: delivered the report."),
        "the final answer must be the completion summary: {text}"
    );

    // 1. The model flow really drove close_plan -> close_dispatch -> worker.
    let events = mock.events.lock().unwrap().clone();
    for want in ["tool:close_plan", "tool:close_dispatch", "worker", "summary"] {
        assert!(
            events.iter().any(|e| e == want),
            "missing model step {want:?}; events={events:?}"
        );
    }
    let bodies = mock.bodies.lock().unwrap().clone();
    assert!(
        bodies.iter().any(|b| b.contains("planned 1 task(s)")),
        "close_plan tool result never reached the model"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("dispatched \"Write report\"") || b.contains("dispatched")),
        "close_dispatch tool result never reached the model"
    );

    // 2. A brand-new process reads items from the shared close.db.
    let items = item_list_json(&home, &data, &cwd);
    assert_eq!(items.len(), 1, "one Close item expected: {items:?}");
    let item = &items[0];
    assert_eq!(item["title"], "Write the release report");
    assert_eq!(item["tasks_total"], 1);
    assert_eq!(item["tasks_done"], 1);
    let full_id = item["id"].as_str().expect("item id").to_string();
    let short: String = full_id.chars().take(8).collect();

    let detail = item_show_json(&home, &data, &cwd, &short);
    assert_eq!(detail["status"], "done", "item must settle as done: {detail}");
    let tasks = detail["tasks"].as_array().expect("tasks array");
    assert_eq!(tasks.len(), 1);
    let task = &tasks[0];
    assert_eq!(task["status"], "done", "task must settle as done: {task}");
    assert_eq!(task["title"], "Write report");
    assert!(
        task["result"]
            .as_str()
            .unwrap_or("")
            .contains("TASK_DONE_MARKER"),
        "worker result must be written back to the item task: {task}"
    );
    let brief = detail["brief"].as_str().unwrap_or("");
    assert!(brief.contains("Task finished"), "brief must record the task: {brief}");
    assert!(brief.contains("Review verdict"), "brief must record the review: {brief}");

    // 3. close close --status reads the same item directly from close.db.
    let status_out = run_env(&home, &data, &cwd, &["close", "--status", "--json"]);
    assert!(
        status_out.status.success(),
        "close --status failed: {}",
        stderr(&status_out)
    );
    let status: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("close --status --json");
    assert_eq!(status["ok"], true);
    assert_eq!(status["close"], true);
    assert_eq!(status["item"]["status"], "done");
    assert_eq!(status["item"]["tasks"][0]["status"], "done");
    let human = run_env(&home, &data, &cwd, &["close", "--status"]);
    assert!(human.status.success());
    assert!(
        stdout(&human).contains("Write the release report"),
        "human status must show the item: {}",
        stdout(&human)
    );

    // 4. Sessions, messages and tool rows are durable in close.db.
    let conn = rusqlite::Connection::open(db_path(&data)).expect("open close.db");
    let kinds: Vec<(String, String)> = conn
        .prepare("SELECT kind, title FROM sessions")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .filter_map(|r| r.ok())
        .collect();
    let owner = kinds
        .iter()
        .find(|(k, _)| k == "close")
        .map(|(_, t)| t.clone())
        .expect("a kind=close session must exist");
    assert_eq!(owner, "Close", "Close session title matches api_close_session");
    let task_session: (String, String) = conn
        .query_row(
            "SELECT id, title FROM sessions WHERE kind='close_task' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("a close_task session must exist");
    assert!(
        task_session.1.starts_with("[Close] Write report"),
        "task session title: {}",
        task_session.1
    );
    let owner_id: String = conn
        .query_row("SELECT id FROM sessions WHERE kind='close' LIMIT 1", [], |r| r.get(0))
        .unwrap();
    let msg_count = |sid: &str, role: &str| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id=?1 AND role=?2",
            rusqlite::params![sid, role],
            |r| r.get(0),
        )
        .unwrap_or(0)
    };
    assert!(msg_count(&owner_id, "user") >= 2, "goal + summary user rows expected");
    assert!(msg_count(&owner_id, "tool") >= 2, "close_plan/close_dispatch tool rows expected");
    assert!(msg_count(&owner_id, "assistant") >= 2, "goal answer + summary + card expected");
    let task_assistant: String = conn
        .query_row(
            "SELECT content FROM messages WHERE session_id=?1 AND role='assistant' ORDER BY id DESC LIMIT 1",
            rusqlite::params![task_session.0],
            |r| r.get(0),
        )
        .unwrap_or_default();
    assert!(
        task_assistant.contains("TASK_DONE_MARKER"),
        "task transcript persisted: {task_assistant}"
    );
    let goal_row: String = conn
        .query_row(
            "SELECT content FROM messages WHERE session_id=?1 AND role='user' ORDER BY id ASC LIMIT 1",
            rusqlite::params![owner_id],
            |r| r.get(0),
        )
        .unwrap_or_default();
    assert_eq!(goal_row, "Write the release report");

    // 5. Reusing the Close conversation (without --new) picks the same one.
    let again = run_env(&home, &data, &cwd, &["close"]);
    assert!(again.status.success(), "close (open) failed: {}", stderr(&again));
    assert_eq!(
        stdout(&again).trim(),
        owner_id,
        "without --new the latest Close conversation is reused"
    );
}

#[test]
fn close_item_stop_all_stops_long_running_local_task() {
    let home = unique_dir("stop-home");
    let data = unique_dir("stop-data");
    let cwd = unique_dir("stop-cwd");
    let cache = unique_dir("stop-cache");
    let mock = start_mock(5000);
    std::fs::write(
        home.join("config.toml"),
        config_for(&mock.base, cache.to_str().unwrap()),
    )
    .unwrap();

    // A real long-running Close run in another process (waits for its tasks).
    let mut child = close_cmd(
        &home,
        &data,
        &cwd,
        &["close", "--new", "LONG_TASK run forever", "--wait"],
    )
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .expect("spawn long close run");

    // Wait until the worker's model request is in flight AND the row is running.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if mock.long_started.load(Ordering::SeqCst) {
            let running: i64 = rusqlite::Connection::open(db_path(&data))
                .ok()
                .and_then(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM item_tasks WHERE status='running'",
                        [],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            if running >= 1 {
                break;
            }
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("long-running local task never reached running state");
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Another CLI process stops every task of the item (no GUI involved).
    let items = item_list_json(&home, &data, &cwd);
    assert_eq!(items.len(), 1, "one item expected: {items:?}");
    let full_id = items[0]["id"].as_str().unwrap().to_string();
    let short: String = full_id.chars().take(8).collect();

    let stop = run_env(&home, &data, &cwd, &["item", "stop-all", &short, "--json"]);
    assert!(
        stop.status.success(),
        "item stop-all failed: stdout={} stderr={}",
        stdout(&stop),
        stderr(&stop)
    );
    let stop_json: serde_json::Value =
        serde_json::from_slice(&stop.stdout).expect("stop-all --json");
    assert_eq!(stop_json["ok"], true);
    assert_eq!(stop_json["stopped_count"], 1, "one task must be stopped: {stop_json}");

    // The running process observes the stop quickly (~100 ms poll + response)
    // and exits cleanly instead of hanging until the 5 s mock delay finishes
    // with a completed task.
    let exited = {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match child.try_wait().expect("try_wait") {
                Some(status) => break status,
                None if Instant::now() > deadline => {
                    let _ = child.kill();
                    panic!("long-running close process did not exit after stop-all");
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    };
    assert!(exited.success(), "stopped close run must exit 0: {exited:?}");

    let detail = item_show_json(&home, &data, &cwd, &short);
    let task = &detail["tasks"][0];
    assert_eq!(
        task["status"], "stopped",
        "row must be durably stopped: {detail}"
    );
    let result = task["result"].as_str().unwrap_or("");
    assert!(
        result.contains("Stopped by the user (stop all)") || result.contains("Stopped by the user"),
        "stopped note must be recorded: {result}"
    );
    assert!(
        !result.contains("LONG task finished"),
        "the stopped worker must not overwrite the row with a completed result: {result}"
    );
    assert!(
        mock.events.lock().unwrap().iter().any(|e| e == "worker_long"),
        "the long worker turn must have really been started"
    );
    assert!(
        !data.join("runtime.json").exists(),
        "no GUI runtime.json may exist for the local stop path"
    );
}

#[test]
fn item_dispatch_local_with_wait_and_stale_runtime_file() {
    let home = unique_dir("disp-home");
    let data = unique_dir("disp-data");
    let cwd = unique_dir("disp-cwd");
    let cache = unique_dir("disp-cache");
    let mock = start_mock(0);
    std::fs::write(
        home.join("config.toml"),
        config_for(&mock.base, cache.to_str().unwrap()),
    )
    .unwrap();
    // A stale runtime.json pointing at a dead port must fall back to the local
    // runtime instead of failing the dispatch.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    };
    std::fs::write(
        data.join("runtime.json"),
        format!("{{\"port\":{dead},\"token\":\"stale-token\",\"pid\":999999}}"),
    )
    .unwrap();

    let new = run_env(
        &home,
        &data,
        &cwd,
        &[
            "item",
            "new",
            "--title",
            "Dispatch item",
            "--goal",
            "Goal D",
            "--cwd",
            cwd.to_str().unwrap(),
        ],
    );
    assert!(
        new.status.success(),
        "item new failed: {}",
        stderr(&new)
    );
    let item_id = stdout(&new).trim().to_string();
    assert!(!item_id.is_empty());

    let disp = run_env(
        &home,
        &data,
        &cwd,
        &[
            "item",
            "dispatch",
            &item_id,
            "--title",
            "Do work",
            "--prompt",
            "extra instructions",
            "--wait",
        ],
    );
    assert!(
        disp.status.success(),
        "local item dispatch --wait failed: stdout={} stderr={}",
        stdout(&disp),
        stderr(&disp)
    );
    let disp_text = stdout(&disp);
    assert!(
        disp_text.contains("status: done"),
        "dispatch --wait must report the settled status: {disp_text}"
    );
    assert!(
        disp_text.contains("TASK_DONE_MARKER"),
        "dispatch --wait must print the task result: {disp_text}"
    );
    let detail = item_show_json(&home, &data, &cwd, &item_id);
    let task = &detail["tasks"][0];
    assert_eq!(task["status"], "done");
    assert_eq!(task["title"], "Do work");
    assert!(task["result"]
        .as_str()
        .unwrap_or("")
        .contains("TASK_DONE_MARKER"));
    assert!(
        mock.events.lock().unwrap().iter().any(|e| e == "worker"),
        "the dispatched task turn must have run through the model"
    );
}
