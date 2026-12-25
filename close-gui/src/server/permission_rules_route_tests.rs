use super::*;

use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use tower::ServiceExt;

static ENV_LOCK: Mutex<()> = Mutex::new(());

const TOKEN: &str = "permission-rules-test-token";

struct Sandbox {
    dir: tempfile::TempDir,
    app: axum::Router,
    // Held for the whole test: CLOSE_CODE_HOME / CLOSE_PERMISSION_* are
    // process-wide, so a second test must not change them mid-request.
    _env: MutexGuard<'static, ()>,
}

impl Sandbox {
    fn new(allow_env: Option<&str>, deny_env: Option<&str>) -> Self {
        let env = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("CLOSE_CODE_HOME", dir.path());
        for (key, value) in [
            (PERMISSION_RULES_ALLOW_ENV, allow_env),
            (PERMISSION_RULES_DENY_ENV, deny_env),
        ] {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        // The seed snapshot is process-global (it mirrors what boot did);
        // each test starts from "nothing was seeded".
        *SEEDED_PERMISSION_RULES.lock().unwrap() = None;
        let db = crate::db::Db::open_at(&dir.path().join("rules.db")).expect("db");
        let (event_tx, _events) = tokio::sync::broadcast::channel::<crate::events::AgentEvent>(8);
        let (command_tx, _commands) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(crate::state::ServerState::new_with_db_and_token(
            event_tx,
            command_tx,
            db,
            TOKEN.to_string(),
        ));
        Self {
            dir,
            app: router(state),
            _env: env,
        }
    }

    /// The file the route writes, i.e. what the next launch would read.
    fn rules_file(&self) -> std::path::PathBuf {
        self.dir.path().join(PERMISSION_RULES_FILE)
    }

    async fn call(
        &self,
        method: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let builder = Request::builder()
            .method(method)
            .uri("/api/permission/rules")
            .header("authorization", format!("Bearer {TOKEN}"));
        let request = match body {
            Some(value) => builder
                .header("content-type", "application/json")
                .body(Body::from(value.to_string()))
                .expect("request"),
            None => {
                let builder = builder.header("content-length", "0");
                builder.body(Body::empty()).expect("request")
            }
        };
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    async fn get(&self) -> (StatusCode, serde_json::Value) {
        self.call("GET", None).await
    }

    async fn put(&self, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        self.call("PUT", Some(body)).await
    }
}

fn strings(value: &serde_json::Value, field: &str) -> Vec<String> {
    value[field]
        .as_array()
        .unwrap_or_else(|| panic!("{field} must be an array, got {value}"))
        .iter()
        .map(|item| item.as_str().unwrap_or_default().to_string())
        .collect()
}

/// Nothing configured: both columns are empty and the response still says
/// what the UI needs (restart semantics, deny precedence, the file path).
#[tokio::test]
async fn get_is_empty_when_no_rule_is_configured() {
    let sandbox = Sandbox::new(None, None);
    let (status, body) = sandbox.get().await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(strings(&body, "allow").is_empty(), "body: {body}");
    assert!(strings(&body, "deny").is_empty(), "body: {body}");
    assert_eq!(body["allow_from_env"], false);
    assert_eq!(body["deny_from_env"], false);
    assert_eq!(body["restart_required"], true);
    assert_eq!(body["deny_wins"], true);
    assert!(
        body["path"]
            .as_str()
            .unwrap_or_default()
            .ends_with(PERMISSION_RULES_FILE),
        "body: {body}"
    );
    assert!(
        !sandbox.rules_file().exists(),
        "GET must not create the file"
    );
}

/// The environment is the authoritative source, and it is split on ';' with
/// internal whitespace collapsed — exactly what Rules::from_env() parses.
#[tokio::test]
async fn get_reads_the_environment_lists_and_normalises_them() {
    let sandbox = Sandbox::new(
        Some("  cargo   test ; npm run build ;; "),
        Some("rm -rf;git push --force"),
    );
    let (status, body) = sandbox.get().await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        strings(&body, "allow"),
        vec!["cargo test".to_string(), "npm run build".to_string()],
        "body: {body}"
    );
    assert_eq!(
        strings(&body, "deny"),
        vec!["rm -rf".to_string(), "git push --force".to_string()],
        "body: {body}"
    );
    assert_eq!(body["allow_from_env"], true);
    assert_eq!(body["deny_from_env"], true);
}

/// PUT persists the table, and the follow-up GET (what the UI does instead
/// of an optimistic update) reports the saved values.
#[tokio::test]
async fn put_writes_the_file_and_a_followup_get_returns_it() {
    let sandbox = Sandbox::new(None, None);
    let (status, body) = sandbox
        .put(serde_json::json!({
            "allow": ["cargo  test", "npm run build"],
            "deny": ["rm -rf"],
        }))
        .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["restart_required"], true);

    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sandbox.rules_file()).expect("rules file"))
            .expect("rules file is JSON");
    assert_eq!(
        strings(&on_disk, "allow"),
        vec!["cargo test".to_string(), "npm run build".to_string()],
        "the file must carry the normalised rules: {on_disk}"
    );
    assert_eq!(strings(&on_disk, "deny"), vec!["rm -rf".to_string()]);

    let (status, body) = sandbox.get().await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        strings(&body, "allow"),
        vec!["cargo test".to_string(), "npm run build".to_string()],
        "body: {body}"
    );
    assert_eq!(strings(&body, "deny"), vec!["rm -rf".to_string()]);
    assert_eq!(body["allow_from_env"], false);
    assert_eq!(body["deny_from_env"], false);
}

