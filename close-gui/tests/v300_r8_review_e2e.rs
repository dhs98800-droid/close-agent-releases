//! v3.0 R8-F3: Review with a REAL turn.
//!
//! The R7 suite proved the diff maths on strings. What it could not show is
//! the chain that matters: a turn runs, the tools write two files, the journal
//! records what changed, the ledger attributes it to one session, and the
//! review index therefore has exactly two rows — one created, one modified.
//!
//! The model is the mock provider with a scripted turn (CLOSE_CODE_MOCK_CALLS),
//! so nothing touches the network while every other layer is real: tool
//! execution, the journal, the ledger, the HTTP index.
//!
//! The last assertion closes the loop the criteria care about: the green and
//! red numbers the review row shows are computed from the REAL backup and the
//! REAL file by the same review.js the browser runs.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// CLOSE_CODE_HOME / DATA_DIR / MOCK_* are process-wide.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

async fn get(app: &axum::Router, uri: &str, token: &str) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET {uri}");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(serde_json::json!({}))
}

async fn post(app: &axum::Router, uri: &str, token: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_that_wrote_two_files_leaves_two_review_rows() {
    let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());

    let root = std::env::temp_dir().join(format!("close_r8_review_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let data = root.join("data");
    let work = root.join("work");
    for d in [&home, &data, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");

    // One file the turn CREATES and one it MODIFIES: the review shows both
    // kinds, which is the case a single created file would hide.
    let created = work.join("summary.md");
    let modified = work.join("notes.md");
    std::fs::write(&modified, "one\ntwo\nthree\n").unwrap();

    let calls = serde_json::json!([
        { "name": "write_file", "arguments": { "path": created.to_string_lossy(), "content": "alpha\nbeta\n" } },
        { "name": "write_file", "arguments": { "path": modified.to_string_lossy(), "content": "one\nTWO\nthree\nfour\n" } }
    ]);
    std::env::set_var("CLOSE_CODE_MOCK_CALLS", calls.to_string());

    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&root.join("r8.db")).expect("test DB");
    let token = "review-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    spawn_runtime(state.clone(), command_rx);
    let app = router(state.clone());

    let (status, session) = post(&app, "/api/sessions", &token, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "a session can be created");
    let sid = session["task_id"].as_str().expect("session id").to_string();

    let (status, _) = post(
        &app,
        "/api/chat",
        &token,
        serde_json::json!({ "input": "\u{5199}\u{4e24}\u{4e2a}\u{6587}\u{4ef6}", "session_id": sid, "mode": "do" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the turn is accepted");

    // Wait for the turn to end. A scripted turn is short; 30s is a watchdog,
    // not an expectation.
    let mut final_status = String::new();
    for _ in 0..300 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let st = get(&app, "/api/state", &token).await;
        let s = st["status"].as_str().unwrap_or("").to_string();
        if matches!(s.as_str(), "completed" | "failed" | "cancelled" | "idle") && !s.is_empty() {
            final_status = s;
            break;
        }
    }
    assert_eq!(final_status, "completed", "the turn finished (not hung, not failed)");

    // Both files exist with the content the turn wrote.
    assert_eq!(std::fs::read_to_string(&created).unwrap(), "alpha\nbeta\n", "the created file is real");
    assert_eq!(
        std::fs::read_to_string(&modified).unwrap(),
        "one\nTWO\nthree\nfour\n",
        "the modified file is real"
    );

    let index = get(&app, &format!("/api/deliverables?session={sid}"), &token).await;
    let items = index["items"].as_array().expect("items");
    // The pane must read the field this endpoint actually sends. It used to
    // read "changes", which is why a list of two real files rendered as an
    // empty review -- the R7 tests passed because they never crossed this join.
    let review = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("review.js"),
    )
    .unwrap();
    assert!(
        review.contains("d.items"),
        "review.js must read the list this API returns (items), not a field it never sends"
    );
    assert_eq!(items.len(), 2, "review lists exactly the two files the turn touched");

    let kinds: Vec<&str> = items.iter().map(|i| i["kind"].as_str().unwrap_or("")).collect();
    assert!(kinds.contains(&"created"), "one row is a created file: {kinds:?}");
    assert!(kinds.contains(&"modified"), "one row is a modified file: {kinds:?}");

    let paths: Vec<String> = items
        .iter()
        .map(|i| i["path"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(paths.contains(&created.to_string_lossy().to_string()));
    assert!(paths.contains(&modified.to_string_lossy().to_string()));

    // ---- the numbers on those rows are the real diff -----------------------
    // The modified row carries the turn that changed it; that turn's journal
    // manifest holds the PRE-IMAGE. Reading both files and running the pane's
    // own diff is the claim "green/red equal the real change", not a fixture.
    let modified_row = items
        .iter()
        .find(|i| i["kind"] == "modified")
        .expect("a modified row");
    let task_id = modified_row["task_id"].as_str().expect("task id").to_string();
    let manifest = close_core::journal::load_manifest(&task_id).expect("journal manifest");
    let change = manifest
        .changes
        .iter()
        .find(|c| c.path == modified)
        .expect("the manifest records the modified file");
    let backup = change
        .backup_path
        .as_ref()
        .expect("a modified file keeps its pre-image");
    // The row must carry that path: review diffs the file against it. The API
    // used to omit it, so a modified file was diffed against nothing and every
    // line counted as added.
    let served_backup = modified_row["backup_path"].as_str().unwrap_or("");
    assert_eq!(
        served_backup,
        backup.to_string_lossy(),
        "the review row carries the pre-image it must diff against"
    );
    let before = std::fs::read_to_string(backup).unwrap();
    let after = std::fs::read_to_string(&modified).unwrap();
    assert_eq!(before, "one
two
three
", "the pre-image is what the file held before the turn");

    let js = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("review.js"),
    )
    .unwrap();
    let script = format!(
        r#"var self = {{}};
{js}
var mod = self.CloseReview.lineDiff({before}, {after});
print(mod.adds + '/' + mod.dels);
var add = self.CloseReview.lineDiff('', {created});
print(add.adds + '/' + add.dels);
"#,
        js = js,
        before = serde_json::to_string(&before).unwrap(),
        after = serde_json::to_string(&after).unwrap(),
        created = serde_json::to_string(&std::fs::read_to_string(&created).unwrap()).unwrap()
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0], "2/1",
        "the modified row's green/red counts are the real change (TWO and four added, two removed)"
    );
    assert_eq!(
        lines[1], "2/0",
        "a created file is everything added, nothing removed"
    );
}
