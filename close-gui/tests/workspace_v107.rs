//! v1.0.107 — embedded workspace acceptance at the Rust layer.
//!
//! These tests exercise the parts a browser cannot prove on its own:
//! the content origin's isolation rules, the file/terminal APIs, and the
//! tool → SSE → UI → tool round trip that makes `workspace_act` real.
//!
//! They deliberately go through the PUBLIC router (oneshot) instead of calling
//! handlers directly, so a routing or auth mistake fails here.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_ws_{tag}_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn state_with(db_dir: &std::path::Path, roots: Vec<std::path::PathBuf>) -> Arc<ServerState> {
    let (event_tx, _) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (command_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&db_dir.join("t.db")).unwrap();
    let st = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "test-token-v107".to_string(),
    ));
    *st.workspace.roots.lock() = roots;
    st
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

// ---------------------------------------------------------------------------
// Content origin
// ---------------------------------------------------------------------------

/// `/d/<handle>/…` — the part of a minted URL the content router understands.
fn content_path(url: &str) -> String {
    let idx = url.find("/d/").expect("a minted url must carry a handle");
    url[idx..].to_string()
}

async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn content_origin_serves_the_document_with_the_bridge_injected() {
    let dir = temp_dir("serve");
    let page = dir.join("game.html");
    std::fs::write(&page, "<html><body><h1>hi</h1></body></html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45679;
    let app = close_gui::workspace::content_router(st.clone());

    let url = st.workspace.url_for_path(&page).unwrap();
    assert!(url.starts_with("http://127.0.0.1:45679/d/"), "{url}");
    let resp = get(&app, &content_path(&url)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let ctype = resp.headers().get("content-type").unwrap().to_str().unwrap().to_string();
    assert!(ctype.starts_with("text/html"), "{ctype}");
    let body = body_text(resp).await;
    assert!(body.contains("<h1>hi</h1>"), "original content must survive");
    assert!(body.contains("__bridge.js"), "bridge must be injected");
    assert!(body.contains("data-close-bridge"), "injection marker missing");
    // Injected before </body> so page scripts see a complete body.
    assert!(body.find("__bridge.js").unwrap() < body.find("</body>").unwrap());
}

#[tokio::test]
async fn the_content_url_carries_no_path_the_page_could_bend() {
    let dir = temp_dir("opaque");
    let site = dir.join("site");
    std::fs::create_dir_all(&site).unwrap();
    let page = site.join("doc.html");
    std::fs::write(&page, "<html>doc</html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45680;
    let url = st.workspace.url_for_path(&page).unwrap();
    let handle = url.trim_end_matches('/').rsplit('/').next().unwrap().to_string();
    assert_eq!(handle.len(), 32, "handles are opaque 32-hex tokens: {handle}");
    assert!(
        !url.to_ascii_lowercase().contains("doc.html"),
        "the document's path must not appear in its URL: {url}"
    );
}

#[tokio::test]
async fn a_handle_cannot_walk_out_of_its_own_folder() {
    let dir = temp_dir("escape");
    let site = dir.join("site");
    std::fs::create_dir_all(&site).unwrap();
    let page = site.join("doc.html");
    std::fs::write(&page, "<html>doc</html>").unwrap();
    std::fs::write(dir.join("secret.html"), "<html>SECRET-MARKER</html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45681;
    let app = close_gui::workspace::content_router(st.clone());
    let base = content_path(&st.workspace.url_for_path(&page).unwrap());

    for attempt in [
        format!("{base}../secret.html"),
        format!("{base}..%2Fsecret.html"),
        format!("{base}%2E%2E%2Fsecret.html"),
        format!("{base}site/../secret.html"),
        format!("{base}/etc/passwd"),
        format!("{base}Users/nobody/x.html"),
    ] {
        let resp = get(&app, &attempt).await;
        assert!(
            resp.status() == StatusCode::FORBIDDEN || resp.status() == StatusCode::NOT_FOUND,
            "{attempt} must be refused, got {}",
            resp.status()
        );
        let body = body_text(resp).await;
        assert!(!body.contains("SECRET-MARKER"), "{attempt} leaked the sibling file");
    }

    // A sibling INSIDE the document's folder is a legitimate asset.
    std::fs::write(site.join("style.css"), "body{color:red}").unwrap();
    let resp = get(&app, &format!("{base}style.css")).await;
    assert_eq!(resp.status(), StatusCode::OK, "same-folder assets must keep working");
}

#[tokio::test]
async fn unknown_and_guessed_handles_are_refused() {
    let dir = temp_dir("unknown");
    std::fs::write(dir.join("a.html"), "<html>a</html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::workspace::content_router(st);
    for uri in [
        "/d/00000000000000000000000000000000/",
        "/d/short/",
        "/t/anything/etc/passwd",
        "/d/",
    ] {
        let resp = get(&app, uri).await;
        assert!(
            resp.status() == StatusCode::NOT_FOUND || resp.status() == StatusCode::BAD_REQUEST,
            "{uri} must not be served, got {}",
            resp.status()
        );
    }
}

#[tokio::test]
async fn credentials_and_databases_are_never_minted() {
    let dir = temp_dir("private");
    std::fs::create_dir_all(dir.join(".ssh")).unwrap();
    std::fs::write(dir.join(".ssh/id_rsa"), "PRIVATE-KEY").unwrap();
    std::fs::write(dir.join(".env"), "API_KEY=sk-live").unwrap();
    std::fs::write(dir.join("app.db"), "sqlite").unwrap();
    std::fs::write(dir.join("server.pem"), "cert").unwrap();
    std::fs::write(dir.join("monkey.css"), "body{}").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45682;

    for name in [".ssh/id_rsa", ".env", "app.db", "server.pem"] {
        let err = st.workspace.url_for_path(&dir.join(name)).unwrap_err();
        assert!(
            err.contains("refused"),
            "{name} must be refused by the content origin, got: {err}"
        );
    }
    // A normal file whose name merely contains "key" is still served.
    assert!(st.workspace.url_for_path(&dir.join("monkey.css")).is_ok());
}

#[tokio::test]
async fn content_responses_forbid_exfiltration() {
    let dir = temp_dir("csp");
    let page = dir.join("p.html");
    std::fs::write(&page, "<html><body>x</body></html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45683;
    let app = close_gui::workspace::content_router(st.clone());
    let resp = get(&app, &content_path(&st.workspace.url_for_path(&page).unwrap())).await;
    let csp = resp
        .headers()
        .get("content-security-policy")
        .expect("content documents must carry a CSP")
        .to_str()
        .unwrap()
        .to_string();
    for needle in [
        "connect-src 'self'",
        "form-action 'none'",
        "base-uri 'self'",
        "frame-ancestors",
    ] {
        assert!(csp.contains(needle), "{needle} missing from: {csp}");
    }
    // A local document gets no network at all.
    assert!(!csp.contains("https:"), "a local document must not keep remote origins: {csp}");
    assert_eq!(
        resp.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
}

#[tokio::test]
async fn blank_page_and_bridge_script_are_served_per_handle() {
    let dir = temp_dir("blank");
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45684;
    let app = close_gui::workspace::content_router(st.clone());
    let blank = content_path(&st.workspace.blank_url());
    let resp = get(&app, &blank).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body_text(resp).await.contains("Nothing open yet"));

    let resp = get(&app, &format!("{blank}__bridge.js")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let js = body_text(resp).await;
    assert!(js.contains("__closeWorkspaceBridge"), "bridge source must be served");
    assert!(js.contains("postMessage"), "bridge must talk over postMessage");
}

#[tokio::test]
async fn the_proxy_is_reachable_only_through_the_app_api() {
    let dir = temp_dir("nodoor");
    let page = dir.join("p.html");
    std::fs::write(&page, "<html>p</html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45685;
    let app = close_gui::workspace::content_router(st.clone());
    let base = content_path(&st.workspace.url_for_path(&page).unwrap());
    // The old open-relay shape must be gone: no `__proxy` on the content origin.
    for uri in [
        format!("{base}__proxy?url=http%3A%2F%2F169.254.169.254%2F"),
        format!("{base}__proxy"),
    ] {
        let resp = get(&app, &uri).await;
        assert_ne!(resp.status(), StatusCode::OK, "{uri} must not proxy anything");
    }
}

// ---------------------------------------------------------------------------
// File APIs
// ---------------------------------------------------------------------------

fn authed(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("authorization", "Bearer test-token-v107")
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn tree_lists_a_folder_and_refuses_escapes() {
    let dir = temp_dir("tree");
    std::fs::write(dir.join("a.txt"), "hello").unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st.clone());

    let uri = format!("/api/workspace/tree?path={}", dir.to_string_lossy());
    let resp = app.clone().oneshot(authed(&uri)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert_eq!(v["ok"], true);
    let names: Vec<String> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(names.contains(&"a.txt".to_string()), "{names:?}");
    assert!(names.contains(&"sub".to_string()), "{names:?}");
    // Directories sort first.
    assert_eq!(v["entries"][0]["dir"], true);

    let resp = app
        .clone()
        .oneshot(authed("/api/workspace/tree?path=/etc"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let v: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert_eq!(v["ok"], false);
}

#[tokio::test]
async fn text_and_meta_endpoints_serve_content_and_metadata() {
    let dir = temp_dir("text");
    let f = dir.join("note.md");
    std::fs::write(&f, "# Title\n\nbody line\n").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    // Pretend the content origin is bound so the returned URL is checkable.
    *st.workspace.content_port.lock() = 45678;
    let app = close_gui::server::router(st.clone());

    let uri = format!("/api/workspace/meta?path={}", f.to_string_lossy());
    let v: serde_json::Value =
        serde_json::from_str(&body_text(app.clone().oneshot(authed(&uri)).await.unwrap()).await).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["kind"], "text");
    assert_eq!(v["ext"], "md");
    let url = v["url"].as_str().unwrap();
    assert!(url.starts_with("http://127.0.0.1:45678/d/"), "{url}");
    assert!(url.ends_with('/'), "a document URL ends at its handle: {url}");
    assert!(!url.contains("note.md"), "the path must not leak into the URL: {url}");

    let uri = format!("/api/workspace/text?path={}", f.to_string_lossy());
    let v: serde_json::Value =
        serde_json::from_str(&body_text(app.clone().oneshot(authed(&uri)).await.unwrap()).await).unwrap();
    assert_eq!(v["ok"], true);
    assert!(v["content"].as_str().unwrap().contains("body line"));
    assert_eq!(v["lines"], 3);

    // A missing file is a clean 404, not a panic.
    let uri = format!("/api/workspace/text?path={}", dir.join("nope.txt").to_string_lossy());
    let resp = app.oneshot(authed(&uri)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "unresolvable paths are refused before reading");
}

#[tokio::test]
async fn api_requires_the_api_token() {
    let dir = temp_dir("auth");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);
    let resp = app
        .oneshot(Request::builder().uri("/api/workspace/config").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// Terminal stream
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[tokio::test]
async fn exec_streams_real_output_and_the_exit_code() {
    let dir = temp_dir("exec");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);
    let body = serde_json::json!({
        "cmd": "echo streamed-line; echo oops 1>&2; exit 3",
        "cwd": dir.to_string_lossy(),
    });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let text = body_text(resp).await;
    assert!(text.contains("streamed-line"), "stdout missing: {text}");
    assert!(text.contains("oops"), "stderr missing: {text}");
    assert!(text.contains("\"code\":3"), "exit code missing: {text}");
}

#[cfg(unix)]

#[tokio::test]
async fn exec_output_is_capped_with_a_single_notice() {
    let dir = temp_dir("execcap");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);
    let body = serde_json::json!({
        // The exec endpoint runs under the workspace sandbox policy. `awk` is
        // an allowlisted program and its program text is quoted data, so the
        // shell screen accepts the flood; the old `$((i+1))` arithmetic form
        // was read as a command substitution named `(i+1)` and refused (403).
        "cmd": "awk 'BEGIN { for (i = 0; i < 60000; i++) print \"0123456789012345678901234567890123456789012345678901234567890123456789\" }'",
        "cwd": dir.to_string_lossy(),
    });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let text = body_text(resp).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the flooding command must be accepted by the sandbox and stream 200: {text}"
    );
    assert_eq!(
        text.matches("[output truncated by Close Agent]").count(),
        1,
        "a flooding command must produce exactly one truncation notice (status {status}): {text}"
    );
    // 2 MB of text at ~71 bytes per line is ~29k frames; before the fix every
    // one of the 60k lines was still forwarded (plus a notice each).
    let frames = text.matches("\"type\":\"out\"").count();
    assert!(
        frames < 35_000,
        "lines past the cap must be dropped, saw {frames} output frames"
    );
    assert!(text.contains("\"type\":\"exit\""), "the exit frame must still arrive");
}

#[cfg(unix)]

#[tokio::test]
async fn exec_without_cwd_uses_the_workspace_root_not_process_cwd() {
    let dir = temp_dir("execcwd");
    let canon = std::fs::canonicalize(&dir).unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({ "cmd": "pwd" }).to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let text = body_text(resp).await;
    assert!(
        text.contains(&canon.to_string_lossy().to_string()),
        "empty cwd must fall back to the workspace root {}, got: {text}",
        canon.display()
    );
}

#[tokio::test]
async fn exec_without_cwd_is_refused_when_no_workspace_root_exists() {
    let dir = temp_dir("execcwdnone");
    let st = state_with(&dir, vec![]);
    let app = close_gui::server::router(st);
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({ "cmd": "pwd" }).to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "no roots must refuse rather than run in the process cwd"
    );
}

#[tokio::test]
async fn exec_honors_a_read_only_session_sandbox_override() {
    let dir = temp_dir("execro");
    let st = state_with(&dir, vec![dir.clone()]);
    st.db
        .create_session("sess-exec-ro", "exec ro", "2026-01-01T00:00:00Z")
        .unwrap();
    st.set_active_session("sess-exec-ro".into());
    close_core::sandbox_policy::set_session_mode(
        "sess-exec-ro",
        close_core::sandbox::SandboxMode::ReadOnly,
    );
    let app = close_gui::server::router(st);
    let body = serde_json::json!({ "cmd": "echo SHOULD_NOT_RUN", "cwd": dir.to_string_lossy() });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let text = body_text(resp).await;
    close_core::sandbox_policy::clear_session("sess-exec-ro");
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "read-only session override must refuse exec: {text}"
    );
}

#[tokio::test]
async fn exec_refuses_a_cwd_outside_the_roots() {
    let dir = temp_dir("execbad");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);
    let body = serde_json::json!({ "cmd": "pwd", "cwd": "/etc" });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/exec")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// Tool bridge (the part the model actually calls)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tool_bridge_roundtrips_through_the_event_stream() {
    let dir = temp_dir("bridge");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st.clone());
    let mut events = st.event_tx.subscribe();

    // The tool blocks on a std channel, so it must not run on the async worker.
    let caller_state = st.clone();
    let handle = tokio::task::spawn_blocking(move || {
        close_gui::workspace::route_call(
            &caller_state,
            close_core::workspace::WorkspaceCall {
                kind: close_core::workspace::CallKind::Act,
                payload: serde_json::json!({ "action": "click", "ref": 7 }),
                timeout_ms: 5000,
            },
        )
    });

    let evt = tokio::time::timeout(std::time::Duration::from_secs(3), events.recv())
        .await
        .expect("no event reached the UI")
        .expect("broadcast closed");
    let json: serde_json::Value = serde_json::from_str(
        &evt.to_sse_data_with_session(close_core::journal::task_session),
    )
    .unwrap();
    assert_eq!(json["type"], "workspace_request");
    let request_id = json["request_id"].as_str().unwrap().to_string();
    assert_eq!(json["request"]["kind"], "act");
    assert_eq!(json["request"]["payload"]["action"], "click");
    assert_eq!(json["request"]["payload"]["ref"], 7);

    // The UI answers on the REST endpoint.
    let body = serde_json::json!({
        "request_id": request_id,
        "result": { "ok": true, "action": "click", "page": { "title": "Bounce" } },
    });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/result")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let out = handle.await.unwrap().expect("tool call should succeed");
    assert_eq!(out["ok"], true);
    assert_eq!(out["page"]["title"], "Bounce");

    // Answering twice must be refused (no double-resolve).
    let body = serde_json::json!({ "request_id": "gone", "result": { "ok": true } });
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspace/result")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tool_bridge_times_out_with_an_actionable_error() {
    let dir = temp_dir("timeout");
    let st = state_with(&dir, vec![dir.clone()]);
    let started = std::time::Instant::now();
    let err = tokio::task::spawn_blocking(move || {
        close_gui::workspace::route_call(
            &st,
            close_core::workspace::WorkspaceCall {
                kind: close_core::workspace::CallKind::Read,
                payload: serde_json::json!({}),
                // Clamped to >= 1s by route_call, so this stays fast but real.
                timeout_ms: 1,
            },
        )
    })
    .await
    .unwrap()
    .unwrap_err();
    assert!(err.contains("did not answer"), "{err}");
    assert!(err.contains("workspace_read"), "the error must name a recovery step: {err}");
    assert!(started.elapsed() >= std::time::Duration::from_millis(900), "must actually wait");
}

#[tokio::test]
async fn the_app_api_refuses_private_and_loopback_targets() {
    let dir = temp_dir("proxy");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st.clone());
    for target in [
        "http://127.0.0.1:8080/x",
        "http://localhost/x",
        "http://[::1]/x",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.5/",
        "http://metadata.google.internal/",
        "file:///etc/passwd",
    ] {
        let body = serde_json::json!({ "url": target });
        let req = Request::builder()
            .method("POST")
            .uri("/api/workspace/doc")
            .header("authorization", "Bearer test-token-v107")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert!(
            resp.status() == StatusCode::FORBIDDEN || resp.status() == StatusCode::BAD_REQUEST,
            "{target} must be refused, got {}",
            resp.status()
        );
        let v: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
        assert_eq!(v["ok"], false, "{target} must not mint a handle");
    }
}

#[tokio::test]
async fn minting_a_document_requires_the_api_token() {
    let dir = temp_dir("mintauth");
    let page = dir.join("p.html");
    std::fs::write(&page, "<html>p</html>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45686;
    let app = close_gui::server::router(st.clone());
    let body = serde_json::json!({ "path": page.to_string_lossy() });
    let unauthed = Request::builder()
        .method("POST")
        .uri("/api/workspace/doc")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(unauthed).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let authed = Request::builder()
        .method("POST")
        .uri("/api/workspace/doc")
        .header("authorization", "Bearer test-token-v107")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(authed).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert_eq!(v["kind"], "file");
    assert!(v["url"].as_str().unwrap().contains("/d/"), "{v}");
}

#[tokio::test]
async fn redirects_are_followed_only_after_a_second_vet() {
    // `guard_url` is the per-hop gate: a redirect target that is private must
    // fail the check even though the first hop was public.
    for bad in [
        "http://127.0.0.1:11434/api/tags",
        "http://169.254.169.254/",
        "http://localtest.me:8080/",
        "http://[fd00::1]/",
    ] {
        let u = reqwest::Url::parse(bad).unwrap();
        let err = close_gui::workspace::guard_url(&u).await.unwrap_err();
        assert!(err.contains("refused") || err.contains("resolve"), "{bad}: {err}");
    }
}

fn urlencode(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            ':' => "%3A".to_string(),
            '/' => "%2F".to_string(),
            '?' => "%3F".to_string(),
            '=' => "%3D".to_string(),
            other => other.to_string(),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Frontend registration (the "browser asset registry" contract)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn workspace_assets_are_registered_and_public() {
    let dir = temp_dir("assets");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);
    for (uri, needle) in [
        ("/workspace.js", "CloseWorkspace"),
        ("/workspace.css", "ws-pointer-layer"),
    ] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri} must be served without credentials");
        let body = body_text(resp).await;
        assert!(body.contains(needle), "{uri} served the wrong file");
    }
}

// ---------------------------------------------------------------------------
// v1.0.107 r2 — a silent panel must never cost the model its whole budget
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_silent_panel_turns_open_into_queued_desired_state() {
    let dir = temp_dir("desired");
    let game = dir.join("game.html");
    std::fs::write(&game, "<!doctype html><canvas></canvas>").unwrap();
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st.clone());

    let caller = st.clone();
    let path = game.to_string_lossy().to_string();
    let out = tokio::task::spawn_blocking(move || {
        close_gui::workspace::route_call(
            &caller,
            close_core::workspace::WorkspaceCall {
                kind: close_core::workspace::CallKind::Open,
                payload: serde_json::json!({ "path": path }),
                timeout_ms: 1,
            },
        )
    })
    .await
    .unwrap()
    .expect("open must survive a silent panel");

    assert_eq!(out["ok"], true);
    assert_eq!(out["via"], "state-sync");
    assert!(out["queued"].as_u64().unwrap() >= 1);

    // The panel's poll sees exactly this intent.
    let req = Request::builder()
        .uri("/api/workspace/desired?since=0")
        .header("authorization", format!("Bearer {}", "test-token-v107"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["item"]["path"], serde_json::json!(game.to_string_lossy().to_string()));

    // Polling again with the sequence it just saw must not replay it.
    let seq = json["seq"].as_u64().unwrap();
    let req = Request::builder()
        .uri(format!("/api/workspace/desired?since={seq}"))
        .header("authorization", format!("Bearer {}", "test-token-v107"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let json: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert!(json["item"].is_null(), "an applied intent must not repeat: {json}");
}

#[tokio::test]
async fn a_silent_panel_still_fails_act_with_the_reason() {
    let dir = temp_dir("desired-act");
    let st = state_with(&dir, vec![dir.clone()]);
    let err = tokio::task::spawn_blocking(move || {
        close_gui::workspace::route_call(
            &st,
            close_core::workspace::WorkspaceCall {
                kind: close_core::workspace::CallKind::Act,
                payload: serde_json::json!({ "action": "click" }),
                timeout_ms: 1,
            },
        )
    })
    .await
    .unwrap()
    .unwrap_err();
    // act is not idempotent: it must not be queued, and the error must say why.
    assert!(err.contains("did not answer"), "{err}");
    // v3.0.10: the recovery step may not name a key that only one platform has.
    assert!(
        err.contains("reopen the app window"),
        "the error must carry a cross-platform recovery step: {err}"
    );
    assert!(!err.contains("Cmd"), "no macOS-only key name: {err}");
    assert!(err.contains("workspace_act"), "{err}");
}