/// Every malformed body is refused with 400 and none of them writes a file
/// (an invalid save must not replace a good table with a half one).
#[tokio::test]
async fn put_rejects_invalid_bodies_without_touching_the_file() {
    let sandbox = Sandbox::new(None, None);
    let bad = [
        serde_json::json!(["cargo test"]),                // not an object
        serde_json::json!({ "allow": "cargo test" }),     // not an array
        serde_json::json!({ "allow": [1, 2] }),           // not strings
        serde_json::json!({ "allow": ["   "] }),          // empty rule
        serde_json::json!({ "allow": ["cargo;rm -rf"] }), // env separator
        serde_json::json!({ "allow": ["cargo test", "cargo  test"] }), // duplicate
        serde_json::json!({ "allowlist": ["cargo test"] }), // unknown field
        serde_json::json!({ "deny": ["x".repeat(PERMISSION_RULE_MAX_CHARS + 1)] }),
    ];
    for body in bad {
        let (status, json) = sandbox.put(body.clone()).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{body} must be refused, got {json}"
        );
        assert_eq!(json["ok"], false, "{body}");
        assert!(
            !sandbox.rules_file().exists(),
            "{body} must not write the rules file"
        );
    }

    // Proof the refusals left a working route: the next valid save lands.
    let (status, _) = sandbox
        .put(serde_json::json!({ "allow": ["cargo test"] }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(sandbox.rules_file().exists());
}

/// The documented precedence: an environment list beats the saved file for
/// that column only, and the response says so instead of hiding it.
#[tokio::test]
async fn the_environment_list_wins_over_the_saved_file() {
    let sandbox = Sandbox::new(None, None);
    let (status, _) = sandbox
        .put(serde_json::json!({ "allow": ["cargo test"], "deny": ["curl"] }))
        .await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = sandbox.get().await;
    assert_eq!(strings(&body, "deny"), vec!["curl".to_string()]);

    std::env::set_var(PERMISSION_RULES_DENY_ENV, "rm -rf");
    let (status, body) = sandbox.get().await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        strings(&body, "deny"),
        vec!["rm -rf".to_string()],
        "the environment must win: {body}"
    );
    assert_eq!(
        strings(&body, "allow"),
        vec!["cargo test".to_string()],
        "the column without an environment value keeps the file: {body}"
    );
    assert_eq!(body["deny_from_env"], true);
    assert_eq!(body["allow_from_env"], false);
}

/// The startup bridge is what makes "takes effect after a restart" true:
/// the saved file fills the variables the gate reads, and an exported
/// variable is never overwritten (environment-first).
#[tokio::test]
async fn startup_bridge_applies_the_file_without_overriding_the_environment() {
    let sandbox = Sandbox::new(None, None);
    let (status, _) = sandbox
        .put(serde_json::json!({ "allow": ["cargo test"], "deny": ["rm -rf"] }))
        .await;
    assert_eq!(status, StatusCode::OK);

    seed_permission_env_from_file(&sandbox.rules_file());
    assert_eq!(
        std::env::var(PERMISSION_RULES_ALLOW_ENV).as_deref(),
        Ok("cargo test")
    );
    assert_eq!(
        std::env::var(PERMISSION_RULES_DENY_ENV).as_deref(),
        Ok("rm -rf")
    );

    // Seeded values are the file's, so GET still reports the FILE as the
    // source instead of blaming a variable the user never set.
    let (_, body) = sandbox.get().await;
    assert_eq!(body["allow_from_env"], false, "body: {body}");
    assert_eq!(body["deny_from_env"], false, "body: {body}");

    // A real override survives the bridge.
    std::env::set_var(PERMISSION_RULES_ALLOW_ENV, "npm run build");
    seed_permission_env_from_file(&sandbox.rules_file());
    assert_eq!(
        std::env::var(PERMISSION_RULES_ALLOW_ENV).as_deref(),
        Ok("npm run build")
    );
    let (_, body) = sandbox.get().await;
    assert_eq!(strings(&body, "allow"), vec!["npm run build".to_string()]);
    assert_eq!(body["allow_from_env"], true, "body: {body}");
}
