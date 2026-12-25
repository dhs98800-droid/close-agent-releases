//! v3.2 close sdk JSON-RPC runtime tests over real stdio.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-sdk-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Sdk {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
}

impl Drop for Sdk {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sdk {
    fn spawn(env: &[(String, String)], cwd: &std::path::PathBuf) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
        for key in [
            "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
            "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "DEEPSEEK_API_KEY",
            "OPENAI_API_KEY", "CLOSE_CODE_KEYRING",
        ] {
            cmd.env_remove(key);
        }
        cmd.arg("sdk")
            .current_dir(cwd)
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn close sdk");
        let stdin = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, reader }
    }
    fn send(&mut self, frame: Value) {
        let line = serde_json::to_string(&frame).unwrap();
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.write_all(b"\n").unwrap();
        self.stdin.flush().unwrap();
    }
    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("read sdk frame");
        assert!(!line.trim().is_empty(), "close sdk closed stdout");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad frame {line}: {e}"))
    }
    fn request(&mut self, id: i64, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "timed out waiting for response {id}");
            let f = self.recv();
            let done = f.get("id") == Some(&json!(id));
            got.push(f);
            if done {
                return (got.last().cloned().unwrap(), got);
            }
        }
    }
}

fn base_env() -> (Vec<(String, String)>, PathBuf) {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("cwd");
    let env = vec![
        ("CLOSE_CODE_HOME".to_string(), home.to_string_lossy().to_string()),
        ("CLOSE_CODE_DATA_DIR".to_string(), data.to_string_lossy().to_string()),
        ("CLOSE_CODE_KEYRING".to_string(), "memory".to_string()),
    ];
    (env, cwd)
}


