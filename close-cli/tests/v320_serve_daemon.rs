//! v3.2 close serve daemon end-to-end tests over real TCP.
//!
//! Covers HTTP health probes, the auth + hello boundary, ping/pong, session
//! creation, submit/cancel/resume with event replay, FIFO queuing, and
//! cross-process queue recovery after an abrupt daemon kill.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-serve-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
        "DEEPSEEK_API_KEY", "OPENAI_API_KEY", "CLOSE_SERVE_TOKEN",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1");
}

#[derive(Clone)]
struct Env {
    home: PathBuf,
    data: PathBuf,
    cwd: PathBuf,
    state: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        Self {
            home: unique_dir(&format!("{tag}-home")),
            data: unique_dir(&format!("{tag}-data")),
            cwd: unique_dir(&format!("{tag}-cwd")),
            state: unique_dir(&format!("{tag}-state")),
        }
    }
    fn write_config(&self, base_url: &str) {
        let cache = unique_dir("cfg-cache");
        let cfg = format!(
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
sandbox = "danger"
"#,
            cache = cache.display().to_string().replace('\\', "\\\\")
        );
        std::fs::write(self.home.join("config.toml"), cfg).unwrap();
    }
}

struct Daemon {
    child: Child,
    port: u16,
    _env: Env,
}

impl Daemon {
    fn spawn(env: Env, token: &str, extra: &[&str]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
        clean(&mut cmd);
        cmd.args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--state-dir",
            env.state.to_str().unwrap(),
            "--cwd",
            env.cwd.to_str().unwrap(),
        ]);
        cmd.args(extra);
        cmd.env("CLOSE_CODE_HOME", &env.home)
            .env("CLOSE_CODE_DATA_DIR", &env.data)
            .env("CLOSE_CODE_KEYRING", "memory")
            .env("CLOSE_SERVE_TOKEN", token)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn close serve");
        let stdout = child.stdout.take().expect("stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("startup line");
        let port = line
            .split("listening on 127.0.0.1:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("could not parse daemon port from {line:?}"));
        Self { child, port, _env: env }
    }

    fn tcp(&self, token: &str) -> Conn {
        conn_auth(self.port, token)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Conn {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Conn {
    fn raw(port: u16) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect daemon");
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(Duration::from_secs(20))).ok();
        let r = stream.try_clone().unwrap();
        Self { stream, reader: BufReader::new(r) }
    }
    fn send(&mut self, value: &Value) {
        let line = serde_json::to_string(value).unwrap();
        self.stream.write_all(line.as_bytes()).unwrap();
        self.stream.write_all(b"\n").unwrap();
        self.stream.flush().unwrap();
    }
    fn try_recv(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => {
                let t = line.trim();
                if t.is_empty() {
                    return self.try_recv();
                }
                Some(serde_json::from_str(t).unwrap_or_else(|e| panic!("bad frame {t}: {e}")))
            }
            Err(_) => None,
        }
    }
    fn recv(&mut self) -> Value {
        self.try_recv().expect("connection closed while waiting for a frame")
    }
    fn recv_until(&mut self, pred: impl Fn(&Value) -> bool) -> (Value, Vec<Value>) {
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "timed out; got {got:?}");
            let frame = self.recv();
            let done = pred(&frame);
            got.push(frame);
            if done {
                let last = got.last().cloned().unwrap();
                return (last, got);
            }
        }
    }
}

fn conn_auth(port: u16, token: &str) -> Conn {
    let mut c = Conn::raw(port);
    c.send(&json!({"type":"authenticate","id":"auth-1","token":token}));
    let (_ack, _) = c.recv_until(|f| f.get("request_id") == Some(&json!("auth-1")));
    c.send(&json!({"type":"hello","id":"hello-1","protocol_version":"1.2"}));
    let (ack, _) = c.recv_until(|f| f.get("type") == Some(&json!("hello_ack")));
    assert_eq!(ack["protocol_version"], "1.2", "{ack}");
    c
}

fn http_get(port: u16, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect http");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let status = raw
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (status, body)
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
    json!({
        "id": "chatcmpl",
        "object": "chat.completion",
        "created": 1,
        "model": "fake",
        "choices": [{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":"stop"}]
    })
    .to_string()
}

/// Slow SSE endpoint: delays `delay` before answering each request.
fn slow_server(delay: Duration) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits2 = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = read_request(&mut s);
            hits2.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(delay);
            respond_sse(&mut s, &text_payload("slow done\n[DONE]"));
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), hits)
}

