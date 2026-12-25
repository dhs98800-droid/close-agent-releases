//! v3.2 close ask automation flags: --json, --output-schema, -C/--cd,
//! --sandbox, --profile, --session-id alias, --permission-mode/--approval-policy.
//! Every test drives the real close binary against an isolated data root and a
//! scripted loopback OpenAI-compatible SSE endpoint.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-ask-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
        "DEEPSEEK_API_KEY", "OPENAI_API_KEY",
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


/// TOML basic strings need their backslashes escaped: a Windows temp path is
/// full of them, and an unescaped one is a parse error ("invalid unicode
/// 8-digit hex code") that drops the whole config.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn config_for(base_url: &str, cache: &str, extra: &str) -> String {
    let cache = toml_escape(cache);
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
{extra}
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

/// Scripted SSE endpoint: each request pops the next payload (or repeats the
/// last one). Returns base URL and a receiver of captured request bodies.
fn scripted_server(payloads: Vec<String>) -> (String, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let script = Arc::new(Mutex::new(payloads));
    let index = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let Some(raw) = read_request(&mut s) else { continue };
            let head = raw.split("\r\n\r\n").next().unwrap_or("").to_string();
            let body = raw
                .split_once("\r\n\r\n")
                .map(|(_, b)| b.to_string())
                .unwrap_or_default();
            let _ = tx.send((head, body));
            let list = script.lock().unwrap();
            let i = index.fetch_add(1, Ordering::SeqCst);
            let payload = list.get(i).or_else(|| list.last()).cloned().unwrap_or_else(|| text_payload("done\n[DONE]"));
            drop(list);
            respond_sse(&mut s, &payload);
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), rx)
}

#[test]
fn ask_json_emits_ndjson_events_and_a_finished_result() {
    let home = unique_dir("json-home");
    let data = unique_dir("json-data");
    let cwd = unique_dir("json-cwd");
    let out = run_env(&home, &data, &cwd, &["ask", "--provider", "mock", "--json", "--steps", "1", "hello json"]);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    let parsed: Vec<serde_json::Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("line is not JSON ({e}): {l}")))
        .collect();
    let types: Vec<&str> = parsed.iter().filter_map(|v| v["type"].as_str()).collect();
    assert!(types.contains(&"run_started"), "{types:?}");
    assert!(types.contains(&"run_finished"), "{types:?}");
    let finished = parsed.iter().find(|v| v["type"] == "run_finished").unwrap();
    assert_eq!(finished["status"], "ok");
    assert!(finished["session_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(finished["turn_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(finished["answer"].as_str().unwrap_or("").contains("[Mock]"), "{finished}");
    assert!(finished["model_calls"].as_u64().unwrap_or(0) >= 1);
    let started = parsed.iter().find(|v| v["type"] == "run_started").unwrap();
    assert_eq!(started["provider"], "mock");
    assert_eq!(started["cwd"].as_str(), Some(cwd.canonicalize().unwrap().to_string_lossy().as_ref()));
}

#[test]
fn ask_output_schema_validates_and_prints_structured_json() {
    let home = unique_dir("schema-home");
    let data = unique_dir("schema-data");
    let cwd = unique_dir("schema-cwd");
    let cache = unique_dir("schema-cache");
    let (base, rx) = scripted_server(vec![text_payload("{\"answer\":\"42\",\"ok\":true}\n[DONE]")]);
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap(), "")).unwrap();
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"ok":{"type":"boolean"}},"required":["answer","ok"],"additionalProperties":false}"#;
    let out = run_env(&home, &data, &cwd, &["ask", "--output-schema", schema, "answer the question"]);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    let value: serde_json::Value = serde_json::from_str(stdout(&out).trim())
        .unwrap_or_else(|e| panic!("stdout must be one JSON document ({e}): {:?}", stdout(&out)));
    assert_eq!(value["answer"], "42");
    assert_eq!(value["ok"], true);
    let (_head, body) = rx.recv_timeout(Duration::from_secs(3)).expect("captured model request");
    assert!(body.contains("STRUCTURED OUTPUT CONTRACT"), "system prompt must carry the schema contract: {body}");
}

#[test]
fn ask_output_schema_from_file_and_json_mode_includes_structured() {
    let home = unique_dir("schema-file-home");
    let data = unique_dir("schema-file-data");
    let cwd = unique_dir("schema-file-cwd");
    let cache = unique_dir("schema-file-cache");
    let (base, _rx) = scripted_server(vec![text_payload("```json\n{\"answer\":\"yes\"}\n```\n[DONE]")]);
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap(), "")).unwrap();
    let schema_path = cwd.join("schema.json");
    std::fs::write(&schema_path, r#"{"type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]}"#).unwrap();
    let out = run_env(
        &home,
        &data,
        &cwd,
        &["ask", "--json", "--output-schema", schema_path.to_str().unwrap(), "ask"],
    );
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    let finished = stdout(&out)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["type"] == "run_finished")
        .expect("run_finished event");
    assert_eq!(finished["structured"]["answer"], "yes");
    assert_eq!(finished["status"], "ok");
}

