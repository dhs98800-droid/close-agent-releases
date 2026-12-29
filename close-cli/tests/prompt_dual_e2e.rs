//! v5.2.0 end-to-end dual-prompt verification on the real `close` binary.
//!
//! Drives loopback HTTP requests and inspects the exact JSON bodies sent to
//! the model endpoint — not internal helper return values.

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-dual-520-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1");
}

fn run_env(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .output()
        .expect("run close")
}

fn config_for(base_url: &str, cache: &str) -> String {
    format!(
        "providers = []\n\n[model]\nprovider = \"custom\"\nbase_url = \"{base_url}\"\napi_key = \"test-key\"\nmodel_name = \"stub-model\"\n\n[kernel]\nmax_tasks = 10\nmem_limit_mb = 64\n\n[runtime]\nlog_level = \"warn\"\ncache_dir = \"{cache}\"\nworkers = 2\n\n[plugins]\nbuiltin_paths = []\nuser_paths = []\nauto_load = false\n\n[tools]\nintercept = \"off\"\njudge_enabled = false\nsandbox = \"workspace\"\n"
    )
}

fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
}

fn respond_sse_chunks(stream: &mut TcpStream, payloads: &[String]) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    for p in payloads {
        write_chunk(stream, &format!("data: {p}\n\n"));
    }
    write_chunk(stream, "data: [DONE]\n\n");
    let _ = stream.write_all(b"0\r\n\r\n");
}

fn text_payload(text: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl", "object": "chat.completion", "created": 1, "model": "stub",
        "choices": [{ "index": 0, "delta": { "role": "assistant", "content": text }, "finish_reason": "stop" }]
    }).to_string()
}

fn tool_call_chunks(name: &str, args: &Value) -> Vec<String> {
    let args_str = serde_json::to_string(args).unwrap();
    vec![
        serde_json::json!({
            "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "call_1", "function": { "name": name, "arguments": args_str } }] } }]
        }).to_string(),
        serde_json::json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }).to_string(),
    ]
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 { return None; }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head.lines()
                .find_map(|l| {
                    let l = l.to_ascii_lowercase();
                    l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let start = pos + 4;
            while buf.len() < start + len {
                let n = stream.read(&mut tmp).ok()?;
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
            }
            return Some(String::from_utf8_lossy(&buf).to_string());
        }
    }
}

fn last_user_text(body: &Value) -> String {
    body["messages"].as_array().map(|arr| {
        arr.iter().rev()
            .find(|m| m["role"].as_str() == Some("user"))
            .map(|m| m["content"].as_str().unwrap_or("").to_string())
            .unwrap_or_default()
    }).unwrap_or_default()
}

fn count_tool_messages(body: &Value) -> usize {
    body["messages"].as_array().map(|arr| {
        arr.iter().filter(|m| m["role"].as_str() == Some("tool")).count()
    }).unwrap_or(0)
}

const FORBIDDEN_VERIFY_TEXT: &[&str] = &[
    "has not been verified at runtime",
    "Write the tests",
    "You wrote tests but have not run",
    "claimed done without verification evidence",
    "Continue working until the task is truly finished",
    "Done means verify",
    "Verification and Evidence",
    "a tick needs evidence",
];

fn assert_no_verify_text_in_bodies(bodies: &[Value]) {
    assert!(!bodies.is_empty(), "server must have received model requests");
    for b in bodies {
        let msgs = b["messages"].as_array().unwrap();
        for m in msgs {
            let content = m["content"].as_str().unwrap_or("").to_string();
            for bad in FORBIDDEN_VERIFY_TEXT {
                assert!(!content.contains(bad), "model request message contained {bad:?}: {content}");
            }
        }
    }
}

