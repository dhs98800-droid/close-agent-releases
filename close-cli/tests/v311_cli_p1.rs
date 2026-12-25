//! v3.0.11 CLI P1 regressions (audit A1 / A8 / A10).
//!
//! Every test runs the real `close` binary against a throwaway data/config
//! root and a loopback HTTP server, so it exercises the product path rather
//! than a helper.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("close-cli-p1-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn clean(cmd: &mut Command) -> &mut Command {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1")
}

fn run_env(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .output()
        .expect("the close binary must run")
}

fn run_proxied(home: &Path, data: &Path, cwd: &Path, proxy: &str, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    clean(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("HTTP_PROXY", proxy)
        .env("http_proxy", proxy)
        .env("ALL_PROXY", proxy)
        .env("all_proxy", proxy)
        .output()
        .expect("the close binary must run")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn config_with_model(base_url: &str, cache: &str) -> String {
    let cache = cache.replace('\\', "\\\\");
    format!(
        r#"providers = []

[model]
provider = "custom"
base_url = "{base_url}"
model_name = "configured-model"
api_key = "test-key"

[kernel]
max_tasks = 10
mem_limit_mb = 64

[runtime]
log_level = "info"
cache_dir = "{cache}"
workers = 2

[plugins]
builtin_paths = []
user_paths = []
auto_load = false
"#
    )
}

/// A loopback endpoint that always refuses with 401. A configured [model] that
/// points here must NOT be contacted by `--provider mock`.
fn unauthorized_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let body = r#"{"error":{"message":"unauthorized"}}"#;
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    port
}

fn write_runtime_json(data: &Path, port: u16) {
    std::fs::create_dir_all(data).unwrap();
    let body = format!(
        r#"{{"port":{port},"token":"test-token","pid":424242,"version":"3.0.11"}}"#
    );
    std::fs::write(data.join("runtime.json"), body).unwrap();
}

/// Minimal loopback app server: every request is answered from `reply(path)`.
fn json_server<F>(reply: F) -> u16
where
    F: Fn(&str) -> String + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = s.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let body = reply(&path);
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    port
}

/// A proxy that refuses every request with 502. If a loopback request is sent
/// through it instead of bypassing it, the CLI sees failure.
fn refusing_proxy() -> u16 {
    json_server(|_| "proxy refused".to_string())
}

// ---------------------------------------------------------------- A1 mock ---

#[test]
fn ask_provider_mock_ignores_a_configured_real_provider() {
    let home = unique_dir("ask-mock-home");
    let data = unique_dir("ask-mock-data");
    let cwd = unique_dir("ask-mock-cwd");
    let port = unauthorized_server();
    let cache = unique_dir("ask-mock-cache");
    std::fs::write(
        home.join("config.toml"),
        config_with_model(&format!("http://127.0.0.1:{port}/v1"), &cache.to_string_lossy()),
    )
    .unwrap();

    let out = run_env(&home, &data, &cwd, &["ask", "hi", "--provider", "mock", "--steps", "1"]);
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(
        out.status.success(),
        "--provider mock must run the mock provider, not the configured real one\nstdout:\n{so}\nstderr:\n{se}"
    );
    assert!(
        so.contains("[Mock]"),
        "the mock provider's reply is missing from stdout:\n{so}\nstderr:\n{se}"
    );
}

#[test]
fn fix_provider_mock_ignores_a_configured_real_provider() {
    let home = unique_dir("fix-mock-home");
    let data = unique_dir("fix-mock-data");
    let cwd = unique_dir("fix-mock-cwd");
    std::fs::create_dir_all(cwd.join("src")).unwrap();
    std::fs::write(cwd.join("src/lib.rs"), "pub fn answer() -> i32 { 1 }\n").unwrap();
    let port = unauthorized_server();
    let cache = unique_dir("fix-mock-cache");
    std::fs::write(
        home.join("config.toml"),
        config_with_model(&format!("http://127.0.0.1:{port}/v1"), &cache.to_string_lossy()),
    )
    .unwrap();
    let dir = cwd.to_string_lossy().to_string();
    let out = run_env(
        &home,
        &data,
        &cwd,
        &[
            "fix",
            "--dir",
            &dir,
            "--test-cmd",
            "echo 'src/lib.rs:1:1: assertion failed'; exit 1",
            "repair it",
            "--rounds",
            "1",
            "--provider",
            "mock",
        ],
    );
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(
        so.contains("fix: gave up"),
        "--provider mock must reach the repair loop with the mock answer (no real endpoint)\nstdout:\n{so}\nstderr:\n{se}"
    );
}

