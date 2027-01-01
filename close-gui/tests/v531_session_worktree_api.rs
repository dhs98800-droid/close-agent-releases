//! v5.3.1 - the session worktree over the GUI HTTP API.
//!
//! POST /api/sessions?worktree=<name> starts a NEW conversation inside a
//! user-visible git worktree: the worktree is created (or reused) in the
//! Close pool, the session's durable cwd is recorded as the worktree path,
//! and GET /api/worktree reports the conversation as being inside it. The
//! test runs against an isolated home + data root and a throwaway git
//! repository; the user's real `~/.close-code` is never touched.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
use close_core::tool::ToolRegistry;
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

struct NoopProvider;
impl ModelProvider for NoopProvider {
    fn id(&self) -> &str {
        "noop"
    }
    fn model(&self) -> &str {
        "noop-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text("ok [DONE]"))
    }
}

/// The state and its API token: every /api/* request needs `Authorization:
/// Bearer <token>`.
fn isolated_state() -> (Arc<ServerState>, String) {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let unique = uuid::Uuid::new_v4();
    let home = std::env::temp_dir().join(format!("close_wt_home_{unique}"));
    let data = std::env::temp_dir().join(format!("close_wt_data_{unique}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    // Only this file's tests run in this binary, so the process-global env
    // is safe to own here.
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let dir = std::env::temp_dir().join(format!("close_wt_db_{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db = close_gui::db::Db::open_at(&dir.join("t.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token.clone()));
    let reg = ProviderRegistry::new();
    reg.register(NoopProvider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), "noop".to_string()), tools);
    (state, token)
}

/// A throwaway git repository with one commit.
fn git_repo() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("close_wt_repo_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("README.md"), "worktree api test\n").unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.invalid"][..],
        &["config", "user.name", "Worktree Test"][..],
        &["add", "."][..],
        &["commit", "-m", "initial"][..],
    ] {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git must be available");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    dir
}

#[tokio::test]
async fn creating_a_session_with_worktree_puts_it_inside_one() {
    let (state, token) = isolated_state();
    let repo = git_repo();
    // session_workspace falls back to the process cwd when no config names a
    // workspace. Only this file's tests run in this binary, so owning the
    // process cwd for the test is safe: the worktrees this test creates are
    // worktrees of the throwaway repo, never of the developer's checkout.
    let previous_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(&repo).unwrap();
    let bearer = move || format!("Bearer {token}");

    let app = router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sessions?worktree=wt-api")
                .header("authorization", bearer())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "create failed: {}",
        String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes())
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let session = json["task_id"]
        .as_str()
        .expect("the session id must be returned")
        .to_string();

    // The conversation is now inside the worktree ...
    let current = close_core::session_worktree::current(&session)
        .expect("the session must be in a worktree");
    let resolved_repo = close_core::worktree::repo_root(&repo).unwrap();
    let expected = close_core::session_worktree::pool_root(&resolved_repo).join("wt-api");
    assert_eq!(current.path, expected, "the worktree path must be the pool path");
    assert_eq!(current.branch, "close/wt/wt-api");
    assert_eq!(current.repo, resolved_repo);
    assert!(expected.exists(), "the worktree must exist on disk");
    // The pool sits inside the repository, NOT under the Close data root
    // (everything under the data root is refused to the tools by the safety
    // classifier and the sandbox).
    assert!(
        current.path.starts_with(&resolved_repo),
        "the worktree must be a workspace path inside the repository"
    );
    let data_root = close_core::journal::data_root();
    assert!(
        !current.path.starts_with(&data_root),
        "the worktree must not live under the data directory ({data_root:?})"
    );

    // ... and the binding survives a restart: the recorded cwd is the
    // worktree, which session_workspace resolves first.
    let recorded = state.db.session_cwd(&session).unwrap().expect("the cwd must be recorded");
    assert!(
        std::path::Path::new(&recorded).starts_with(&expected),
        "recorded cwd {recorded} must be inside {}",
        expected.display()
    );

    // GET /api/worktree reports the same state to the front end.
    let app = router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/worktree?session={session}"))
                .header("authorization", bearer())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["in_worktree"].as_bool(), Some(true));
    assert_eq!(json["worktree"]["branch"].as_str(), Some("close/wt/wt-api"));
    assert_eq!(json["worktree"]["in_worktree"].as_bool(), Some(true));

    // Leaving reports in_worktree: false and keeps the worktree on disk.
    let app = router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/worktree/exit")
                .header("content-type", "application/json")
                .header("authorization", bearer())
                .body(Body::from(format!("{{\"session\":\"{session}\"}}")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        expected.exists(),
        "leaving must keep the worktree on disk (nothing is deleted, nothing is merged)"
    );
    assert!(close_core::session_worktree::current(&session).is_none());

    // A second conversation without ?worktree= stays in its own checkout.
    let app = router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sessions")
                .header("authorization", bearer())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let plain = json["task_id"].as_str().unwrap().to_string();
    assert!(close_core::session_worktree::current(&plain).is_none());

    // A worktree name that cannot be created fails the request cleanly.
    let app = router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sessions?worktree=..%2Fescape")
                .header("authorization", bearer())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    std::env::set_current_dir(previous_cwd).unwrap();
    let _ = std::fs::remove_dir_all(&repo);
}
