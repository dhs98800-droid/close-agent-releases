//! v3.0.6 (D-02) - does a STOPPED terminal turn survive in the conversation?
//!
//! This test drives the shipping binary, not a helper: a real `close ask
//! --session <id>` turn against a scripted OpenAI-compatible endpoint, real
//! tools, real SIGINT, and then the real sqlite file the app reads.
//!
//! It exists because 3.0.5 wrote the whole turn at the end of the run, so a
//! Ctrl-C left the conversation with ZERO messages: the user's own message, the
//! tool results and the partial answer all died with the process. A test that
//! asserts on a new function would pass on a tree where the bug is still live,
//! so the assertion here is on the database contents after a real interrupt.
//!
//! On the 3.0.5 tree this fails at the very first assertion (no rows at all);
//! it passes once the user row, the tool row and a marked partial answer are
//! written as the turn progresses.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
// Platform-gated item by item as well as crate-wide: the audit gate accepts a
// cfg on the construct, and being explicit about it here is what keeps the
// "0 unguarded platform APIs" number honest rather than relying on a reader
// noticing the crate-level attribute.
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The same shape the scenario bench writes: the real config parser runs, so a
/// missing field fails here instead of quietly falling back to defaults.
const CONFIG: &str = r#"providers = []

[kernel]
max_tasks = 1000
mem_limit_mb = 64

[runtime]
log_level = "warn"
cache_dir = "{cache}"
workers = 2

[plugins]
builtin_paths = []
user_paths = []
auto_load = false

[net]
mode = "log"
allow = []
allow_local = true

[model]
provider = "custom"
base_url = "{base_url}"
api_key = "stub-key-not-a-secret"
model_name = "stub-model"
vision_enabled = false
autonomy_level = "full"
trust_mode = true

[tools]
sandbox = "workspace"
intercept = "off"
judge_enabled = false
timeout_secs = 300
"#;

/// One SSE chunk, framed as Transfer-Encoding: chunked.
fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
}

fn respond_sse(stream: &mut TcpStream, payload: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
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
            return Some(String::from_utf8_lossy(&buf[start..]).to_string());
        }
    }
}

fn tool_call_payload(id: &str, name: &str, args: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"tool_calls\":[{{\"index\":0,\"id\":\"{id}\",\"type\":\"function\",\"function\":{{\"name\":\"{name}\",\"arguments\":{args_json}}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}",
        args_json = serde_json::to_string(args).unwrap(),
    )
}

fn text_payload(text: &str) -> String {
    format!(
        "{{\"id\":\"chatcmpl\",\"object\":\"chat.completion\",\"created\":1,\"model\":\"fake\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{body}}},\"finish_reason\":\"stop\"}}]}}",
        body = serde_json::to_string(text).unwrap(),
    )
}

/// A scripted endpoint: request 1 reads a file, request 2 starts a long shell
/// command (the moment the test interrupts), later requests just answer.
fn spawn_scripted_model(seen: Arc<AtomicUsize>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let port = listener.local_addr().expect("local addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            if read_request(&mut stream).is_none() {
                continue;
            }
            let n = seen.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => respond_sse(
                    &mut stream,
                    &tool_call_payload("call-read", "read_file", "{\"path\":\"src/lib.rs\"}"),
                ),
                // The long one. `touch` is the test's own synchronisation point,
                // so the interrupt lands while this tool is running on BOTH
                // trees (the fixed one and the one being proven fixed).
                1 => respond_sse(
                    &mut stream,
                    &tool_call_payload(
                        "call-shell",
                        "run_shell",
                        "{\"command\":\"touch .started && sleep 30\"}",
                    ),
                ),
                _ => respond_sse(&mut stream, &text_payload("stopped.\n[DONE]")),
            }
        }
    });
    port
}