#[test]
fn eval_provider_mock_ignores_a_configured_real_provider() {
    let home = unique_dir("eval-mock-home");
    let data = unique_dir("eval-mock-data");
    let cwd = unique_dir("eval-mock-cwd");
    std::fs::create_dir_all(cwd.join("evals/tasks")).unwrap();
    std::fs::create_dir_all(cwd.join("evals/fixtures/fx")).unwrap();
    std::fs::write(
        cwd.join("evals/tasks/t.json"),
        r#"{"id":"t","kind":"code","fixture":"fx","max_steps":1,"prompt":"say hi","check":{"test_cmd":"true"}}"#,
    )
    .unwrap();
    let port = unauthorized_server();
    let cache = unique_dir("eval-mock-cache");
    std::fs::write(
        home.join("config.toml"),
        config_with_model(&format!("http://127.0.0.1:{port}/v1"), &cache.to_string_lossy()),
    )
    .unwrap();

    let out = run_env(
        &home,
        &data,
        &cwd,
        &["eval", "run", "--only", "t", "--provider", "mock", "--steps", "1"],
    );
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(
        out.status.success(),
        "eval run --provider mock must not contact the configured endpoint\nstdout:\n{so}\nstderr:\n{se}"
    );
    assert!(so.contains("1/1 passed"), "stdout:\n{so}\nstderr:\n{se}");
}

// ------------------------------------------------------- A8 short session id ---

#[test]
fn session_fork_and_revert_accept_the_printed_8_char_id() {
    let home = unique_dir("shortid-home");
    let data = unique_dir("shortid-data");
    let cwd = unique_dir("shortid-cwd");
    let out = run_env(&home, &data, &cwd, &["session", "new", "--title", "short id test"]);
    assert!(out.status.success(), "session new failed: {}", stderr(&out));
    let so = stdout(&out);
    let full = so
        .lines()
        .find_map(|l| l.trim().strip_prefix("id:"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| panic!("session new did not print an id:\n{so}"));
    let short: String = full.chars().take(8).collect();
    assert_eq!(short.len(), 8, "short id of {full}");

    let fork = run_env(&home, &data, &cwd, &["session", "fork", &short]);
    assert!(
        fork.status.success(),
        "session fork {short} must accept the id session list/new prints:\nstdout:\n{}\nstderr:\n{}",
        stdout(&fork),
        stderr(&fork)
    );
    assert!(stdout(&fork).contains("forked"), "stdout:\n{}", stdout(&fork));

    let revert = run_env(&home, &data, &cwd, &["session", "revert", &short, "--from", "1"]);
    assert!(
        revert.status.success(),
        "session revert {short} must accept the printed short id:\nstdout:\n{}\nstderr:\n{}",
        stdout(&revert),
        stderr(&revert)
    );
    assert!(stdout(&revert).contains("reverted"), "stdout:\n{}", stdout(&revert));
}

// ----------------------------------------------------- A10 local no_proxy ---

#[test]
fn attach_to_loopback_app_bypasses_system_proxy() {
    let home = unique_dir("attach-proxy-home");
    let data = unique_dir("attach-proxy-data");
    let cwd = unique_dir("attach-proxy-cwd");
    let app = json_server(|path| match path {
        "/api/state" => r#"{"ok":true}"#.to_string(),
        "/api/sessions/running" => r#"{"running":[]}"#.to_string(),
        _ => "{}".to_string(),
    });
    write_runtime_json(&data, app);
    let proxy = refusing_proxy();
    let proxy_url = format!("http://127.0.0.1:{proxy}");
    let out = run_proxied(&home, &data, &cwd, &proxy_url, &["attach", "--ps"]);
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(
        out.status.success(),
        "close attach talks to 127.0.0.1 and must bypass HTTP_PROXY\nstdout:\n{so}\nstderr:\n{se}"
    );
    assert!(so.contains("running session"), "stdout:\n{so}");
}

#[test]
fn update_install_to_loopback_app_bypasses_system_proxy() {
    let home = unique_dir("update-proxy-home");
    let data = unique_dir("update-proxy-data");
    let cwd = unique_dir("update-proxy-cwd");
    let app = json_server(|path| match path {
        "/api/update/status" => {
            r#"{"version":"","platform":"macos-aarch64","blocked":false}"#.to_string()
        }
        "/api/update/check" => r#"{"version":""}"#.to_string(),
        _ => "{}".to_string(),
    });
    write_runtime_json(&data, app);
    let proxy = refusing_proxy();
    let proxy_url = format!("http://127.0.0.1:{proxy}");
    let out = run_proxied(&home, &data, &cwd, &proxy_url, &["update", "install"]);
    let so = stdout(&out);
    let se = stderr(&out);
    assert!(
        out.status.success(),
        "close update install talks to 127.0.0.1 and must bypass HTTP_PROXY\nstdout:\n{so}\nstderr:\n{se}"
    );
    assert!(so.contains("no update is available"), "stdout:\n{so}");
}
