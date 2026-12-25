//! v4.0.4 — CLI config → AgentConfig → model request parity.
//!
//! The reported defect: "[model].max_tokens never reached the CLI agent".
//! Every CLI entry (close ask / headless, the TUI build_agent_config, and the
//! automation goal runner) must map [model]/[tools] exactly like the GUI.
//! These tests drive the real close binary against an isolated data root and
//! a scripted loopback OpenAI-compatible SSE endpoint, so they compile against
//! the old tree and fail there on the missing wire values.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!(
        "close-v404-config-{tag}-{}-{n}",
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

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// Config with the four required tables, [model] pointed at the stub, and
/// caller-supplied extra [model]/[tools] lines plus an optional tail (e.g.
/// [[profiles]]).
fn config_for(
    base_url: &str,
    cache: &str,
    model_extra: &str,
    tools_extra: &str,
    tail: &str,
) -> String {
    let cache = cache.replace('\\', "\\\\");
    format!(
        r#"providers = []

[model]
provider = "custom"
base_url = "{base_url}"
api_key = "test-key"
model_name = "stub-model"
{model_extra}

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
{tools_extra}

{tail}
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

/// Scripted loopback SSE endpoint; returns base URL and a receiver of captured
/// request JSON bodies (one per model call).
fn scripted_server(payload: String) -> (String, mpsc::Receiver<serde_json::Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let payload = Arc::new(payload);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(raw) = read_request(&mut s) else { continue };
            let body = raw
                .split_once("\r\n\r\n")
                .map(|(_, b)| b.to_string())
                .unwrap_or_default();
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
                let _ = tx.send(json);
            }
            respond_sse(&mut s, &payload);
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), rx)
}

fn captured(rx: &mpsc::Receiver<serde_json::Value>) -> serde_json::Value {
    rx.recv_timeout(Duration::from_secs(15))
        .expect("a model request should reach the loopback stub")
}

#[test]
fn close_ask_maps_model_max_tokens_and_temperature_to_the_request() {
    let home = unique_dir("ask-home");
    let data = unique_dir("ask-data");
    let cwd = unique_dir("ask-cwd");
    let cache = unique_dir("ask-cache");
    let (base, rx) = scripted_server(text_payload("done [DONE]"));
    std::fs::write(
        home.join("config.toml"),
        config_for(
            &base,
            cache.to_str().unwrap(),
            "max_tokens = 24576\ntemperature = 0.25\nmax_steps = 37\n",
            "max_turn_secs = 0\nmax_parallel_tool_calls = 4\napproval_timeout_secs = 44\njudge_timeout_ms = 321\n",
            "",
        ),
    )
    .unwrap();
    let out = run_env(&home, &data, &cwd, &["ask", "--json", "say hi"]);
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let body = captured(&rx);
    assert_eq!(
        body["max_tokens"], 24_576,
        "close ask must send [model].max_tokens: {body}"
    );
    assert_eq!(
        body["temperature"], 0.25,
        "close ask must send [model].temperature: {body}"
    );
}

#[test]
fn close_ask_max_tokens_flag_overrides_the_config() {
    let home = unique_dir("flag-home");
    let data = unique_dir("flag-data");
    let cwd = unique_dir("flag-cwd");
    let cache = unique_dir("flag-cache");
    let (base, rx) = scripted_server(text_payload("done [DONE]"));
    std::fs::write(
        home.join("config.toml"),
        config_for(&base, cache.to_str().unwrap(), "max_tokens = 24576\n", "", ""),
    )
    .unwrap();
    let out = run_env(
        &home,
        &data,
        &cwd,
        &["ask", "--json", "--max-tokens", "9000", "say hi"],
    );
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let body = captured(&rx);
    assert_eq!(body["max_tokens"], 9_000, "--max-tokens must override config: {body}");
}

#[test]
fn close_ask_treats_zero_max_tokens_as_provider_default() {
    let home = unique_dir("zero-home");
    let data = unique_dir("zero-data");
    let cwd = unique_dir("zero-cwd");
    let cache = unique_dir("zero-cache");
    let (base, rx) = scripted_server(text_payload("done [DONE]"));
    std::fs::write(
        home.join("config.toml"),
        config_for(&base, cache.to_str().unwrap(), "max_tokens = 0\n", "", ""),
    )
    .unwrap();
    let out = run_env(&home, &data, &cwd, &["ask", "--json", "say hi"]);
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let body = captured(&rx);
    assert!(
        body.get("max_tokens").is_none() && body.get("max_completion_tokens").is_none(),
        "max_tokens = 0 means provider default, never a 0 cap: {body}"
    );
}

