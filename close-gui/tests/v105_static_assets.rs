//! v1.0.105 regression: the HTML's local scripts/styles must be served by the
//! REAL router without API credentials, exactly as a WebView requests them.
//!
//! 1.0.104 added `<script src="tool_card.js">` but forgot the matching embedded
//! asset, route and auth exemption. The browser received 401, so live tool cards
//! raised `CloseToolCard is not defined`; history replay then showed fallback
//! cards, producing the apparently inverted live/replay behaviour.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn test_app() -> axum::Router {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().expect("temporary asset-test directory");
    let db = close_gui::db::Db::open_at(&dir.path().join("assets.db")).expect("test DB");
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "asset-test-token".to_string(),
    ));
    router(state)
}

async fn get_public(app: &axum::Router, uri: &str) -> (StatusCode, String, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = response.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, content_type, bytes)
}

/// Extract local `.js` and `.css` URLs from the actual HTML. This deliberately
/// exercises the browser contract rather than duplicating a hand-written list
/// of assets that can drift again.
fn local_assets(html: &str) -> Vec<String> {
    let mut assets = Vec::new();
    for attribute in ["src=\"", "href=\""] {
        let mut rest = html;
        while let Some(at) = rest.find(attribute) {
            rest = &rest[at + attribute.len()..];
            let Some(end) = rest.find('"') else { break };
            let candidate = &rest[..end];
            rest = &rest[end + 1..];
            if !(candidate.ends_with(".js") || candidate.ends_with(".css"))
                || candidate.starts_with("http://")
                || candidate.starts_with("https://")
                || candidate.starts_with("data:")
            {
                continue;
            }
            let uri = if candidate.starts_with('/') {
                candidate.to_string()
            } else {
                format!("/{candidate}")
            };
            if !assets.contains(&uri) {
                assets.push(uri);
            }
        }
    }
    assets
}

#[tokio::test]
async fn every_html_script_and_stylesheet_is_publicly_servable() {
    let app = test_app();
    let (status, _, html_bytes) = get_public(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(html_bytes).expect("UTF-8 index");
    let assets = local_assets(&html);
    // v3.0: the client is five slices now; every one of them must be a public
    // asset or the page boots with a 404 in the middle of the program.
    for required in [
        "/app-core.js",
        "/app-chat.js",
        "/app-tools.js",
        "/app-sessions.js",
        "/app-shell.js",
        "/tool_card.js",
        "/subagent_group.js",
        "/style.css",
    ] {
        assert!(assets.contains(&required.to_string()), "index must reference {required}");
    }

    for uri in assets {
        let (status, content_type, body) = get_public(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} must load without an API token");
        assert!(!body.is_empty(), "{uri} must not be empty");
        if uri.ends_with(".js") {
            assert!(
                content_type.starts_with("application/javascript"),
                "{uri} has wrong Content-Type: {content_type}"
            );
        } else {
            assert!(
                content_type.starts_with("text/css"),
                "{uri} has wrong Content-Type: {content_type}"
            );
        }
    }
}

/// v1.0.122: the boot guard must load BEFORE app.js.
///
/// 1.0.122 shipped an app.js that threw at top level (one stray identifier).
/// The splash-dismissal code lives at the END of app.js, so the app showed
/// "Starting…" forever. `boot-guard.js` exists to break that deadlock, which it
/// can only do if it is parsed first — a regression here would silently restore
/// the white screen.
#[tokio::test]
async fn boot_guard_loads_before_the_app_bundle() {
    let app = test_app();
    let (status, _, html_bytes) = get_public(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(html_bytes).expect("UTF-8 index");
    let guard = html.find("src=\"boot-guard.js\"").expect("boot-guard script tag");
    // v3.0: the client is five slices; the guard must still come before the
    // FIRST of them, or a top-level throw in core.js leaves the splash forever.
    let app_js = html.find("src=\"app-core.js\"").expect("app script tag");
    assert!(guard < app_js, "boot-guard.js must be parsed before the client's first slice");

    let (status, content_type, body) = get_public(&app, "/boot-guard.js").await;
    assert_eq!(status, StatusCode::OK, "boot-guard.js must be servable without a token");
    assert!(content_type.starts_with("application/javascript"));
    let source = String::from_utf8(body).expect("UTF-8 boot guard");
    assert!(source.contains("boot-splash"), "it must know the splash element id");
    assert!(source.contains("boot-error"), "it must render a visible failure box");
}

#[tokio::test]
async fn tool_card_builder_loads_before_the_live_event_handler() {
    let app = test_app();
    let (status, _, html_bytes) = get_public(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(html_bytes).expect("UTF-8 index");
    let builder = html.find("src=\"tool_card.js\"").expect("tool-card script");
    let handler = html.find("src=\"app-core.js\"").expect("app script");
    assert!(builder < handler, "CloseToolCard must exist before app.js executes");

    let (status, content_type, body) = get_public(&app, "/tool_card.js").await;
    assert_eq!(status, StatusCode::OK, "the real builder asset must not be 401/404");
    assert!(content_type.starts_with("application/javascript"));
    let source = String::from_utf8(body).expect("UTF-8 tool-card module");
    assert!(source.contains("CloseToolCard"));
    assert!(source.contains("buildToolCard"));
}
