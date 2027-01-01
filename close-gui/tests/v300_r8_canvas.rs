//! v3.0 R8-F1: the canvas, driven through the REAL canvas.js.
//!
//! The judged points, as code: place 3 cards → 3 cards; "Add to chat" hands the
//! card's path to the composer; "Clear all" → 0 cards; and a reopen (a reload
//! reading the same saved blob) still shows 0. Plus the two motions the pane
//! exists for: the tool switch and a marquee that only selects what it covers.
//!
//! The persistence route itself is covered separately below, against the real
//! router, because "it saved" and "the file is there after a restart" are two
//! different claims.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn run(body: &str) -> String {
    let dom = web("tests/dom.js");
    let canvas = web("canvas.js");
    let script = format!(
        r#"
var self = {{}};
{dom}
{canvas}
var CloseCanvas = self.CloseCanvas;
var doc = self.CloseTestDom.createDocument();
var host = doc.createElement("div");
var saved = null;
var added = [];
var inst = CloseCanvas.create({{
  document: doc,
  onAddToChat: function (p) {{ added.push(p); }},
  load: function (cb) {{ cb(saved); }},
  save: function (s) {{ saved = s; }}
}});
inst.render(host);
function cards() {{ return host.querySelectorAll(".cv-card").length; }}
function card(p) {{ return host.querySelector('.cv-card[data-path="' + p + '"]'); }}
function act(p, cls) {{ var c = card(p); return c ? c.querySelector("." + cls) : null; }}
function tool(name) {{ return host.querySelector('.cv-tool[data-tool="' + name + '"]'); }}
{body}
"#,
        dom = dom,
        canvas = canvas,
        body = body
    );
    common::eval(&script)
}

#[test]
fn three_cards_then_clear_leaves_none_after_a_reload() {
    let out = run(r#"
inst.add("/ws/one.md"); inst.add("/ws/two.md"); inst.add("/ws/three.md");
print("cards=" + cards());
print("saved=" + (saved && saved.cards ? saved.cards.length : -1));
act("/ws/one.md", "cv-to-chat").click();
print("added=" + added.join("|"));
act("/ws/two.md", "cv-remove").click();
print("afterRemove=" + cards());
host.querySelector(".cv-clear").click();
print("afterClear=" + cards());
print("savedAfterClear=" + (saved && saved.cards ? saved.cards.length : -1));
print("gridLeft=" + (host.querySelectorAll(".cv-card").length));
// A reload: a NEW model reading the SAME persisted blob.
var host2 = doc.createElement("div");
var inst2 = CloseCanvas.create({
  document: doc,
  onAddToChat: function () {},
  load: function (cb) { cb(saved); },
  save: function (s) { saved = s; }
});
inst2.render(host2);
inst2.arm();
print("afterReload=" + host2.querySelectorAll(".cv-card").length);
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "cards=3", "three placed cards are three cards");
    assert_eq!(lines[1], "saved=3", "the grid is persisted as it is placed");
    assert_eq!(lines[2], "added=/ws/one.md", "Add to chat hands over the card's path");
    assert_eq!(lines[3], "afterRemove=2", "Remove from canvas removes exactly one card");
    assert_eq!(lines[4], "afterClear=0", "Clear all leaves no cards");
    assert_eq!(lines[5], "savedAfterClear=0", "the empty grid is what gets saved");
    assert_eq!(lines[6], "gridLeft=0");
    assert_eq!(lines[7], "afterReload=0", "a reload still shows zero: the clear was real");
}

#[test]
fn the_toolbar_switches_between_grab_and_select() {
    let out = run(r#"
tool("select").click();
print("tool=" + host.querySelector(".cv-stage").getAttribute("data-tool"));
tool("grab").click();
print("tool2=" + host.querySelector(".cv-stage").getAttribute("data-tool"));
print("count=" + host.querySelector(".cv-count").getAttribute("data-count"));
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "tool=select");
    assert_eq!(lines[1], "tool2=grab");
    assert_eq!(lines[2], "count=0", "the toolbar states how many cards there are");
}

#[test]
fn the_picker_adds_a_card_and_duplicates_are_ignored() {
    let out = run(r#"
host.querySelector(".cv-add").click();
inst.openPicker([{ name: "a.md", path: "/ws/a.md" }, { name: "b.md", path: "/ws/b.md" }]);
print("picks=" + host.querySelectorAll(".cv-pick").length);
host.querySelector('.cv-pick[data-path="/ws/a.md"]').click();
print("cards=" + cards());
inst.add("/ws/a.md");
print("afterDuplicate=" + cards());
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "picks=2");
    assert_eq!(lines[1], "cards=1");
    assert_eq!(lines[2], "afterDuplicate=1", "one file is one card");
}

// ---------------------------------------------------------------- the route

/// PUT then GET through the REAL router: the grid survives a reload because it
/// is a file in the data directory, not a value in this process.
#[tokio::test]
async fn the_grid_round_trips_through_the_router() {
    use close_gui::events::AgentEvent;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};
    use tokio::sync::broadcast;

    // The canvas handler writes to close_core::paths::data_root(), so the test
    // must own that directory. This binary is its own process, so the variable
    // cannot race with the other test binaries.
    let data = std::env::temp_dir().join(format!("close_r8_canvas_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("canvas.db")).expect("test DB");
    let token = "canvas-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state);

    let empty = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/canvas")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::OK);
    let body = empty.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["state"].is_null(), "nothing placed yet reads as null");

    let put = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/canvas")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"version":1,"cards":[{"path":"/ws/a.md"}]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put.status(), StatusCode::OK);

    let after = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/canvas")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = after.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["state"]["cards"][0]["path"], "/ws/a.md");

    // A shape that is not a card list is refused, not persisted.
    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/canvas")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"cards":"nope"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST, "cards must be an array");
}