#[test]
fn serve_health_auth_boundary_and_turn_round_trip() {
    let env = Env::new("basic");
    let token = "tok-serve-basic-123";
    let daemon = Daemon::spawn(env.clone(), token, &["--provider", "mock", "--model", "mock-model"]);

    // Health probes (no auth, no secrets).
    let (status, body) = http_get(daemon.port, "/healthz");
    assert_eq!(status, 200, "health body: {body}");
    let health: Value = serde_json::from_str(&body).expect("health json");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "close-serve");
    assert_eq!(health["protocol"], "1.2");
    assert!(health["pid"].as_u64().is_some());
    assert!(health["queue_depth"].as_u64().is_some());
    let (status, body) = http_get(daemon.port, "/readyz");
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["status"], "ready");
    let (status, _) = http_get(daemon.port, "/nope");
    assert_eq!(status, 404);

    // Auth boundary: hello before authenticate is refused; wrong token refused.
    let mut raw = Conn::raw(daemon.port);
    raw.send(&json!({"type":"hello","id":"h0","protocol_version":"1.2"}));
    let (err, _) = raw.recv_until(|f| f.get("type") == Some(&json!("error")));
    assert_eq!(err["code"], "unauthorized", "{err}");
    assert_eq!(err["request_id"], "h0");
    raw.send(&json!({"type":"authenticate","id":"a0","token":"wrong"}));
    let (err, _) = raw.recv_until(|f| f.get("request_id") == Some(&json!("a0")));
    assert_eq!(err["code"], "unauthorized");
    // Third failure (hello + two bad tokens) closes the connection.
    raw.send(&json!({"type":"authenticate","id":"a1","token":"wrong"}));
    let _ = raw.recv_until(|f| f.get("request_id") == Some(&json!("a1")));
    assert!(raw.try_recv().is_none(), "connection must close after three auth failures");

    let mut c = conn_auth(daemon.port, token);
    // hello_ack (consumed) advertised capabilities.
    // Ping -> Pong.
    c.send(&json!({"type":"ping","id":"p1"}));
    let (pong, _) = c.recv_until(|f| f.get("type") == Some(&json!("pong")));
    assert_eq!(pong["status"], "ok");
    assert_eq!(pong["protocol_version"], "1.2");
    assert!(pong["version"].as_str().is_some_and(|v| !v.is_empty()));
    assert!(pong["queue_depth"].as_u64().unwrap_or(9) == 0);

    // Create session.
    c.send(&json!({"type":"create_session","id":"cs1","session_id":"sess-basic","title":"Basic"}));
    let (created, _) = c.recv_until(|f| f.get("type") == Some(&json!("session_created")));
    assert_eq!(created["session_id"], "sess-basic");
    assert_eq!(created["title"], "Basic");
    assert!(created["created_at"].as_str().is_some_and(|s| !s.is_empty()));

    // Submit turn and observe ordered events.
    c.send(&json!({"type":"submit_turn","id":"st1","session_id":"sess-basic","turn_id":"turn-basic-1","prompt":"hello daemon"}));
    let (fin, got) = c.recv_until(|f| f.get("turn_id") == Some(&json!("turn-basic-1")) && f.get("type") == Some(&json!("turn_finished")));
    assert_eq!(fin["reason"], "completed", "{fin}");
    let seqs: Vec<u64> = got
        .iter()
        .filter(|f| f.get("turn_id") == Some(&json!("turn-basic-1")))
        .filter_map(|f| f["seq"].as_u64())
        .collect();
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(seqs, sorted, "turn events must arrive in strictly increasing seq: {got:?}");
    assert!(got.iter().any(|f| f["type"] == "command_ack" && f["command"] == "submit_turn" && f["turn_id"] == "turn-basic-1"), "{got:?}");
    let started = got.iter().find(|f| f["type"] == "turn_started").expect("turn_started");
    assert_eq!(started["seq"], 1);
    let text: String = got.iter().filter(|f| f["type"] == "message_delta").filter_map(|f| f["text"].as_str()).collect();
    assert!(text.contains("[Mock]"), "delta text: {text:?}");
    // The answer is durable in close.db (messages persisted by the shared engine).
    let db_bytes = std::fs::read(env.data.join("close.db")).unwrap_or_default();
    assert!(!db_bytes.is_empty());

    // Idempotent resubmit of the same turn id.
    c.send(&json!({"type":"submit_turn","id":"st2","session_id":"sess-basic","turn_id":"turn-basic-1","prompt":"dup"}));
    let (ack, _) = c.recv_until(|f| f.get("request_id") == Some(&json!("st2")));
    assert_eq!(ack["type"], "command_ack");
    assert_eq!(ack["duplicate"], true);

    // Resume from seq 2 on a fresh connection replays only later seqs and the terminal.
    let mut c2 = conn_auth(daemon.port, token);
    c2.send(&json!({"type":"resume","id":"rs1","session":"sess-basic","turn_id":"turn-basic-1","from_seq":2}));
    let (last, replayed) = c2.recv_until(|f| f.get("type") == Some(&json!("turn_finished")) && f.get("turn_id") == Some(&json!("turn-basic-1")));
    assert_eq!(last["reason"], "completed");
    let replayed_seqs: Vec<u64> = replayed.iter().filter_map(|f| f["seq"].as_u64()).collect();
    assert!(replayed_seqs.iter().all(|s| *s > 2), "from_seq must skip <=2: {replayed_seqs:?}");
    assert!(replayed_seqs.contains(&last["seq"].as_u64().unwrap()));

    // List sessions reports the durable session and its cwd.
    c2.send(&json!({"type":"list_sessions","id":"ls1"}));
    let (list, _) = c2.recv_until(|f| f.get("type") == Some(&json!("session_list")));
    let row = list["sessions"].as_array().unwrap().iter().find(|s| s["session_id"] == "sess-basic").expect("session listed");
    assert_eq!(row["title"], "Basic");
    assert_eq!(row["running"], false);
    assert_eq!(row["queued"], 0);
    assert!(row["cwd"].as_str().is_some_and(|c| !c.is_empty()));

    // Unknown turn errors with stable codes.
    c2.send(&json!({"type":"resume","id":"rs2","turn_id":"missing-turn","from_seq":0}));
    let (err, _) = c2.recv_until(|f| f.get("request_id") == Some(&json!("rs2")));
    assert_eq!(err["code"], "unknown_turn");
    c2.send(&json!({"type":"cancel_turn","id":"ct-missing","turn_id":"missing-turn"}));
    let (err, _) = c2.recv_until(|f| f.get("request_id") == Some(&json!("ct-missing")));
    assert_eq!(err["code"], "unknown_turn");

    // Graceful shutdown: ack then exit, state file removed.
    c2.send(&json!({"type":"shutdown","id":"sd1"}));
    let (ack, _) = c2.recv_until(|f| f.get("request_id") == Some(&json!("sd1")));
    assert_eq!(ack["command"], "shutdown");
    let mut daemon = daemon;
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = daemon.child.try_wait().unwrap() {
            break Some(st);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.is_some(), "daemon must exit after shutdown");
    assert!(!env.state.join("serve.json").exists(), "serve.json removed on clean exit");
}