#[test]
fn ask_output_schema_repairs_once_then_succeeds() {
    let home = unique_dir("repair-home");
    let data = unique_dir("repair-data");
    let cwd = unique_dir("repair-cwd");
    let cache = unique_dir("repair-cache");
    let (base, rx) = scripted_server(vec![
        text_payload("sorry, not json at all\n[DONE]"),
        text_payload("{\"answer\":\"fixed\"}\n[DONE]"),
    ]);
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap(), "")).unwrap();
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]}"#;
    let out = run_env(&home, &data, &cwd, &["ask", "--output-schema", schema, "fix me"]);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    let value: serde_json::Value = serde_json::from_str(stdout(&out).trim()).expect("json");
    assert_eq!(value["answer"], "fixed");
    let (_h1, body1) = rx.recv_timeout(Duration::from_secs(3)).expect("first model call");
    let (_h2, body2) = rx.recv_timeout(Duration::from_secs(3)).expect("repair model call");
    assert!(body1.contains("STRUCTURED OUTPUT CONTRACT"));
    assert!(body2.contains("did not satisfy"), "repair prompt must explain the failure: {body2}");
}

#[test]
fn ask_output_schema_fails_loudly_after_a_failed_repair() {
    let home = unique_dir("fail-home");
    let data = unique_dir("fail-data");
    let cwd = unique_dir("fail-cwd");
    let cache = unique_dir("fail-cache");
    let (base, _rx) = scripted_server(vec![text_payload("nope\n[DONE]")]);
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap(), "")).unwrap();
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]}"#;
    let out = run_env(&home, &data, &cwd, &["ask", "--output-schema", schema, "never valid"]);
    assert!(!out.status.success(), "invalid structured output must exit non-zero");
    let err = stderr(&out);
    assert!(err.contains("did not match the schema") || err.contains("schema"), "stderr={err}");
}

#[test]
fn ask_cd_switches_the_tool_working_directory() {
    let home = unique_dir("cd-home");
    let data = unique_dir("cd-data");
    let caller = unique_dir("cd-caller");
    let target = unique_dir("cd-target");
    let cache = unique_dir("cd-cache");
    let (base, _rx) = scripted_server(vec![
        tool_call_payload("call-1", "write_file", &serde_json::json!({"path":"cd_probe.txt","content":"made in cd\n"})),
        text_payload("wrote it\n[DONE]"),
    ]);
    std::fs::write(home.join("config.toml"), config_for(&base, cache.to_str().unwrap(), "")).unwrap();
    let out = run_env(&home, &data, &caller, &["ask", "--trace", "-C", target.to_str().unwrap(), "write the probe file"]);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert!(target.join("cd_probe.txt").is_file(), "file must be created under -C dir: stdout={} stderr={} target={:?} caller={:?}", stdout(&out), stderr(&out), std::fs::read_dir(&target).map(|it| it.filter_map(|e| e.ok().map(|e| e.file_name())).collect::<Vec<_>>()), std::fs::read_dir(&caller).map(|it| it.filter_map(|e| e.ok().map(|e| e.file_name())).collect::<Vec<_>>()));
    assert!(!caller.join("cd_probe.txt").exists(), "caller dir must stay untouched");
    assert!(stdout(&out).contains("wrote it"));
}

#[test]
fn ask_profile_selects_a_saved_profile_and_conflicts_with_provider() {
    let home = unique_dir("profile-home");
    let data = unique_dir("profile-data");
    let cwd = unique_dir("profile-cwd");
    let cache = unique_dir("profile-cache");
    let (base, rx) = scripted_server(vec![text_payload("from profile\n[DONE]")]);
    let extra = format!(
        r#"
[[profiles]]
name = "fast"
vendor = "custom"
base_url = "{base}"
api_key = "profile-key"
model = "profile-model"
"#
    );
    // base for [model] points to a dead port so only --profile can succeed.
    std::fs::write(
        home.join("config.toml"),
        config_for("http://127.0.0.1:1/v1", cache.to_str().unwrap(), &extra),
    )
    .unwrap();
    let out = run_env(&home, &data, &cwd, &["ask", "--profile", "fast", "use the profile"]);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("from profile"));
    let (_h, body) = rx.recv_timeout(Duration::from_secs(3)).expect("profile request");
    assert!(body.contains("profile-model"), "profile model must be on the wire: {body}");

    let conflict = run_env(&home, &data, &cwd, &["ask", "--profile", "fast", "--provider", "mock", "hi"]);
    assert!(!conflict.status.success());
    assert!(stderr(&conflict).contains("conflicts"), "stderr={}", stderr(&conflict));
}

