//! v3.0.5 (B-14) — the task-list floating button is RESIDENT.
//!
//! The defect: the FAB vanished when the turn ended, so the user could never
//! open the list again. `todo-panel.js` treated the `ended` flag as
//! "nothing to show", and `syncPanel()` hid the panel whenever the current
//! conversation had no rows.
//!
//! The contract this pins:
//!   1. the `ended` flag does NOT take part in the visibility decision;
//!   2. the panel is on screen whenever the user has not switched it off -
//!      an empty conversation included;
//!   3. the switch lives in Settings -> General, defaults to ON, and OFF
//!      means the panel never appears again;
//!   4. the badge keeps the number of OPEN items after the turn ends;
//!   5. a reload brings the button back (the state is on the server, and the
//!      localStorage cache keeps it from flashing).
//!
//! Evidence layers: the shipped source (cheap, CI-safe), the settings API
//! round trip (the real router), and the behavioural harness in
//! `web/tests/todo_scope.harness.js` (run by v140_todo_scope.rs).

use std::path::{Path, PathBuf};

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The body of a top-level `function name(...)`, brace-balanced.
fn function_body<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("todo-panel.js lost `{needle}`"));
    let open = start + src[start..].find('{').expect("function body");
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open + 1..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unbalanced body for {name}");
}

/// The switch defaults to ON everywhere: the config, the DTO and the panel.
#[test]
fn the_switch_defaults_to_on_and_the_panel_is_built_at_boot() {
    let cfg = close_core::config::Config::default();
    assert!(
        cfg.tools.todo_fab_enabled,
        "the task-list FAB must be on out of the box"
    );

    let js = web("todo-panel.js");
    assert!(
        js.contains("var enabled = true;"),
        "the panel must start enabled"
    );
    assert!(
        js.contains("function setEnabled(on)"),
        "the panel needs an entry point for the switch"
    );
    assert!(
        js.contains("function boot()") && js.contains("if (!panel) build();"),
        "the panel must be built at boot, not on the first todo event"
    );
    // The switch survives a reload without waiting for the server.
    assert!(
        js.contains("localStorage.setItem(ENABLED_KEY") && js.contains("localStorage.getItem(ENABLED_KEY"),
        "the switch state must be cached locally so a reload keeps it"
    );
}

/// The visibility rule: only the switch hides the panel.
#[test]
fn ended_does_not_decide_visibility_and_only_the_switch_hides_the_panel() {
    let js = web("todo-panel.js");
    let visible = function_body(&js, "visibleItems");
    assert!(
        !visible.contains("st.ended"),
        "the ended flag must not take part in the visibility decision"
    );
    let sync = function_body(&js, "syncPanel");
    assert!(
        sync.contains("if (enabled) show();") && sync.contains("else hide();"),
        "the switch decides whether the panel is on screen"
    );
    // The badge keeps the open count, and endTask only sets the flag.
    assert!(
        js.contains("function pendingCount(sid)"),
        "the badge needs the number of open items"
    );
    let end = function_body(&js, "endTask");
    assert!(
        end.contains("st.ended = true;"),
        "endTask still records that the turn is over"
    );
    assert!(
        !end.contains("hide()"),
        "endTask must not hide the panel any more"
    );
}

/// The settings pane really carries the switch, and the client sends it.
#[test]
fn the_settings_pane_carries_the_switch_and_the_client_applies_it() {
    let html = web("index.html");
    assert!(
        html.contains("id=\"set-todo-fab\""),
        "Settings -> General needs the task-list switch"
    );
    let app = close_gui::server::app_js_source();
    assert!(
        app.contains("todo_fab_enabled: setTodoFab ? setTodoFab.checked : undefined"),
        "the save path must send the switch"
    );
    assert!(
        app.contains("window.TodoPanel.setEnabled("),
        "the client must apply the switch to the panel"
    );
    // The built-in English dictionary carries the two new strings.
    let dict = web("lang/en.json");
    for key in ["\"set.todoFab\"", "\"set.todoFab.desc\""] {
        assert!(
            dict.contains(key),
            "{key} must exist in the English dictionary"
        );
    }
}

/// The switch round-trips through the real settings API.
#[tokio::test]
async fn the_switch_round_trips_through_the_settings_api() {
    let _home = isolate_config_home();
    let (_, app, token) = test_app();

    // Default: on.
    let json = get_json(&app, "/api/settings", &token).await;
    assert_eq!(
        json["todo_fab_enabled"], true,
        "a fresh install must show the task-list button"
    );

    // Switch it off: it must stick.
    let resp = post_json(
        &app,
        "/api/settings",
        &token,
        r#"{"todo_fab_enabled":false}"#,
    )
    .await;
    assert_eq!(resp.0, axum::http::StatusCode::OK);
    let json = get_json(&app, "/api/settings", &token).await;
    assert_eq!(
        json["todo_fab_enabled"], false,
        "the switch must survive the save"
    );

    // And back on.
    let _ = post_json(
        &app,
        "/api/settings",
        &token,
        r#"{"todo_fab_enabled":true}"#,
    )
    .await;
    let json = get_json(&app, "/api/settings", &token).await;
    assert_eq!(json["todo_fab_enabled"], true);
}

// ── the local harness (a trimmed copy of web_gui.rs) ─────────────────────────

fn test_app() -> (std::sync::Arc<close_gui::state::ServerState>, axum::Router, String) {
    use std::sync::Arc;
    use tokio::sync::broadcast;

    let _ = isolate_config_home();
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            close_core::secrets::set_store(std::sync::Arc::new(
                close_core::secrets::MemoryStore::new(),
            ));
        });
    }
    let (event_tx, _) = broadcast::channel::<close_gui::events::AgentEvent>(256);
    let (command_tx, command_rx) =
        tokio::sync::mpsc::unbounded_channel::<close_gui::state::AgentCommand>();
    let db = temp_db();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(close_gui::state::ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    close_gui::runtime::spawn_runtime(state.clone(), command_rx);
    (state.clone(), close_gui::server::router(state), token)
}

fn temp_db() -> close_gui::db::Db {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_v305_fab_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    close_gui::db::Db::open_at(&dir.join("test.db")).unwrap()
}

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> serde_json::Value {
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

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
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    token: &str,
    body: &str,
) -> (axum::http::StatusCode, serde_json::Value) {
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

/// Point the config home at a throwaway directory, so no test can write the
/// developer's real ~/.close-code/config.toml. Same shape as web_gui.rs:
/// the env vars are process-global, so the tests that use them are serialised.
fn isolate_config_home() -> PathBuf {
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    thread_local! {
        static ENV_GUARD: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
            const { std::cell::RefCell::new(None) };
    }
    ENV_GUARD.with(|g| {
        let mut b = g.borrow_mut();
        if b.is_none() {
            *b = Some(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        }
    });

    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_v305_cfg_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    // Isolate the journal/trash too, so nothing can touch real app data.
    let data = std::env::temp_dir().join(format!("close_v305_data_{}_{}", std::process::id(), n));
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    dir
}