#[test]
fn artisan_without_self_check_lands_without_verify_nudge() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("ws");
    let cache = unique_dir("cache");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = bodies.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(raw) = read_request(&mut s) else { continue };
            let b = raw.split_once("\r\n\r\n").map(|(_, x)| x.to_string()).unwrap_or_default();
            let Ok(val) = serde_json::from_str::<Value>(&b) else { continue };
            let last_user = last_user_text(&val);
            let chunks: Vec<String> = if last_user.contains("ATELIER FRAME") {
                let plan = serde_json::json!({
                    "contracts": [{
                        "id": "c1",
                        "title": "Write out.txt",
                        "deliverable": "out.txt",
                        "prompt": "Create out.txt with text ok using apply_patch.",
                        "acceptance": {
                            "checks": [{ "command": "grep -q ok out.txt" }],
                            "write_scope": ["out.txt"],
                            "before": "n/a"
                        },
                        "attempt_limit": 2
                    }]
                });
                vec![text_payload(&serde_json::to_string(&plan).unwrap())]
            } else if last_user.contains("ATELIER FORGE") {
                if count_tool_messages(&val) == 0 {
                    tool_call_chunks("apply_patch", &serde_json::json!({
                        "patch": "*** Begin Patch\n*** Add File: out.txt\n+ok\n*** End Patch\n"
                    }))
                } else {
                    vec![text_payload("Report: wrote out.txt with ok.\n[DONE]")]
                }
            } else if last_user.contains("ATELIER PROVE") {
                let v = serde_json::json!({"verdict": "pass", "reason": "kernel check recorded pass", "evidence": ["grep -q ok out.txt exit 0"]});
                vec![text_payload(&format!("{}\n[DONE]", serde_json::to_string(&v).unwrap()))]
            } else if last_user.contains("ATELIER LAND") {
                vec![text_payload("Contract c1 landed.\n[DONE]")]
            } else {
                vec![text_payload("ok\n[DONE]")]
            };
            sink.lock().unwrap().push(val);
            respond_sse_chunks(&mut s, &chunks);
        }
    });

    let base = format!("http://127.0.0.1:{port}/v1");
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();

    let out = run_env(&home, &data, &cwd, &["super", "Write out.txt containing ok", "--json", "--rework", "2"]);
    let so = String::from_utf8_lossy(&out.stdout).to_string();
    let se = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "exit={:?}\nstdout={so}\nstderr={se}", out.status.code());
    let rec: Value = serde_json::from_str(&so).expect("super JSON output");
    assert_eq!(rec["engine"], "atelier", "{rec}");
    assert_eq!(rec["status"], "landed", "{rec}");
    assert_eq!(rec["verified"], 1, "kernel check landed it: {rec}");
    assert_eq!(rec["total"], 1, "{rec}");
    assert_eq!(std::fs::read_to_string(cwd.join("out.txt")).unwrap().trim(), "ok");

    let bodies = bodies.lock().unwrap();
    assert_no_verify_text_in_bodies(&bodies);

    let mut artisan_seen = 0usize;
    for b in bodies.iter() {
        let sys_all: String = b["messages"].as_array().unwrap().iter()
            .filter(|m| m["role"].as_str() == Some("system"))
            .map(|m| m["content"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        if sys_all.contains("ATELIER FORGE - Artisan role.") {
            artisan_seen += 1;
            assert!(sys_all.contains("# Atelier"));
            assert!(!sys_all.contains("ATELIER FRAME - Planner role."), "planner card leaked to artisan");
            assert!(!sys_all.contains("ATELIER PROVE - Inspector role."), "inspector card leaked");
            assert!(!sys_all.contains("ATELIER LAND - Clerk role."), "clerk card leaked");
            assert!(!sys_all.contains("# Close Agent (Normal Loop)"), "Set A leaked into Artisan system prompt");
            assert!(!sys_all.contains("BUILT-IN MANUAL"));
        }
        if sys_all.contains("ATELIER FRAME - Planner role.") {
            assert!(!sys_all.contains("ATELIER FORGE - Artisan role."));
            assert!(sys_all.contains("[STRUCTURED OUTPUT CONTRACT]"));
        }
    }
    assert!(artisan_seen >= 2, "expected artisan work turn + final report turn, got {artisan_seen}");
}

#[test]
fn normal_loop_two_step_request_has_no_forced_verify_or_plan_ledger_system() {
    let home = unique_dir("nhome");
    let data = unique_dir("ndata");
    let cwd = unique_dir("nws");
    let cache = unique_dir("ncache");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = bodies.clone();
    let seq = Arc::new(AtomicUsize::new(0));
    let seq_srv = seq.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(raw) = read_request(&mut s) else { continue };
            let b = raw.split_once("\r\n\r\n").map(|(_, x)| x.to_string()).unwrap_or_default();
            let Ok(val) = serde_json::from_str::<Value>(&b) else { continue };
            let n = seq_srv.fetch_add(1, Ordering::SeqCst);
            sink.lock().unwrap().push(val);
            let chunks: Vec<String> = match n {
                0 => tool_call_chunks("todo_write", &serde_json::json!({
                    "items": [{ "content": "write note file", "status": "completed" }]
                })),
                1 => tool_call_chunks("write_file", &serde_json::json!({
                    "path": "note.txt", "content": "hello charter"
                })),
                2 => vec![text_payload("Note written; preparing the summary without a marker.")],
                _ => vec![text_payload("Note note.txt written.\n[DONE]")],
            };
            respond_sse_chunks(&mut s, &chunks);
        }
    });

    let base = format!("http://127.0.0.1:{port}/v1");
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap())).unwrap();

    let out = run_env(&home, &data, &cwd, &["ask", "Write note.txt and tick the step"]);
    assert!(out.status.success(), "exit={:?}\nstdout={}\nstderr={}", out.status.code(), String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(cwd.join("note.txt")).unwrap(), "hello charter");

    let bodies = bodies.lock().unwrap();
    assert!(bodies.len() >= 4, "expected tool turns + nudge round, got {} requests", bodies.len());
    assert_no_verify_text_in_bodies(&bodies);

    let mut saw_todo_completed = false;
    for b in bodies.iter() {
        for m in b["messages"].as_array().unwrap() {
            let role = m["role"].as_str().unwrap_or("");
            let content = m["content"].as_str().unwrap_or("");
            if role == "system" {
                assert!(!content.contains("<plan-ledger"), "plan-ledger injected as system message: {content}");
            }
            if role == "tool" && content.contains("write note file") {
                assert!(content.contains("[x] write note file"), "todo completed stored as given: {content}");
                assert!(!content.contains("REFUSED"), "todo completion must not be refused: {content}");
                saw_todo_completed = true;
            }
        }
        let sys_all: String = b["messages"].as_array().unwrap().iter()
            .filter(|m| m["role"].as_str() == Some("system"))
            .map(|m| m["content"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(sys_all.contains("# Close Agent (Normal Loop)"), "Set A charter in system prompt");
        assert!(!sys_all.contains("You are one role in Atelier"), "Set B core never in Set A system prompt");
        assert!(!sys_all.contains("run -> verify") && !sys_all.contains("read -> apply_patch"));
    }
    assert!(saw_todo_completed, "todo_write tool result observed in subsequent model requests");
}