#[test]
fn close_ask_uses_the_active_profile_not_a_stale_model_section() {
    let home = unique_dir("profile-home");
    let data = unique_dir("profile-data");
    let cwd = unique_dir("profile-cwd");
    let cache = unique_dir("profile-cache");
    let (base, rx) = scripted_server(text_payload("done [DONE]"));
    // [model] points at a dead port / stale model; the active profile points at
    // the stub. GUI/TUI resolve the active profile first; CLI must too.
    let tail = format!(
        r#"[[profiles]]
name = "p"
vendor = "custom"
base_url = "{base}"
api_key = "test-key"
model = "profile-model"
wire_api = "openai"
reasoning = "off"
"#
    );
    std::fs::write(
        home.join("config.toml"),
        config_for(
            "http://127.0.0.1:9/v1",
            cache.to_str().unwrap(),
            "active_profile = \"p\"\nmax_tokens = 21000\n",
            "",
            &tail,
        ),
    )
    .unwrap();
    let out = run_env(&home, &data, &cwd, &["ask", "--json", "say hi"]);
    assert!(
        out.status.success(),
        "CLI must select the active profile: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let body = captured(&rx);
    assert_eq!(body["model"], "profile-model", "active profile model: {body}");
    assert_eq!(body["max_tokens"], 21_000, "configured cap on profile run: {body}");
}

#[test]
fn automation_goal_drive_maps_config_max_tokens_and_temperature() {
    let home = unique_dir("goal-home");
    let data = unique_dir("goal-data");
    let cwd = unique_dir("goal-cwd");
    let cache = unique_dir("goal-cache");
    let (base, rx) = scripted_server(text_payload("goal progress [DONE]"));
    std::fs::write(
        home.join("config.toml"),
        config_for(
            &base,
            cache.to_str().unwrap(),
            "max_tokens = 20000\ntemperature = 0.2\n",
            "max_turn_secs = 0\n",
            "",
        ),
    )
    .unwrap();
    let create = run_env(
        &home,
        &data,
        &cwd,
        &[
            "goal",
            "create",
            "finish via cli",
            "--max-rounds",
            "1",
            "--session",
            "g-cfg",
            "--json",
        ],
    );
    assert!(
        create.status.success(),
        "create stdout={} stderr={}",
        stdout(&create),
        stderr(&create)
    );
    let out = run_env(
        &home,
        &data,
        &cwd,
        &[
            "goal",
            "drive",
            "--session",
            "g-cfg",
            "--rounds",
            "1",
            "--provider",
            "auto",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "drive stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let body = captured(&rx);
    assert_eq!(
        body["max_tokens"], 20_000,
        "automation goal turn must send [model].max_tokens: {body}"
    );
    assert_eq!(
        body["temperature"], 0.2,
        "automation goal turn must send [model].temperature: {body}"
    );
}

/// v4.0.4: every CLI AgentConfig construction point goes through the shared
/// mapper (TUI, headless ask/serve/sdk/acp, close eval/fix run_agent_in,
/// automation goal turns). A new entry point that copies the struct literal
/// again would reintroduce the missing-field class of bug.
#[test]
fn cli_entry_points_share_the_config_mapper() {
    for (name, src) in [
        ("tui/mod.rs", include_str!("../src/tui/mod.rs")),
        ("headless.rs", include_str!("../src/headless.rs")),
        ("cli/run.rs", include_str!("../src/cli/run.rs")),
        ("automation_cli.rs", include_str!("../src/automation_cli.rs")),
    ] {
        assert!(
            src.contains("apply_config(&cfg)") || src.contains("apply_config(cfg)"),
            "close-cli/src/{name} must map Config through AgentConfig::apply_config"
        );
    }
}

#[test]
fn settings_show_and_set_expose_max_tokens_like_the_gui() {
    let root = unique_dir("settings");
    let show = run_env(&root, &root, &root, &["settings", "show", "--json"]);
    assert!(show.status.success(), "stderr={}", stderr(&show));
    let j: serde_json::Value = serde_json::from_str(&stdout(&show)).expect("settings json");
    assert_eq!(j["max-tokens"], "16384", "default max-tokens must be visible: {j}");

    let set = run_env(&root, &root, &root, &["settings", "set", "max-tokens", "24576"]);
    assert!(
        set.status.success(),
        "stdout={} stderr={}",
        stdout(&set),
        stderr(&set)
    );
    let show = run_env(&root, &root, &root, &["settings", "show", "--json"]);
    let j: serde_json::Value = serde_json::from_str(&stdout(&show)).expect("settings json");
    assert_eq!(j["max-tokens"], "24576", "{j}");

    let bad = run_env(&root, &root, &root, &["settings", "set", "max-tokens", "512"]);
    assert!(!bad.status.success(), "out-of-range max-tokens must fail");
    let msg = format!("{}{}", stdout(&bad), stderr(&bad));
    assert!(msg.contains("1024 and 131072"), "{msg}");
}