#[test]
fn ask_rejects_unknown_sandbox_and_permission_presets() {
    let home = unique_dir("sandbox-home");
    let data = unique_dir("sandbox-data");
    let cwd = unique_dir("sandbox-cwd");
    let bad_sandbox = run_env(&home, &data, &cwd, &["ask", "--provider", "mock", "--sandbox", "bogus", "hi"]);
    assert!(!bad_sandbox.status.success());
    assert!(stderr(&bad_sandbox).contains("unknown --sandbox"), "stderr={}", stderr(&bad_sandbox));

    let bad_mode = run_env(&home, &data, &cwd, &["ask", "--provider", "mock", "--permission-mode", "nope", "hi"]);
    assert!(!bad_mode.status.success());
    assert!(stderr(&bad_mode).contains("unknown --permission-mode"), "stderr={}", stderr(&bad_mode));

    let bad_policy = run_env(&home, &data, &cwd, &["ask", "--provider", "mock", "--approval-policy", "maybe", "hi"]);
    assert!(!bad_policy.status.success());
    assert!(stderr(&bad_policy).contains("unknown --approval-policy"), "stderr={}", stderr(&bad_policy));

    let ok = run_env(
        &home,
        &data,
        &cwd,
        &["ask", "--provider", "mock", "--steps", "1", "--permission-mode", "workspace-write", "--approval-policy", "never", "hi"],
    );
    assert!(ok.status.success(), "stdout={} stderr={}", stdout(&ok), stderr(&ok));
}

#[test]
fn ask_session_id_alias_continues_the_conversation() {
    let home = unique_dir("alias-home");
    let data = unique_dir("alias-data");
    let cwd = unique_dir("alias-cwd");
    let created = run_env(&home, &data, &cwd, &["session", "new", "--title", "alias test"]);
    assert!(created.status.success(), "stderr={}", stderr(&created));
    let id = stdout(&created)
        .lines()
        .find_map(|l| l.split("id:").nth(1).map(|s| s.trim().to_string()))
        .expect("session id printed");
    let out = run_env(&home, &data, &cwd, &["ask", "--provider", "mock", "--steps", "1", "--session-id", &id, "hi alias"]);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    let shown = run_env(&home, &data, &cwd, &["session", "show", &id, "--json"]);
    assert!(shown.status.success(), "stderr={}", stderr(&shown));
    let rows: serde_json::Value = serde_json::from_str(&stdout(&shown)).expect("show json");
    let roles: Vec<&str> = rows.as_array().unwrap().iter().filter_map(|r| r["role"].as_str()).collect();
    assert!(roles.contains(&"user"), "{roles:?}");
    assert!(roles.contains(&"assistant"), "{roles:?}");
}

#[test]
fn ask_gateway_profile_uses_configured_path_headers_and_key_env() {
    let home = unique_dir("gw-home");
    let data = unique_dir("gw-data");
    let cwd = unique_dir("gw-cwd");
    let cache = unique_dir("gw-cache");
    let (base, rx) = scripted_server(vec![text_payload("gateway ok\n[DONE]")]);
    // base is http://127.0.0.1:PORT/v1; the gateway base strips the /v1 suffix.
    let gw_root = base.trim_end_matches("/v1").to_string();
    let cfg = format!(
        r#"providers = []

[[gateways]]
name = "acme"
base_url = "{gw_root}/gw"
path = "/v2/chat/completions"
auth_header = "X-Api-Key"
auth_prefix = ""
api_key_env = "CLOSE_TEST_GW_KEY_V320"
headers = {{ "X-Tenant" = "acme-${{TENANT}}" }}

[[profiles]]
name = "gw"
vendor = "acme"
base_url = ""
model = "gw-model"
wire_api = "gateway"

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
        gw_root = gw_root,
        cache = toml_escape(&cache.display().to_string())
    );
    std::fs::write(home.join("config.toml"), cfg).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    let out = cmd
        .args(["ask", "--profile", "gw", "hello gateway"])
        .current_dir(&cwd)
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("CLOSE_TEST_GW_KEY_V320", "gw-secret-123")
        .env("TENANT", "acme-co")
        .output()
        .expect("run close");
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("gateway ok"), "stdout={}", stdout(&out));
    let (head, body) = rx.recv_timeout(Duration::from_secs(3)).expect("gateway request");
    assert!(head.starts_with("POST /gw/v2/chat/completions "), "gateway path: {head}");
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("x-api-key: gw-secret-123"), "gateway auth header: {head}");
    assert!(lower.contains("x-tenant: acme-acme-co"), "gateway header template: {head}");
    assert!(!lower.contains("authorization:"), "custom auth header must replace Authorization: {head}");
    assert!(body.contains("gw-model"), "gateway model on the wire: {body}");
}

#[test]
fn ask_help_lists_the_automation_flags() {
    let home = unique_dir("help-home");
    let data = unique_dir("help-data");
    let cwd = unique_dir("help-cwd");
    let out = run_env(&home, &data, &cwd, &["ask", "--help"]);
    let text = stdout(&out);
    for flag in ["--json", "--output-schema", "--cd", "--sandbox", "--profile", "--permission-mode", "--approval-policy", "--add-dir"] {
        assert!(text.contains(flag), "ask --help is missing {flag}:\n{text}");
    }
}

// Keep BufRead/BufReader used for tests that may extend the harness.
#[allow(dead_code)]
fn drain_lines<R: Read>(r: R) -> Vec<String> {
    BufReader::new(r).lines().filter_map(|l| l.ok()).collect()
}