/// TOML basic strings need their backslashes escaped: a Windows temp path is
/// full of them, and an unescaped one is a parse error ("invalid unicode
/// 8-digit hex code") that drops the whole config.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[test]
fn sdk_handshake_query_prompt_cwd_resume_and_shutdown() {
    let (env, cwd) = base_env();
    let mut sdk = Sdk::spawn(&env, &cwd);
    let (init, _) = sdk.request(1, "initialize", json!({"cwd": cwd, "provider": "mock", "model": "mock-model"}));
    assert_eq!(init["result"]["serverInfo"]["name"], "close-agent-sdk-runtime");
    assert!(init["result"]["serverInfo"]["version"].as_str().is_some_and(|v| !v.is_empty()));

    // Slash command through session/query returns a command execution.
    let (help, _) = sdk.request(2, "session/query", json!({
        "sessionId": "sdk-sess-1",
        "contentBlocks": [{"type": "text", "text": "/help"}]
    }));
    assert_eq!(help["result"]["kind"], "command", "{help}");
    assert_eq!(help["result"]["execution"]["result"]["kind"], "success", "{help}");
    assert!(help["result"]["execution"]["result"]["text"].as_str().unwrap_or("").contains("Commands:"));

    // Prompt enqueues a durable message and streams events until idle.
    sdk.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId": "sdk-sess-1",
        "contentBlocks": [{"type": "text", "text": "hello sdk"}]
    }}));
    let mut notifications = Vec::new();
    let mut prompt_receipt = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && prompt_receipt.is_none() {
        let f = sdk.recv();
        if f.get("id") == Some(&json!(3)) {
            prompt_receipt = Some(f);
        } else {
            notifications.push(f);
        }
    }
    let receipt = prompt_receipt.expect("session/prompt receipt");
    assert!(receipt["result"]["messageId"].as_str().is_some_and(|s| s.starts_with("msg_")), "{receipt}");

    // Collect until session.status idle after running.
    let mut saw_running = false;
    let mut saw_idle = false;
    let mut saw_event = false;
    let mut assistant_text = String::new();
    while Instant::now() < deadline && !saw_idle {
        let f = sdk.recv();
        notifications.push(f);
        for n in &notifications {
            if n.get("method") == Some(&json!("session.status")) {
                if n["params"]["status"] == "running" { saw_running = true; }
                if n["params"]["status"] == "idle" { saw_idle = true; }
            }
            if n.get("method") == Some(&json!("session.event")) {
                saw_event = true;
                let ev = &n["params"]["event"];
                if ev["type"] == "assistant/message" {
                    if let Some(content) = ev["message"]["content"].as_array() {
                        for b in content {
                            if b["type"] == "text" {
                                assistant_text.push_str(b["text"].as_str().unwrap_or(""));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(saw_running, "missing running status: {notifications:?}");
    assert!(saw_idle, "missing idle status");
    assert!(saw_event);
    assert!(assistant_text.contains("[Mock]"), "assistant text: {assistant_text:?}");

    // session/wait on a settled session returns at once; unknown session errors.
    let (wait, _) = sdk.request(4, "session/wait", json!({"sessionId": "sdk-sess-1"}));
    assert!(wait.get("result").is_some(), "{wait}");
    let (wait_missing, _) = sdk.request(5, "session/wait", json!({"sessionId": "ghost"}));
    assert_eq!(wait_missing["error"]["code"], -32602);

    // Working directory get/set + recovery.
    let (get0, _) = sdk.request(6, "session/working-directory/get", json!({"sessionId": "sdk-sess-1"}));
    assert_eq!(PathBuf::from(get0["result"]["cwd"].as_str().unwrap()), cwd.canonicalize().unwrap());
    let sub = cwd.join("subdir");
    std::fs::create_dir_all(&sub).unwrap();
    let (set, _) = sdk.request(7, "session/working-directory/set", json!({"sessionId": "sdk-sess-1", "path": "subdir"}));
    assert_eq!(PathBuf::from(set["result"]["cwd"].as_str().unwrap()), sub.canonicalize().unwrap());
    let (get1, _) = sdk.request(8, "session/working-directory/get", json!({"sessionId": "sdk-sess-1"}));
    assert_eq!(PathBuf::from(get1["result"]["cwd"].as_str().unwrap()), sub.canonicalize().unwrap());
    let (set_bad, _) = sdk.request(9, "session/working-directory/set", json!({"sessionId": "sdk-sess-1", "path": "nope"}));
    assert_eq!(set_bad["error"]["code"], -32602);

    // Resume rejects an unknown persisted session.
    let (resume_bad, _) = sdk.request(10, "session/resume", json!({"sessionId": "no-such-session"}));
    assert_eq!(resume_bad["error"]["code"], -32602);

    // Unsupported content and unknown method.
    let (img, _) = sdk.request(11, "session/prompt", json!({
        "sessionId": "sdk-sess-1",
        "contentBlocks": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}]
    }));
    assert_eq!(img["error"]["code"], -32602);
    let (unknown, _) = sdk.request(12, "session/teleport", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);

    // Shutdown responds and the process exits cleanly.
    let (shutdown, _) = sdk.request(13, "shutdown", json!({}));
    assert!(shutdown.get("result").is_some(), "{shutdown}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = sdk.child.try_wait().unwrap() {
            break Some(st);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    assert!(status.is_some_and(|s| s.success()), "close sdk must exit 0 after shutdown");
}

fn write_chunk(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes());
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

fn respond_sse(stream: &mut TcpStream, payload: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    write_chunk(stream, &format!("data: {payload}\n\n"));
    write_chunk(stream, "data: [DONE]\n\n");
    let _ = stream.write_all(b"0\r\n\r\n");
}

fn fake_tool_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = read_request(&mut s);
            // First call: model asks to delete a file (high risk -> approval).
            // Later calls: final answer.
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            let call = CALLS.fetch_add(1, Ordering::SeqCst);
            let payload = if call == 0 {
                json!({
                    "id": "c", "object": "chat.completion", "created": 1, "model": "fake",
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "tool_calls": [{
                                "index": 0, "id": "call-del-1", "type": "function",
                                "function": {"name": "delete_file", "arguments": "{\"path\":\"victim.txt\"}"}
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
                .to_string()
            } else {
                json!({
                    "id": "c", "object": "chat.completion", "created": 1, "model": "fake",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": "deleted it [DONE]"}, "finish_reason": "stop"}]
                })
                .to_string()
            };
            respond_sse(&mut s, &payload);
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

#[test]
fn sdk_approval_request_round_trip_controls_a_high_risk_tool() {
    let home = unique_dir("approval-home");
    let data = unique_dir("approval-data");
    let cwd = unique_dir("approval-cwd");
    let cache = unique_dir("approval-cache");
    let base = fake_tool_server();
    let cfg = format!(
        r#"providers = []
[model]
provider = "custom"
base_url = "{base}"
api_key = "test-key"
model_name = "stub"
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
intercept = "smart"
judge_enabled = false
sandbox = "workspace"
"#,
        toml_escape(&cache.display().to_string())
    );
    std::fs::write(home.join("config.toml"), cfg).unwrap();
    let victim = cwd.join("victim.txt");
    std::fs::write(&victim, "to be deleted\n").unwrap();
    let env = vec![
        ("CLOSE_CODE_HOME".to_string(), home.to_string_lossy().to_string()),
        ("CLOSE_CODE_DATA_DIR".to_string(), data.to_string_lossy().to_string()),
        ("CLOSE_CODE_KEYRING".to_string(), "memory".to_string()),
    ];
    let mut sdk = Sdk::spawn(&env, &cwd);
    let (init, _) = sdk.request(1, "initialize", json!({
        "cwd": cwd, "provider": "user-model", "model": "stub", "approvalRequests": true
    }));
    assert!(init.get("result").is_some(), "{init}");
    sdk.send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{
        "sessionId": "approval-sess",
        "contentBlocks": [{"type":"text","text":"delete victim.txt"}]
    }}));
    let seen_approvals: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut saw_idle = false;
    let mut finished = false;
    while Instant::now() < deadline && !finished {
        let f = sdk.recv();
        if f.get("method") == Some(&json!("approval/request")) {
            seen_approvals.lock().unwrap().push(f["params"].clone());
            let req_id = f["id"].clone();
            sdk.send(json!({"jsonrpc":"2.0","id":req_id,"result":{"outcome":"allowed-once"}}));
            continue;
        }
        if f.get("method") == Some(&json!("session.status")) && f["params"]["status"] == "idle" {
            saw_idle = true;
        }
        if f.get("method") == Some(&json!("session.event")) {
            let ev = &f["params"]["event"];
            if ev["type"] == "turn/finished" && ev["turnId"].is_string() {
                finished = true;
            }
            if ev["type"] == "turn/error" {
                panic!("turn failed: {ev}");
            }
        }
    }
    assert!(saw_idle || finished, "turn must finish");
    let approvals = seen_approvals.lock().unwrap().clone();
    assert!(!approvals.is_empty(), "the SDK client must receive approval/request");
    assert_eq!(approvals[0]["toolName"], "delete_file", "{approvals:?}");
    assert_eq!(approvals[0]["sessionId"], "approval-sess");
    assert!(approvals[0]["callId"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(!victim.exists(), "an allowed-once approval must let delete_file remove the victim");
}
