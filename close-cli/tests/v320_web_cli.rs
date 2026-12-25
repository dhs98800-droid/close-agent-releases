//! v3.2 close web CLI: bind flags, --no-open, --public-url, Host fence,
//! shared backend health/info endpoints and the standalone browser asset.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-webcli-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Web {
    child: Child,
    port: u16,
    token: String,
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_web(home: &PathBuf, data: &PathBuf, cwd: &PathBuf, extra: &[&str], fixed_token: Option<&str>) -> (Web, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_KEYRING", "CLOSE_API_TOKEN",
        "CLOSE_CODE_API_KEY", "OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.args(["web", "--host", "127.0.0.1", "--port", "0", "--no-open"])
        .args(extra)
        .current_dir(cwd)
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("CLOSE_NO_BROWSER", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(t) = fixed_token {
        cmd.env("CLOSE_API_TOKEN", t);
    }
    let mut child = cmd.spawn().expect("spawn close web");
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("startup line");
    let line = line.trim().to_string();
    let mut health_line = String::new();
    reader.read_line(&mut health_line).expect("health line");
    assert!(
        health_line.contains("Web UI health: ") && health_line.contains("/healthz"),
        "second startup line must advertise /healthz: {health_line:?}"
    );
    let after = line
        .split("running at ")
        .nth(1)
        .unwrap_or_else(|| panic!("unexpected startup line: {line:?}"));
    // Parse token from the fragment and port from the URL (when loopback).
    let token = after
        .split("#token=")
        .nth(1)
        .unwrap_or("")
        .to_string();
    assert!(!token.is_empty(), "startup URL must carry a token fragment: {line}");
    let port = if after.starts_with("http://127.0.0.1:") {
        after
            .trim_start_matches("http://127.0.0.1:")
            .split('/')
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(0)
    } else {
        0
    };
    (Web { child, port, token }, line)
}

fn http(port: u16, path: &str, host: Option<&str>, token: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect web cli");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let host = host.map(str::to_string).unwrap_or_else(|| format!("127.0.0.1:{port}"));
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let status = raw
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn close_web_starts_serves_the_shared_shell_and_enforces_the_host_fence() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let cwd = unique_dir("cwd");
    let (web, line) = spawn_web(&home, &data, &cwd, &["--trusted-host", "app.example"], Some("fixed-web-token"));
    assert!(line.contains("Close Agent Web UI running at http://127.0.0.1:"), "{line}");
    assert!(web.port > 0);
    assert_eq!(web.token, "fixed-web-token");

    let (status, body) = http(web.port, "/healthz", None, None);
    assert_eq!(status, 200, "{body}");
    let health: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "close-gui");
    assert_eq!(health["protocol"], "1.2");

    let (status, html) = http(web.port, "/", None, None);
    assert_eq!(status, 200);
    assert!(html.contains("web-standalone.js"), "index must load the standalone script");
    let (status, js) = http(web.port, "/web-standalone.js", None, None);
    assert_eq!(status, 200);
    assert!(js.contains("window.CloseWeb"));

    let (status, body) = http(web.port, "/api/web/info", Some(&format!("127.0.0.1:{}", web.port)), Some(&web.token));
    assert_eq!(status, 200, "{body}");
    let info: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(info["standalone"], true);
    assert_eq!(info["shared_backend"], true);
    assert_eq!(info["tls"], false);

    let (status, _) = http(web.port, "/api/web/info", Some(&format!("127.0.0.1:{}", web.port)), None);
    assert_eq!(status, 401);
    let (status, body) = http(web.port, "/api/web/info", Some(&format!("evil.example:{}", web.port)), Some(&web.token));
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("host_not_allowed"), "{body}");
    let (status, _) = http(web.port, "/api/web/info", Some(&format!("app.example:{}", web.port)), Some(&web.token));
    assert_eq!(status, 200);

    // --public-url is advertised verbatim and grants no trust by itself.
    let data2 = unique_dir("data2");
    let (web2, line2) = spawn_web(
        &unique_dir("home2"),
        &data2,
        &cwd,
        &["--public-url", "https://app.example/ui"],
        Some("fixed-web-token-2"),
    );
    assert!(line2.contains("running at https://app.example/ui/#token="), "{line2}");
    // The advertised URL is public, so read the real bound port from runtime.json.
    let runtime: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(data2.join("runtime.json")).expect("runtime.json written"),
    )
    .expect("runtime.json json");
    let port2 = runtime["port"].as_u64().expect("port in runtime.json") as u16;
    let (status, _) = http(port2, "/api/web/info", Some(&format!("app.example:{}", port2)), Some(&web2.token));
    assert_eq!(status, 403, "public-url alone must not admit its host");
}

#[test]
fn close_web_rejects_wildcard_host_and_unpaired_tls_flags() {
    let home = unique_dir("reject-home");
    let data = unique_dir("reject-data");
    let cwd = unique_dir("reject-cwd");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    cmd.args(["web", "--host", "0.0.0.0", "--port", "0", "--no-open"])
        .current_dir(&cwd)
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("CLOSE_NO_BROWSER", "1")
        .env("NO_COLOR", "1");
    let out = cmd.output().unwrap();
    assert!(!out.status.success(), "wildcard --host must fail");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("wildcard") || text.contains("concrete"), "{text}");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    cmd.args(["web", "--host", "127.0.0.1", "--port", "0", "--no-open", "--tls-cert", "/tmp/nope.pem"])
        .current_dir(&cwd)
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("CLOSE_NO_BROWSER", "1")
        .env("NO_COLOR", "1");
    let out = cmd.output().unwrap();
    assert!(!out.status.success(), "unpaired --tls-cert must fail");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("tls-cert") && text.contains("tls-key"), "{text}");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    cmd.args(["web", "--host", "not-an-ip", "--port", "0", "--no-open"])
        .current_dir(&cwd)
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_NO_BROWSER", "1")
        .env("NO_COLOR", "1");
    let out = cmd.output().unwrap();
    assert!(!out.status.success(), "non-IP host must fail");
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(text.contains("IPv4") || text.contains("concrete"), "{text}");
}
