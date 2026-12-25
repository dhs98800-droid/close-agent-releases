//! v3.2 ecosystem HTTP API end-to-end: static assets, MCP manager CRUD and
//! per-tool toggles (secrets never in views), plugin market + versioned
//! install/update/uninstall + toggle sidecar, webhooks/IM configuration,
//! inbound IM routing, GitHub signed webhook contract and session queueing.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

const TOKEN: &str = "v32-test-token";

fn temp_root(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("close-v32-gui-{tag}-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(path: &Path, body: &str) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn manifest_pkg(root: &Path, dir: &str, id: &str, version: &str) -> PathBuf {
    let pkg = root.join(dir).join(id);
    write_file(
        &pkg.join("plugin.toml"),
        &format!("id = \"{id}\"\nname = \"Hello Plugin\"\nversion = \"{version}\"\ndescription = \"demo\"\n"),
    );
    write_file(&pkg.join("skills").join("hello").join("SKILL.md"), "---\nname: hello\ndescription: demo\n---\n\nUse hello.\n");
    pkg
}

fn capture_server() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let Ok(mut s) = stream else { break };
            s.set_read_timeout(Some(std::time::Duration::from_millis(400))).ok();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            loop {
                match s.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                            }
                        }
                        if let Some(pos) = header_end {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                                .unwrap_or(0);
                            if buf.len() >= pos + len {
                                break;
                            }
                        }
                    }
                }
            }
            seen_clone.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
            let body = "{\"ok\":true}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
        }
    });
    (format!("http://{}", addr), seen)
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if uri.starts_with("/api/") {
        builder = builder.header("authorization", format!("Bearer {TOKEN}"));
    } else {
        builder = builder.header("authorization", format!("Bearer {TOKEN}"));
    }
    let body = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let response = app.clone().oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn call_public(app: &axum::Router, uri: &str) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn json_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid JSON ({e}): {body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_ecosystem_end_to_end() {
    let root = temp_root("api");
    let home = root.join("home");
    let data = root.join("data");
    let manifests = root.join("manifests");
    let user_home = root.join("userhome");
    for d in [&home, &data, &manifests, &user_home] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_PLUGIN_DIR", &manifests);
    std::env::set_var("HOME", &user_home);
    std::env::remove_var("CLOSE_GITHUB_WEBHOOK_SECRET");

    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, mut command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&root.join("test.db")).unwrap();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        TOKEN.to_string(),
    ));
    let app = router(state);

    // ---- Static assets: new panels served without auth and referenced by HTML
    for asset in ["/mcp-panel.js", "/extensions-panel.js"] {
        let (status, body) = call_public(&app, asset).await;
        assert_eq!(status, StatusCode::OK, "{asset}: {body}");
        assert!(!body.is_empty());
    }
    let (status, html) = call_public(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("mcp-panel.js"), "index.html loads mcp-panel.js");
    assert!(html.contains("extensions-panel.js"), "index.html loads extensions-panel.js");

    // ---- MCP API: add, list, secrets hidden, disable/enable, tool toggle, remove
    let (status, body) = call(&app, "GET", "/api/mcp/servers?connect=0", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_of(&body)["servers"].as_array().unwrap().len(), 0);

    let (status, body) = call(
        &app,
        "POST",
        "/api/mcp/servers",
        Some(json!({
            "name": "svc",
            "command": "/nonexistent/close-agent-missing-binary",
            "args": ["--flag"],
            "env": {"API_KEY": "secret-value-xyz"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_of(&body)["ok"], true);
    assert!(std::fs::read_to_string(home.join("mcp.json")).unwrap().contains("secret-value-xyz"));

    let (status, body) = call(&app, "GET", "/api/mcp/servers?connect=1&timeout_ms=400", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("secret-value-xyz"), "view must not leak secret values: {body}");
    let v = json_of(&body);
    let server = &v["servers"][0];
    assert_eq!(server["name"], "svc");
    assert_eq!(server["phase"], "failed", "{server}");
    assert_eq!(server["env_names"][0], "API_KEY");
    assert!(server["error"].as_str().unwrap().len() > 0);

    let (status, body) = call(&app, "POST", "/api/mcp/servers/svc/tools/fake_tool/toggle", Some(json!({"enabled": false}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(std::fs::read_to_string(home.join("mcp.json")).unwrap().contains("fake_tool"));
    let (status, _) = call(&app, "POST", "/api/mcp/servers/svc/disable", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = call(&app, "GET", "/api/mcp/servers?connect=0", None).await;
    assert_eq!(json_of(&body)["servers"][0]["phase"], "disabled");
    let (status, _) = call(&app, "POST", "/api/mcp/servers/svc/enable", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, "POST", "/api/mcp/servers/svc/probe", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_of(&body)["probe"]["ok"], false);

    let (status, _) = call(&app, "DELETE", "/api/mcp/servers/svc", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "DELETE", "/api/mcp/servers/svc", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // ---- Plugin market + installed registry API
    let market_root = root.join("market");
    manifest_pkg(&market_root, "v1", "hello-plugin", "1.0.0");
    manifest_pkg(&market_root, "v2", "hello-plugin", "1.1.0");
    let index_path = market_root.join("index.json");
    write_file(
        &index_path,
        &serde_json::to_string_pretty(&json!({
            "format": 1,
            "title": {"en": "GUI Market"},
            "metadata": {"categories": {"demo": {"title": "Demo"}}},
            "plugins": [{
                "name": "hello-plugin",
                "title": "Hello Plugin",
                "description": "demo plugin",
                "metadata": {"category": "demo", "keywords": ["hello"]},
                "versions": [{"version": "1.0.0", "kind": "manifest", "source": {"type": "local", "path": "v1/hello-plugin"}}]
            }]
        }))
        .unwrap(),
    );
    let (status, body) = call(&app, "POST", "/api/plugins/sources", Some(json!({"add": index_path.display().to_string()}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(json_of(&body)["indexes"].as_array().unwrap().iter().any(|x| x == index_path.to_str().unwrap()));
    let (status, body) = call(&app, "GET", "/api/plugins/market?query=hello", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let m = json_of(&body);
    assert_eq!(m["total"], 1, "{m}");
    assert_eq!(m["entries"][0]["name"], "hello-plugin");
    assert_eq!(m["entries"][0]["default_version"], "1.0.0");
    let (status, body) = call(&app, "GET", "/api/plugins/market/detail?name=hello-plugin", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_of(&body)["plugin"]["name"], "hello-plugin");

    let (status, body) = call(&app, "POST", "/api/plugins/install", Some(json!({"source": "hello-plugin"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let iv = json_of(&body);
    assert_eq!(iv["installed"]["record"]["version"], "1.0.0");
    let (_, body) = call(&app, "GET", "/api/plugins", None).await;
    let pv = json_of(&body);
    assert_eq!(pv["plugins"][0]["id"], "hello-plugin");
    assert_eq!(pv["plugins"][0]["enabled"], true);
    assert_eq!(close_core::plugin_manifest::installed().len(), 1);

    let (status, body) = call(&app, "POST", "/api/plugins/hello-plugin/toggle", Some(json!({"enabled": false}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(close_core::plugin_manifest::installed().is_empty(), "disabled extension stops loading");

    write_file(
        &index_path,
        &serde_json::to_string_pretty(&json!({
            "format": 1,
            "title": {"en": "GUI Market"},
            "metadata": {"categories": {"demo": {"title": "Demo"}}},
            "plugins": [{
                "name": "hello-plugin",
                "title": "Hello Plugin",
                "description": "demo plugin",
                "metadata": {"category": "demo", "keywords": ["hello"]},
                "versions": [
                    {"version": "1.0.0", "kind": "manifest", "source": {"type": "local", "path": "v1/hello-plugin"}},
                    {"version": "1.1.0", "kind": "manifest", "source": {"type": "local", "path": "v2/hello-plugin"}}
                ]
            }]
        }))
        .unwrap(),
    );
    let (status, body) = call(&app, "POST", "/api/plugins/update", Some(json!({"name": "hello-plugin"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_of(&body)["result"]["updated"][0]["version"], "1.1.0");
    let (status, body) = call(&app, "POST", "/api/plugins/uninstall", Some(json!({"id": "hello-plugin"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&app, "GET", "/api/plugins", None).await;
    assert!(json_of(&body)["plugins"].as_array().unwrap().is_empty());
    let (status, body) = call(&app, "DELETE", &format!("/api/plugins/sources?remove={}", index_path.display()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(json_of(&body)["indexes"].as_array().unwrap().is_empty());

    // ---- Webhooks + IM configuration and delivery
    let (cap_url, captured) = capture_server();
    let (status, body) = call(
        &app,
        "POST",
        "/api/integrations/webhooks",
        Some(json!({"id": "local", "url": cap_url, "events": ["*"], "secret": "top-secret", "inbound_secret": "inbound-secret"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&app, "GET", "/api/integrations/webhooks", None).await;
    assert!(!body.contains("top-secret"), "webhook secret must not leak: {body}");
    assert!(!body.contains("inbound-secret"), "inbound secret must not leak: {body}");
    let wv = json_of(&body);
    assert_eq!(wv["webhooks"][0]["secret_set"], true);
    assert_eq!(wv["inbound_secret_set"], true);

    let (status, body) = call(&app, "POST", "/api/integrations/webhooks/test", Some(json!({"id": "local", "event": "close.test", "message": "hello hook"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tv = json_of(&body);
    assert_eq!(tv["ok"], true);
    assert_eq!(tv["reports"][0]["status"], 200);
    let raw = captured.lock().unwrap()[0].clone();
    assert!(raw.to_ascii_lowercase().contains("x-close-signature-256: sha256="), "{raw}");
    assert!(raw.contains("hello hook"));

    let (status, body) = call(
        &app,
        "POST",
        "/api/integrations/im",
        Some(json!({"id": "gen", "platform": "generic", "endpoint": cap_url, "allow_users": ["u1"], "allow_chats": ["c1"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&app, "GET", "/api/integrations/im", None).await;
    let iv = json_of(&body);
    assert_eq!(iv["channels"][0]["id"], "gen");
    assert_eq!(iv["channels"][0]["platform"], "generic");
    let (status, body) = call(&app, "POST", "/api/integrations/im/send", Some(json!({"channel": "gen", "text": "hello im"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(json_of(&body)["report"]["ok"] == true);
    let raws = captured.lock().unwrap().clone();
    assert!(raws.iter().any(|r| r.contains("hello im")), "{raws:?}");

    // Inbound IM: challenge + admitted + denied + slack challenge.
    let (status, body) = call(&app, "POST", "/api/integrations/im/inbound/generic", Some(json!({"type": "challenge", "challenge": "chal-1"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_of(&body)["challenge"], "chal-1");
    let (status, body) = call(
        &app,
        "POST",
        "/api/integrations/im/inbound/generic",
        Some(json!({"chat_id": "c1", "user_id": "u1", "text": "please do the thing", "message_id": "m1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let inb = json_of(&body);
    assert_eq!(inb["admitted"], true, "{inb}");
    assert_eq!(inb["channel"], "gen");
    let session_id = inb["session_id"].as_str().expect("session created").to_string();
    match command_rx.try_recv() {
        Ok(AgentCommand::Chat { session_id: sid, input, .. }) => {
            assert_eq!(sid, session_id);
            assert!(input.contains("please do the thing"));
            assert!(input.contains("untrusted external text"));
        }
        other => panic!("expected queued Chat command, got {other:?}"),
    }
    let (status, body) = call(
        &app,
        "POST",
        "/api/integrations/im/inbound/generic",
        Some(json!({"chat_id": "c1", "user_id": "u2", "text": "denied"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_of(&body)["admitted"], false);
    assert!(command_rx.try_recv().is_err(), "denied message queues nothing");

    // Generic signed inbound webhook (public path, HMAC authenticated).
    let payload = serde_json::to_vec(&json!({
        "title": "Deploy",
        "prompt": "run checks",
        "env": "staging"
    }))
    .unwrap();
    let sig = close_core::integrations::WebhookDispatcher::signature("inbound-secret", &payload);
    let post_webhook = |sig: String, content_type: &'static str, body: Vec<u8>| {
        let req = Request::builder()
            .method("POST")
            .uri("/webhooks/generic/local")
            .header("content-type", content_type)
            .header("x-close-signature-256", sig)
            .header("x-close-delivery", "del-1")
            .header("x-close-event", "local.prompt")
            .body(Body::from(body))
            .unwrap();
        app.clone().oneshot(req)
    };
    let resp = post_webhook(sig.clone(), "application/json", payload.clone()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let gv = json_of(&String::from_utf8_lossy(&bytes));
    assert_eq!(gv["dispatched"], 1, "{gv}");
    assert!(gv["sessions"][0]["session_id"].is_string());
    match command_rx.try_recv() {
        Ok(AgentCommand::Chat { input, .. }) => {
            assert!(input.contains("run checks"), "{input}");
            assert!(input.contains("untrusted external data"), "{input}");
            assert!(input.contains("staging"), "{input}");
        }
        other => panic!("expected webhook Chat command, got {other:?}"),
    }
    let resp = post_webhook("sha256=deadbeef".into(), "application/json", payload.clone()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = post_webhook(sig.clone(), "text/plain", payload.clone()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let bad_body = b"not json".to_vec();
    let bad_sig = close_core::integrations::WebhookDispatcher::signature("inbound-secret", &bad_body);
    let resp = post_webhook(bad_sig, "application/json", bad_body).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Sub-agent provider catalog endpoint.
    let (status, body) = call(&app, "GET", "/api/integrations/subagents", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_of(&body)["providers"].as_array().unwrap().len(), 6);

    let _ = std::fs::remove_dir_all(&root);
    std::env::remove_var("CLOSE_CODE_HOME");
    std::env::remove_var("CLOSE_CODE_DATA_DIR");
    std::env::remove_var("CLOSE_PLUGIN_DIR");
}
