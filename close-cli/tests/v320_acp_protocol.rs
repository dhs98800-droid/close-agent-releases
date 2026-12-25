//! v3.2 close acp Agent Client Protocol tests over real stdio JSON-RPC.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-acp-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Acp {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
    cwd: PathBuf,
    _home: PathBuf,
    _data: PathBuf,
}

impl Drop for Acp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Acp {
    fn spawn(provider: &str, model: &str, extra_env: &[(&str, String)]) -> Self {
        let home = unique_dir("home");
        let data = unique_dir("data");
        let cwd = unique_dir("cwd");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
        for key in [
            "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
            "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "DEEPSEEK_API_KEY",
            "OPENAI_API_KEY",
        ] {
            cmd.env_remove(key);
        }
        cmd.args([
            "acp",
            "--provider",
            provider,
            "--model",
            model,
            "--cwd",
            cwd.to_str().unwrap(),
        ])
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn close acp");
        let stdin = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, reader, cwd, _home: home, _data: data }
    }
    fn send(&mut self, frame: Value) {
        let line = serde_json::to_string(&frame).unwrap();
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.write_all(b"\n").unwrap();
        self.stdin.flush().unwrap();
    }
    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("read frame");
        assert!(!line.trim().is_empty(), "acp closed stdout unexpectedly");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad frame {line}: {e}"))
    }
    fn until(&mut self, pred: impl Fn(&Value) -> bool) -> (Value, Vec<Value>) {
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "timed out; got {got:?}");
            let f = self.recv();
            let done = pred(&f);
            got.push(f);
            if done {
                let last = got.last().cloned().unwrap();
                return (last, got);
            }
        }
    }
    fn request(&mut self, id: i64, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        self.until(|f| f.get("id") == Some(&json!(id)))
    }
}

fn write_config(home: &PathBuf, base: &str) {
    let cache = unique_dir("cache");
    let cfg = format!(
        r#"providers = []

[model]
provider = "custom"
base_url = "{base}"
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
"#,
        cache = cache.display().to_string().replace('\\', "\\\\")
    );
    std::fs::write(home.join("config.toml"), cfg).unwrap();
}

use std::path::Path;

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

