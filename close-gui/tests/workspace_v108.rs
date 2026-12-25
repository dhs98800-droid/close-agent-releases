//! v1.0.108 — the second audit's findings, pinned as tests.
//!
//! Three of the four are invisible to the old suite on purpose: it only ever
//! asserted headers on the *content* origin, never on the app's own document,
//! and it never asked what happened to a root-relative asset in a local page.
//! Each test here fails against 1.0.107 and passes against 1.0.108.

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
    let dir = std::env::temp_dir().join(format!("close_ws108_{tag}_{}_{}", std::process::id(), n));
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
        "test-token-v108".to_string(),
    ));
    *st.workspace.roots.lock() = roots;
    st
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

fn header<'a>(resp: &'a axum::response::Response, name: &str) -> String {
    resp.headers()
        .get(name)
        .map(|v| v.to_str().unwrap_or_default().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// P1: the app's own document
// ---------------------------------------------------------------------------

/// The app UI is served over loopback HTTP, where `tauri.conf.json`'s CSP does
/// not apply. It used to answer with `content-type` and nothing else, so the
/// real window could be framed by any page that knew the port (8787 by
/// default) and its buttons redressed. It must now refuse framing and carry a
/// policy of its own — while still allowing the workspace content origin to be
/// framed *by* it.
#[tokio::test]
async fn app_document_refuses_framing_and_ships_a_policy() {
    let dir = temp_dir("appdoc");
    let st = state_with(&dir, vec![dir.clone()]);
    let app = close_gui::server::router(st);

    let resp = get(&app, "/").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let csp = header(&resp, "content-security-policy");
    assert!(!csp.is_empty(), "the app document must carry a CSP");
    for needle in [
        "frame-ancestors 'none'",
        "object-src 'none'",
        "script-src 'self'",
        "base-uri 'self'",
        "form-action 'none'",
    ] {
        assert!(csp.contains(needle), "missing {needle} in: {csp}");
    }
    // The workspace pane is an iframe on another loopback port: break this and
    // the whole feature goes blank.
    assert!(
        csp.contains("frame-src http://127.0.0.1:*"),
        "the workspace content origin must stay framable: {csp}"
    );
    assert_eq!(header(&resp, "x-frame-options").to_ascii_uppercase(), "DENY");
    assert_eq!(header(&resp, "x-content-type-options"), "nosniff");
    assert_eq!(header(&resp, "referrer-policy"), "no-referrer");

    let body = body_text(resp).await;
    assert!(body.contains("workspace.js"), "the real UI must be what was served");
}

// ---------------------------------------------------------------------------
// P3: root-relative assets in a local document
// ---------------------------------------------------------------------------

/// `<script src="/app.js">` in a local HTML file used to 403: `/` means the
/// content origin's root, which no handle owns. The handle now rewrites those
/// refs into `__root/` and maps them back to the document's own folder — with
/// the same traversal and private-state guards as any other sibling asset.
#[tokio::test]
async fn local_root_relative_assets_resolve_inside_the_document_folder() {
    let dir = temp_dir("rootrel");
    let page_dir = dir.join("site");
    std::fs::create_dir_all(&page_dir).unwrap();
    std::fs::write(
        page_dir.join("page.html"),
        "<html><head><script src=\"/app.js\"></script></head><body>ok</body></html>",
    )
    .unwrap();
    std::fs::write(page_dir.join("app.js"), "window.__ran = true;").unwrap();
    std::fs::write(dir.join("outside.txt"), "secret").unwrap();

    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45681;
    let app = close_gui::workspace::content_router(st.clone());

    let url = st.workspace.url_for_path(&page_dir.join("page.html")).unwrap();
    let idx = url.find("/d/").unwrap();
    let base = url[idx..].to_string();
    let handle = base
        .trim_start_matches("/d/")
        .split('/')
        .next()
        .unwrap()
        .to_string();

    let doc = get(&app, &base).await;
    assert_eq!(doc.status(), StatusCode::OK);
    let html = body_text(doc).await;
    assert!(
        html.contains(&format!("/d/{handle}/__root/app.js")),
        "root-relative refs must be repointed at the handle: {html}"
    );

    let asset = get(&app, &format!("/d/{handle}/__root/app.js")).await;
    assert_eq!(asset.status(), StatusCode::OK, "the asset must load");
    assert_eq!(body_text(asset).await, "window.__ran = true;");

    // …and `__root` is not an escape hatch.
    for bad in [
        format!("/d/{handle}/__root/../outside.txt"),
        format!("/d/{handle}/__root/%2e%2e/outside.txt"),
        format!("/d/{handle}/../outside.txt"),
    ] {
        let resp = get(&app, &bad).await;
        assert!(
            resp.status() == StatusCode::FORBIDDEN || resp.status() == StatusCode::NOT_FOUND,
            "{bad} must not escape the document folder, got {}",
            resp.status()
        );
        let body = body_text(resp).await;
        assert!(!body.contains("secret"), "{bad} leaked the parent file: {body}");
    }
}

/// A configured workspace root is a restriction, not a hint: with
/// `tools.allowed_dirs = [~/projects]` the Files view and `workspace_open` must
/// not keep serving the whole home directory (1.0.107 appended `$HOME` and the
/// cwd unconditionally, so the setting did nothing).
#[tokio::test]
async fn configured_roots_exclude_the_home_directory() {
    let dir = temp_dir("roots");
    let project = dir.join("projects");
    std::fs::create_dir_all(&project).unwrap();
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let st = state_with(&dir, vec![project.clone()]);

    let live = st.workspace.roots_snapshot();
    assert!(
        live.iter().any(|r| r.contains("projects")),
        "the configured root must be present: {live:?}"
    );
    assert!(
        !live.iter().any(|r| r.ends_with("/home")),
        "an unrelated home directory must not appear: {live:?}"
    );

    let refused = close_gui::workspace::resolve_path(
        &home.join("notes.txt").to_string_lossy(),
        &[project.clone()],
    );
    assert!(refused.is_err(), "a home path outside the roots must be refused");
}