#[test]
fn serve_cancel_queued_turn_emits_cancelled_terminal() {
    let env = Env::new("cancel");
    let (base, _hits) = slow_server(Duration::from_secs(3));
    env.write_config(&base);
    let token = "tok-serve-cancel";
    let daemon = Daemon::spawn(env, token, &[]);
    let mut c = daemon.tcp(token);
    c.send(&json!({"type":"create_session","id":"cs","session_id":"sess-cancel","title":"Cancel"}));
    let _ = c.recv_until(|f| f.get("type") == Some(&json!("session_created")));
    c.send(&json!({"type":"submit_turn","id":"s1","session_id":"sess-cancel","turn_id":"slow-1","prompt":"first"}));
    let (_started, _) = c.recv_until(|f| f.get("turn_id") == Some(&json!("slow-1")) && f.get("type") == Some(&json!("turn_started")));
    c.send(&json!({"type":"submit_turn","id":"s2","session_id":"sess-cancel","turn_id":"queued-2","prompt":"second"}));
    let (ack, _) = c.recv_until(|f| f.get("request_id") == Some(&json!("s2")));
    assert_eq!(ack["type"], "command_ack");
    assert_eq!(ack["turn_id"], "queued-2");
    // Queue depth reflects the waiting turn while the first runs.
    let mut probe = daemon.tcp(token);
    probe.send(&json!({"type":"ping","id":"p"}));
    let (pong, _) = probe.recv_until(|f| f.get("type") == Some(&json!("pong")));
    assert_eq!(pong["queue_depth"], 1, "{pong}");

    c.send(&json!({"type":"cancel_turn","id":"c2","turn_id":"queued-2","reason":"user changed mind"}));
    let (fin, got) = c.recv_until(|f| f.get("turn_id") == Some(&json!("queued-2")) && f.get("type") == Some(&json!("turn_finished")));
    assert_eq!(fin["reason"], "cancelled");
    assert_eq!(fin["detail"], "user changed mind");
    assert_eq!(fin["seq"], 1);
    assert!(got.iter().any(|f| f["type"] == "command_ack" && f["request_id"] == "c2" && f["duplicate"] == false));
    // The running turn can be cancelled too (ack, not duplicate).
    c.send(&json!({"type":"cancel_turn","id":"c1","turn_id":"slow-1"}));
    let (ack, _) = c.recv_until(|f| f.get("request_id") == Some(&json!("c1")));
    assert_eq!(ack["type"], "command_ack");
    assert_eq!(ack["duplicate"], false);
}