fn wait_for(path: &std::path::Path, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[cfg(unix)]
fn signal_group(child: &Child, signal: i32) {
    // The child is its own session leader (setsid in pre_exec), so its pid is
    // its process-group id and the negative pid reaches the whole group - which
    // is what a terminal's Ctrl-C does.
    unsafe {
        libc::kill(-(child.id() as i32), signal);
    }
}

fn read_rows(db_path: &std::path::Path, session: &str) -> Vec<(String, String)> {
    let db = close_gui::db::Db::open_at(&db_path.to_path_buf()).expect("open the app database");
    db.list_messages(session)
        .map(|rows| {
            rows.into_iter()
                .map(|r| (r.role, r.content))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
#[test]
fn an_interrupted_turn_keeps_its_user_message_tool_results_and_partial_answer() {
    let root = std::env::temp_dir().join(format!("close_interrupt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let data = root.join("data");
    let repo = root.join("repo");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&data).expect("data");
    std::fs::create_dir_all(repo.join("src")).expect("fixture src");
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub fn total(values: &[i32]) -> i32 {\n    let mut sum = 0;\n    for v in values {\n        sum -= *v;\n    }\n    sum\n}\n",
    )
    .expect("fixture file");

    let seen = Arc::new(AtomicUsize::new(0));
    let port = spawn_scripted_model(seen.clone());
    std::fs::write(
        home.join("config.toml"),
        CONFIG
            .replace("{base_url}", &format!("http://127.0.0.1:{port}"))
            .replace(
                "{cache}",
                &data.join("cache").display().to_string().replace('\\', "\\\\"),
            ),
    )
    .expect("config");

    let bin = env!("CARGO_BIN_EXE_close");
    let mut envs: Vec<(String, String)> = Vec::new();
    for (k, v) in std::env::vars() {
        if k == "CLOSE_CODE_API_KEY" || k == "OPENAI_API_KEY" || k == "DEEPSEEK_API_KEY" {
            continue;
        }
        envs.push((k, v));
    }
    envs.push(("CLOSE_CODE_HOME".into(), home.display().to_string()));
    envs.push(("CLOSE_CODE_DATA_DIR".into(), data.display().to_string()));
    envs.push(("HOME".into(), home.display().to_string()));
    envs.push(("NO_COLOR".into(), "1".into()));
    envs.push(("TERM".into(), "dumb".into()));

    let new_session = Command::new(bin)
        .args(["session", "new", "--title", "interrupt-test"])
        .current_dir(&repo)
        .envs(envs.clone())
        .output()
        .expect("run session new");
    let created = String::from_utf8_lossy(&new_session.stdout).to_string();
    let id = created
        .lines()
        .find_map(|l| l.split("id:").nth(1))
        .map(|s| s.trim().to_string())
        .expect("session new must print an id");

    let mut command = Command::new(bin);
    command
        .args([
            "ask",
            "Look at src/lib.rs, then run the long test.",
            "--session",
            &id,
            "--model",
            "stub-model",
            "--steps",
            "6",
            "--trace",
        ])
        .current_dir(&repo)
        .envs(envs)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `setsid` makes the child its own session leader, so the test can signal
    // the whole group exactly like a terminal's Ctrl-C does. Both the call to
    // pre_exec and the setsid inside it are unsafe by signature; nothing here
    // touches memory, and the closure runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("start the turn");

    // The shell tool creates `.started` as its first action; when that file is
    // there, the second tool is really running and the interrupt has something
    // to interrupt.
    let running = wait_for(&repo.join(".started"), Duration::from_secs(60));
    if !running {
        let _ = child.kill();
        let out = child.wait_with_output().expect("reap");
        panic!(
            "the long shell tool never started, so there was nothing to interrupt\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Exactly what Ctrl-C does: SIGINT to the foreground process group.
    signal_group(&child, libc::SIGINT);
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait().expect("poll the child") {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => {
                signal_group(&child, libc::SIGKILL);
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    let db_path = data.join("close.db");
    let rows = read_rows(&db_path, &id);
    let roles: Vec<&str> = rows.iter().map(|(r, _)| r.as_str()).collect();
    let _ = &roles;
    let dump = format!("turn exit={status:?} rows={rows:#?}");

    assert!(
        rows.iter().any(|(role, _)| role == "user"),
        "the user's own message must survive an interrupt: {dump}"
    );
    assert!(
        rows.iter().any(|(role, _)| role == "tool"),
        "the tool results generated before the interrupt must survive: {dump}"
    );
    let assistant: Vec<&String> = rows
        .iter()
        .filter(|(role, _)| role == "assistant")
        .map(|(_, content)| content)
        .collect();
    assert_eq!(
        assistant.len(),
        1,
        "one assistant row for one turn - the interrupted turn must not be written twice: {dump}"
    );
    assert!(
        assistant[0].contains("[interrupted before the turn finished]"),
        "a half answer must not be stored as if the turn had finished: {dump}"
    );
    let _ = std::fs::remove_dir_all(&root);
}