/// SSE server: optional pause between first chunk and completion.
fn fake_server(pause: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = read_request(&mut s);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = s.write_all(head.as_bytes());
            write_chunk(&mut s, &format!("data: {}\n\n", text_payload("partial answer [DONE]")));
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
            write_chunk(&mut s, "data: [DONE]\n\n");
            let _ = s.write_all(b"0\r\n\r\n");
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

#[test]
fn acp_initialize_new_prompt_list_close_resume_and_config_options() {
    let mut acp = Acp::spawn("mock", "mock-model", &[]);
    let (init, _) = acp.request(1, "initialize", json!({"protocolVersion":1,"clientCapabilities":{}}));
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["agentInfo"]["name"], "close-agent-acp");
    assert_eq!(result["agentCapabilities"]["promptCapabilities"]["image"], false);
    assert_eq!(result["agentCapabilities"]["promptCapabilities"]["audio"], false);
    assert!(result["agentCapabilities"]["sessionCapabilities"]["close"].is_object());
    assert!(result["agentCapabilities"]["sessionCapabilities"]["list"].is_object());
    assert!(result["agentCapabilities"]["sessionCapabilities"]["resume"].is_object());
    assert_eq!(result["authMethods"], json!([]));

    acp.request(2, "authenticate", json!({"methodId":"none"}));

    let cwd_str = acp.cwd.to_string_lossy().to_string();
    let (new, _) = acp.request(3, "session/new", json!({"cwd": cwd_str, "mcpServers": []}));
    let sid = new["result"]["sessionId"].as_str().expect("sessionId").to_string();
    let options = new["result"]["configOptions"].as_array().expect("configOptions");
    assert!(options.iter().any(|o| o["id"] == "model" && o["type"] == "select"), "{options:?}");
    assert!(options.iter().any(|o| o["id"] == "reasoning_effort"), "{options:?}");

    // Active session is hidden from session/list.
    let (list0, _) = acp.request(4, "session/list", json!({"cwd": cwd_str}));
    assert!(list0["result"]["sessions"].as_array().unwrap().is_empty(), "{list0}");

    // Prompt runs a turn and streams session/update notifications.
    acp.send(json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"hello acp"}]}}));
    let (resp, got) = acp.until(|f| f.get("id") == Some(&json!(5)));
    assert_eq!(resp["result"]["stopReason"], "end_turn", "{resp}");
    let chunks: String = got
        .iter()
        .filter(|f| f.get("method") == Some(&json!("session/update")))
        .filter(|f| f["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|f| f["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(chunks.contains("[Mock]"), "streamed chunks: {chunks:?}");

    // set_config_option updates and validates.
    let (cfg, _) = acp.request(6, "session/set_config_option", json!({"sessionId": sid, "configId": "reasoning_effort", "value": "low"}));
    let opts = cfg["result"]["configOptions"].as_array().unwrap();
    let effort = opts.iter().find(|o| o["id"] == "reasoning_effort").unwrap();
    assert_eq!(effort["currentValue"], "low");
    let (bad, _) = acp.request(7, "session/set_config_option", json!({"sessionId": sid, "configId": "reasoning_effort", "value": "turbo"}));
    assert_eq!(bad["error"]["code"], -32602);
    let (bad_model, _) = acp.request(8, "session/set_config_option", json!({"sessionId": sid, "configId": "model", "value": "nope"}));
    assert_eq!(bad_model["error"]["code"], -32602);

    // Content admission errors.
    let (img, _) = acp.request(9, "session/prompt", json!({"sessionId": sid, "prompt":[{"type":"image","data":"AAAA","mimeType":"image/png"}]}));
    assert_eq!(img["error"]["code"], -32602);
    assert!(img["error"]["message"].as_str().unwrap_or("").contains("image"), "{img}");
    let (audio, _) = acp.request(10, "session/prompt", json!({"sessionId": sid, "prompt":[{"type":"audio","data":"AAAA","mimeType":"audio/wav"}]}));
    assert_eq!(audio["error"]["code"], -32602);
    let (empty, _) = acp.request(11, "session/prompt", json!({"sessionId": sid, "prompt":[{"type":"text","text":"   "}]}));
    assert_eq!(empty["error"]["code"], -32602);
    let (unknown, _) = acp.request(12, "session/prompt", json!({"sessionId": "ghost", "prompt":[{"type":"text","text":"hi"}]}));
    assert_eq!(unknown["error"]["code"], -32602);

    // Close makes the session listable with its cwd; resume restores it.
    acp.request(13, "session/close", json!({"sessionId": sid}));
    let (list1, _) = acp.request(14, "session/list", json!({"cwd": cwd_str}));
    let rows = list1["result"]["sessions"].as_array().unwrap();
    let row = rows.iter().find(|s| s["sessionId"] == sid).expect("closed session listed");
    let listed_cwd = row["cwd"].as_str().unwrap().to_string();
    assert!(Path::new(&listed_cwd).is_absolute());
    // Wrong cwd is refused, right cwd resumes.
    let wrong = unique_dir("other-cwd");
    let (bad_resume, _) = acp.request(15, "session/resume", json!({"sessionId": sid, "cwd": wrong.to_string_lossy(), "mcpServers": []}));
    assert_eq!(bad_resume["error"]["code"], -32602);
    let (resume, _) = acp.request(16, "session/resume", json!({"sessionId": sid, "cwd": cwd_str, "mcpServers": []}));
    assert!(resume["result"]["configOptions"].is_array(), "{resume}");
    let (dup_resume, _) = acp.request(17, "session/resume", json!({"sessionId": sid, "cwd": cwd_str, "mcpServers": []}));
    assert_eq!(dup_resume["error"]["code"], -32602, "active session cannot be resumed twice");
    // Unknown method and relative cwd errors.
    let (unk, _) = acp.request(18, "session/teleport", json!({}));
    assert_eq!(unk["error"]["code"], -32601);
    let (rel, _) = acp.request(19, "session/new", json!({"cwd":"relative/path","mcpServers":[]}));
    assert_eq!(rel["error"]["code"], -32602);
    // Per-session MCP servers are rejected honestly (not advertised).
    let (mcp, _) = acp.request(20, "session/new", json!({"cwd": cwd_str, "mcpServers":[{"name":"x"}]}));
    assert_eq!(mcp["error"]["code"], -32602);
}

#[test]
fn acp_cancel_stops_an_in_flight_prompt() {
    let mut acp = Acp::spawn("auto", "", &[]);
    acp.request(1, "initialize", json!({"protocolVersion":1,"clientCapabilities":{}}));
    let cwd_str = acp.cwd.to_string_lossy().to_string();
    let (new, _) = acp.request(2, "session/new", json!({"cwd": cwd_str, "mcpServers": []}));
    let sid = new["result"]["sessionId"].as_str().unwrap().to_string();
    // The default catalog selected the [model] endpoint; point it at the slow server.
    // (Spawned before writing config is impossible, so write config now for the next turn.)
    let base = fake_server(Duration::from_millis(1200));
    write_config(&acp._home, &base);
    // A fresh session picks up the new config on the next headless turn.
    let (new2, _) = acp.request(3, "session/new", json!({"cwd": cwd_str, "mcpServers": []}));
    let sid2 = new2["result"]["sessionId"].as_str().unwrap().to_string();
    acp.send(json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":sid2,"prompt":[{"type":"text","text":"slow please"}]}}));
    // Wait for the first streamed chunk, then cancel.
    let (_n, got) = acp.until(|f| {
        f.get("method") == Some(&json!("session/update"))
            && f["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
    });
    assert!(!got.is_empty());
    acp.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid2}}));
    let (resp, _) = acp.until(|f| f.get("id") == Some(&json!(4)));
    assert_eq!(resp["result"]["stopReason"], "cancelled", "{resp}");
    let _ = sid;
}