#[test]
fn serve_queue_recovers_across_process_restart_and_interrupted_turn_is_terminal() {
    let env = Env::new("recover");
    let (base, hits) = slow_server(Duration::from_secs(4));
    env.write_config(&base);
    let token = "tok-serve-recover";
    {
        let daemon = Daemon::spawn(env_ref(&env), token, &[]);
        let mut c = daemon.tcp(token);
        c.send(&json!({"type":"create_session","id":"cs","session_id":"sess-recover","title":"Recover"}));
        let _ = c.recv_until(|f| f.get("type") == Some(&json!("session_created")));
        c.send(&json!({"type":"submit_turn","id":"s1","session_id":"sess-recover","turn_id":"run-1","prompt":"will be interrupted"}));
        let _ = c.recv_until(|f| f.get("turn_id") == Some(&json!("run-1")) && f.get("type") == Some(&json!("turn_started")));
        c.send(&json!({"type":"submit_turn","id":"s2","session_id":"sess-recover","turn_id":"queued-2","prompt":"survives restart"}));
        let (ack, _) = c.recv_until(|f| f.get("request_id") == Some(&json!("s2")));
        assert_eq!(ack["type"], "command_ack");
        assert_eq!(ack["duplicate"], false);
        // Wait until the slow provider really received the running turn's request.
        let wait = Instant::now() + Duration::from_secs(15);
        while hits.load(Ordering::SeqCst) == 0 && Instant::now() < wait {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Abrupt death: the first turn is running, the second is queued.
        let mut daemon = daemon;
        let _ = daemon.child.kill();
        let _ = daemon.child.wait();
        drop(daemon);
        assert!(hits.load(Ordering::SeqCst) >= 1, "the slow provider must have been called");
    }
    // Give the killed daemon's socket a moment to release the port/DB.
    std::thread::sleep(Duration::from_millis(200));
    let env2 = Env {
        home: env.home.clone(),
        data: env.data.clone(),
        cwd: env.cwd.clone(),
        state: env.state.clone(),
    };
    // Restart with the mock provider so the recovered queued turn finishes fast.
    let daemon2 = Daemon::spawn(env2, token, &["--provider", "mock", "--model", "mock-model"]);
    // Resume the recovered queued turn: replay/live events flow on this conn.
    let mut c = daemon2.tcp(token);
    c.send(&json!({"type":"resume","id":"rq","session":"sess-recover","turn_id":"queued-2","from_seq":0}));
    let mut events: Vec<Value> = Vec::new();
    c.send(&json!({"type":"list_sessions","id":"ls"}));
    // Collect queued-2 events until its terminal (live or replayed).
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut finished = false;
    let mut list_seen = false;
    let stream = c.stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    while !finished && Instant::now() < deadline {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap_or(0);
        if n == 0 {
            break;
        }
        let Ok(frame) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if frame.get("type") == Some(&json!("session_list")) {
            list_seen = true;
        }
        if frame.get("turn_id") == Some(&json!("queued-2")) {
            events.push(frame.clone());
            if frame.get("type") == Some(&json!("turn_finished")) {
                finished = true;
            }
        }
    }
    assert!(finished, "queued turn must finish after restart; events={events:?} list_seen={list_seen}");
    let text: String = events.iter().filter(|f| f["type"] == "message_delta").filter_map(|f| f["text"].as_str()).collect();
    assert!(text.contains("[Mock]"), "recovered turn ran with the restarted provider: {text:?}");
    let reason = events.iter().find(|f| f["type"] == "turn_finished").unwrap()["reason"].clone();
    assert_eq!(reason, "completed");

    // The turn interrupted by the crash has a durable terminal replayable by a new client.
    let mut c3 = daemon2.tcp(token);
    c3.send(&json!({"type":"resume","id":"rr1","session":"sess-recover","turn_id":"run-1","from_seq":0}));
    let (last, replayed) = c3.recv_until(|f| f.get("turn_id") == Some(&json!("run-1")) && f.get("type") == Some(&json!("turn_finished")));
    assert_eq!(last["reason"], "error");
    assert_eq!(last["detail"], "daemon_restart");
    assert!(
        replayed.iter().any(|f| f["type"] == "error" && f["code"] == "daemon_restart"),
        "replay must include the daemon_restart error: {replayed:?}"
    );
    // List reports no running/queued leftovers.
    c3.send(&json!({"type":"list_sessions","id":"ls2"}));
    let (list, _) = c3.recv_until(|f| f.get("type") == Some(&json!("session_list")));
    let row = list["sessions"].as_array().unwrap().iter().find(|s| s["session_id"] == "sess-recover").unwrap();
    assert_eq!(row["running"], false);
    assert_eq!(row["queued"], 0);
}

fn env_ref(env: &Env) -> Env {
    Env {
        home: env.home.clone(),
        data: env.data.clone(),
        cwd: env.cwd.clone(),
        state: env.state.clone(),
    }
}
