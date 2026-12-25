//! v3.2 close web backend: shared desktop server started through BootOptions,
//! public health probes, the standalone web script asset, and the /api Host
//! fence (loopback + --trusted-host; --public-url grants no trust).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use close_gui::boot::{start_server_with, BootOptions};

fn unique_dir(tag: &str) -> std::path::PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-web-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn http_raw(port: u16, path: &str, host: Option<&str>, token: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect web");
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    let host = host
        .map(str::to_string)
        .unwrap_or_else(|| format!("127.0.0.1:{port}"));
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
fn web_backend_serves_health_static_shell_and_host_fence() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_CODE_KEYRING", "memory");
    let token = "webtok-v320-fixed";
    let (port, returned_token) = start_server_with(BootOptions {
        host: Some("127.0.0.1".to_string()),
        port: Some(0),
        exact_port: true,
        trusted_hosts: vec!["app.example".to_string()],
        public_url: Some("https://public.example/ui".to_string()),
        token: Some(token.to_string()),
        tls_cert: None,
        tls_key: None,
    })
    .expect("start shared web backend");
    assert_eq!(returned_token, token);
    assert!(port > 0);

    // Public health probe.
    let (status, body) = http_raw(port, "/healthz", None, None);
    assert_eq!(status, 200, "health: {body}");
    let health: serde_json::Value = serde_json::from_str(&body).expect("health json");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "close-gui");
    assert_eq!(health["protocol"], "1.2");
    assert_eq!(health["tls"], false);
    let (status, _) = http_raw(port, "/readyz", None, None);
    assert_eq!(status, 200);

    // The shared desktop HTML is served, and the standalone web companion asset
    // is public + reachable without auth.
    let (status, html) = http_raw(port, "/", Some(&format!("127.0.0.1:{port}")), None);
    assert_eq!(status, 200);
    assert!(html.contains("web-standalone.js"), "index must load the standalone script");
    assert!(html.contains("<title>Close Agent</title>"));
    let (status, js) = http_raw(port, "/web-standalone.js", None, None);
    assert_eq!(status, 200);
    assert!(js.contains("window.CloseWeb"), "standalone script body: {js:.200}");
    assert!(js.contains("/api/web/info"));

    // Token-protected web info on loopback.
    let loopback = format!("127.0.0.1:{port}");
    let (status, body) = http_raw(port, "/api/web/info", Some(&loopback), Some(token));
    assert_eq!(status, 200, "info body: {body}");
    let info: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(info["standalone"], true);
    assert_eq!(info["shared_backend"], true);
    assert_eq!(info["tls"], false);
    assert_eq!(info["public_url"], "https://public.example/ui");
    assert!(info["trusted_hosts"].as_array().unwrap().iter().any(|v| v == "app.example"));
    assert!(info["version"].as_str().is_some_and(|v| !v.is_empty()));

    // Auth boundary: /api without token is 401.
    let (status, _) = http_raw(port, "/api/web/info", Some(&loopback), None);
    assert_eq!(status, 401);
    // Shared backend API still works with token + loopback host.
    let (status, _) = http_raw(port, "/api/state", Some(&loopback), Some(token));
    assert_eq!(status, 200);

    // Host fence: untrusted hosts are refused even with a valid token; the
    // loopback aliases and the configured trusted authority pass; --public-url
    // alone grants no trust.
    for bad in [format!("evil.example:{port}"), format!("public.example:{port}"), "evil.example".to_string()] {
        let (status, body) = http_raw(port, "/api/web/info", Some(&bad), Some(token));
        assert_eq!(status, 403, "host {bad} must be refused, body={body}");
        let doc: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        assert!(
            doc["error"] == "host_not_allowed" || doc["error"]["code"] == "host_not_allowed",
            "expected host_not_allowed error, got {doc}"
        );
    }
    for good in [
        format!("localhost:{port}"),
        format!("app.example:{port}"),
        "app.example".to_string(),
        "app.example:4444".to_string(),
        format!("[::1]:{port}"),
    ] {
        let (status, body) = http_raw(port, "/api/web/info", Some(&good), Some(token));
        assert_eq!(status, 200, "host {good} should pass the fence, body={body}");
    }
}
