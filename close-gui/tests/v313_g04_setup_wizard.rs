//! v3.1.1 (G04) first-run wizard + safe defaults regression suite.
//!
//! The user-visible promises this file pins:
//!   * a fresh install (Config::default and Config::first_run_setup) is
//!     balanced + workspace + smart approval — never full autonomy;
//!   * an existing config that explicitly saved a choice is never overwritten;
//!   * /api/setup/local probes the eight local runtimes from close-core;
//!   * /api/setup/test performs a real chat ping, reuses a stored key only for
//!     the same endpoint, classifies failures and never mutates config;
//!   * /api/setup/folders lists immediate subfolders for the workspace picker
//!     and refuses unusable paths;
//!   * the shipped wizard is a three-step bilingual product flow (local
//!     discovery / test connection / workspace + safe mode), its finish body
//!     is balanced by default and it has no hardcoded Chinese or raw English
//!     API errors.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_temp(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("close-g04-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Isolate config + data roots for this test and install the memory key store.
/// The mutex is held for the whole test thread (the same pattern as web_gui).
fn isolate() -> std::sync::MutexGuard<'static, ()> {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static STORE: std::sync::Once = std::sync::Once::new();
    STORE.call_once(|| {
        close_core::secrets::set_store(std::sync::Arc::new(close_core::secrets::MemoryStore::new()));
    });
    let dir = unique_temp("cfg");
    let data = unique_temp("data");
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::remove_var("CLOSE_CODE_API_KEY");
    std::env::remove_var("CLOSE_OPENAI_API_KEY");
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    guard
}

fn test_app() -> (axum::Router, String, PathBuf) {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dbdir = unique_temp("db");
    let db = close_gui::db::Db::open_at(&dbdir.join("test.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    spawn_runtime(state.clone(), command_rx);
    let cfg_path = close_core::config::Config::user_data_dir().join("config.toml");
    (router(state), token, cfg_path)
}

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> (StatusCode, serde_json::Value) {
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
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}));
    (status, v)
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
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
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}));
    (status, v)
}

/// Mini HTTP server: answers N requests with fixed (status, body) pairs and
/// sends every raw request back over a channel.
fn spawn_mock(responses: Vec<(u16, &'static str)>) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = std::sync::mpsc::channel();
    let n = responses.len();
    std::thread::spawn(move || {
        let mut idx = 0usize;
        for stream in listener.incoming().take(n) {
            let Ok(mut stream) = stream else { break };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(k) => buf.extend_from_slice(&tmp[..k]),
                    Err(_) => break,
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(pos) = text.find("\r\n\r\n") {
                    let content_len = text[..pos]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if text.len() >= pos + 4 + content_len {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
            let (status, body) = responses.get(idx).copied().unwrap_or((500, "{}"));
            idx += 1;
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1"), rx)
}

#[tokio::test]
async fn fresh_install_is_safe_asks_for_setup_and_wizard_save_persists_safe_defaults() {
    let _guard = isolate();
    let (app, token, cfg_path) = test_app();

    // First run writes a safe config, never full autonomy.
    close_core::config::Config::first_run_setup().expect("first_run_setup");
    let raw = std::fs::read_to_string(&cfg_path).expect("config.toml was created");
    assert!(raw.contains("autonomy_level = \"balanced\""), "fresh config must be balanced:\n{raw}");
    assert!(!raw.contains("autonomy_level = \"full\""), "fresh config must not be full:\n{raw}");
    // C: first-run config carries no vendor binding (model layer is generic).
    for forbidden in ["deepseek", "api.deepseek.com", "api.openai.com", "gpt-3.5"] {
        assert!(!raw.contains(forbidden), "fresh config binds a vendor ({forbidden}):\n{raw}");
    }

    let (status, settings) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["needs_setup"], true, "a keyless fresh install asks for setup: {settings}");
    assert_eq!(settings["autonomy_level"], "balanced");
    assert_eq!(settings["trust_mode"], false);
    assert_eq!(settings["sandbox"], "workspace");
    assert_eq!(settings["intercept_effective"], "smart");

    // What the wizard's Finish sends for a local model.
    let workspace = unique_temp("ws");
    let workspace_abs = std::fs::canonicalize(&workspace).unwrap().to_string_lossy().to_string();
    let (status, saved) = post_json(
        &app,
        "/api/settings",
        &token,
        serde_json::json!({
            "base_url": "http://127.0.0.1:11434/v1",
            "api_key": "",
            "model": "qwen2.5:7b",
            "wire_api": "openai",
            "autonomy_level": "balanced",
            "trust_mode": false,
            "sandbox": "workspace",
            "intercept": "smart",
            "workspace": workspace_abs,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["ok"], true);

    let (_, after) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(after["needs_setup"], false, "a configured local endpoint is usable: {after}");
    assert_eq!(after["base_url"], "http://127.0.0.1:11434/v1");
    assert_eq!(after["model"], "qwen2.5:7b");
    assert_eq!(after["autonomy_level"], "balanced");
    assert_eq!(after["sandbox"], "workspace");
    assert_eq!(after["intercept_effective"], "smart");
    assert_eq!(after["workspace"], workspace_abs);
}

#[tokio::test]
async fn explicit_existing_config_is_never_overwritten_and_explicit_full_is_honoured() {
    let _guard = isolate();
    let (app, token, cfg_path) = test_app();
    let mut cfg = close_core::config::Config::default();
    let mut m = close_core::config::ModelConfig::default();
    m.base_url = "https://api.deepseek.com/v1".into();
    m.model_name = "deepseek-chat".into();
    m.api_key = "sk-explicit-existing".into();
    m.autonomy_level = close_core::config::AutonomyLevel::Full;
    cfg.model = Some(m);
    cfg.save(&cfg_path).expect("save explicit config");
    let before = std::fs::read_to_string(&cfg_path).unwrap();

    close_core::config::Config::first_run_setup().expect("first_run_setup must be a no-op");
    let after = std::fs::read_to_string(&cfg_path).unwrap();
    assert_eq!(before, after, "first_run_setup must not touch an existing config");

    let (_, settings) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(settings["autonomy_level"], "full", "the user's explicit choice is preserved");
    assert_eq!(settings["needs_setup"], false, "a saved key means setup is already done");

    // A user explicitly choosing full later is honoured (the safe default is
    // a default, not a lock).
    let workspace = unique_temp("ws-explicit");
    let (status, _) = post_json(
        &app,
        "/api/settings",
        &token,
        serde_json::json!({ "autonomy_level": "full", "workspace": workspace.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, settings2) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(settings2["autonomy_level"], "full");
}

#[tokio::test]
async fn setup_local_returns_all_eight_runtimes_in_registry_order() {
    let _guard = isolate();
    let (app, token, _) = test_app();
    let (status, body) = get_json(&app, "/api/setup/local", &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    let local = body["local"].as_array().expect("local array");
    assert_eq!(local.len(), 8, "all eight local presets must be probed: {body}");
    let expected = ["ollama", "lmstudio", "llamacpp", "vllm", "sglang", "localai", "mlx", "jan"];
    for (i, id) in expected.iter().enumerate() {
        let entry = &local[i];
        assert_eq!(entry["vendor"], *id);
        assert!(entry["label"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
        let base = entry["base_url"].as_str().unwrap_or("");
        assert!(base.starts_with("http://127.0.0.1:"), "{id}: {base}");
        assert!(entry["online"].is_boolean());
        assert!(entry["models"].is_array());
    }
    let any = local.iter().any(|e| e["online"] == true);
    assert_eq!(body["any_online"], any);
}

#[tokio::test]
async fn setup_test_success_auth_failure_and_missing_url_are_classified_without_writes() {
    let _guard = isolate();
    let (app, token, cfg_path) = test_app();
    let (base, rx) = spawn_mock(vec![
        (200, r#"{"choices":[{"message":{"content":"pong"}}]}"#),
        (401, r#"{"error":"unauthorized"}"#),
    ]);
    assert!(!cfg_path.exists(), "test setup must start from no config file");

    let (status, ok) = post_json(
        &app,
        "/api/setup/test",
        &token,
        serde_json::json!({ "base_url": base, "api_key": "good-key", "model": "mock-model" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["success"], true, "{ok}");
    assert_eq!(ok["code"], "ok");
    let req = rx.recv().expect("request 1");
    assert!(req.starts_with("POST /v1/chat/completions "), "{req}");
    assert!(req.contains("Bearer good-key"));
    assert!(!req.lines().next().unwrap_or("").contains("good-key"));

    let (status, bad) = post_json(
        &app,
        "/api/setup/test",
        &token,
        serde_json::json!({ "base_url": base, "api_key": "bad-key", "model": "mock-model" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bad["success"], false, "{bad}");
    assert_eq!(bad["code"], "auth_failed");
    assert_eq!(bad["status"], 401);

    let (status, missing) = post_json(
        &app,
        "/api/setup/test",
        &token,
        serde_json::json!({ "base_url": "" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(missing["error"], "missing_base_url");

    let (status, invalid) = post_json(
        &app,
        "/api/setup/test",
        &token,
        serde_json::json!({ "base_url": "api.example.com/v1" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["error"], "invalid_base_url");

    assert!(!cfg_path.exists(), "a connection test must never write config.toml");
}

#[tokio::test]
async fn setup_test_reuses_the_stored_key_for_the_same_endpoint_only() {
    let _guard = isolate();
    let (app, token, _) = test_app();
    let (base, rx) = spawn_mock(vec![
        (200, r#"{"choices":[{"message":{"content":"pong"}}]}"#),
        (200, r#"{"choices":[{"message":{"content":"pong"}}]}"#),
    ]);
    // Save a key against this exact endpoint first.
    let (status, saved) = post_json(
        &app,
        "/api/settings",
        &token,
        serde_json::json!({ "base_url": base, "api_key": "stored-key-12345", "model": "mock-model" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // Blank key + same endpoint reuses the stored credential.
    let (_, ok) = post_json(
        &app,
        "/api/setup/test",
        &token,
        serde_json::json!({ "base_url": base, "api_key": "", "model": "mock-model" }),
    )
    .await;
    assert_eq!(ok["success"], true, "{ok}");
    let req1 = rx.recv().expect("request 1");
    assert!(req1.contains("Bearer stored-key-12345"), "{req1}");

    // Masked key also reuses it and is never sent literally.
    let (_, ok2) = post_json(
        &app,
        "/api/setup/test",
        &token,
        serde_json::json!({ "base_url": base, "api_key": "st****2345", "model": "mock-model" }),
    )
    .await;
    assert_eq!(ok2["success"], true, "{ok2}");
    let req2 = rx.recv().expect("request 2");
    assert!(req2.contains("Bearer stored-key-12345"), "{req2}");
    assert!(!req2.contains("st****2345"), "masked placeholder must not be sent");
}

#[tokio::test]
async fn setup_folders_lists_subfolders_skips_hidden_and_refuses_bad_paths() {
    let _guard = isolate();
    let (app, token, _) = test_app();
    let dir = unique_temp("pick");
    std::fs::create_dir_all(dir.join("alpha")).unwrap();
    std::fs::create_dir_all(dir.join("beta")).unwrap();
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    std::fs::write(dir.join("note.txt"), b"x").unwrap();
    let uri = format!("/api/setup/folders?path={}", dir.display());
    let (status, body) = get_json(&app, &uri, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["usable"], true);
    let names: Vec<&str> = body["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["name"].as_str())
        .collect();
    assert_eq!(names, vec!["alpha", "beta"], "hidden entries and files are skipped: {body}");
    let expected = std::fs::canonicalize(&dir).unwrap().to_string_lossy().to_string();
    assert_eq!(body["path"], expected);
    assert!(body["parent"].is_string(), "parent is reported for Up navigation");

    let missing = format!("/api/setup/folders?path={}", dir.join("does-not-exist").display());
    let (status, err) = get_json(&app, &missing, &token).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["error"], "not_found");
}

// ---- frontend contract + buildFinishBody behaviour ------------------------

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn dict_keys(app: &str, lang: &str) -> std::collections::BTreeSet<String> {
    let header = format!("  {lang}: {{");
    let mut lines = app.lines();
    assert!(lines.any(|l| l == header), "app-core.js lost its {lang} dictionary");
    let mut keys = std::collections::BTreeSet::new();
    for line in lines {
        let t = line.trim();
        if t == "}," || t == "}" {
            break;
        }
        if !t.starts_with('"') {
            continue;
        }
        let Some(close) = t[1..].find('"').map(|i| i + 1) else { continue };
        if !t[close + 1..].trim_start().starts_with(':') {
            continue;
        }
        keys.insert(t[1..close].to_string());
    }
    keys
}

fn literal_t_keys(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find("t(\"") {
        let before = rest[..i].chars().next_back();
        let after = &rest[i + 3..];
        rest = after;
        if let Some(c) = before {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                continue;
            }
        }
        let Some(end) = after.find('"') else { break };
        let key = &after[..end];
        if key.is_empty() || key.contains(' ') {
            continue;
        }
        out.push(key.to_string());
    }
    out
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src.find(&needle).unwrap_or_else(|| panic!("{name} not found"));
    let bytes = src.as_bytes();
    let open = src[start..].find('{').map(|o| start + o).expect("brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (offset, &c) in bytes[open..].iter().enumerate() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            b'"' | b'\'' | b'`' => quote = Some(c),
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return src[start..=open + offset].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unterminated function {name}");
}

/// The shipped wizard.js parses and its boot path runs in a bare DOM shim
/// without throwing. A syntax error or a top-level typo used to be invisible
/// to Rust-only tests; this catches both on the real file.
#[test]
fn wizard_script_initializes_without_throwing() {
    let wizard = web("wizard.js");
    let script = format!(
        r#"
var window = {{}};
var chain = {{ then: function () {{ return chain; }}, catch: function () {{ return chain; }} }};
function fetch() {{ return chain; }}
function apiUrl(p) {{ return p; }}
function t(k) {{ return k; }}
function softFail() {{}}
function showToast() {{}}
var document = {{
  readyState: "complete",
  getElementById: function () {{ return null; }},
  querySelectorAll: function () {{ return []; }},
  addEventListener: function () {{}},
  documentElement: {{ setAttribute: function () {{}} }}
}};
{wizard}
print(typeof window.CloseWizard.open + ":" + typeof window.CloseWizard.buildFinishBody);
"#
    );
    assert_eq!(common::eval(&script), "function:function");
}

#[tokio::test]
async fn the_shipped_wizard_is_three_steps_bilingual_and_not_full_by_default() {
    let _guard = isolate();
    let html = web("index.html");
    let app = close_gui::server::app_js_source();
    let wizard = web("wizard.js");
    let en = dict_keys(&app, "en");
    let zh = dict_keys(&app, "zh");

    for marker in [
        "id=\"wizard-step-1\"",
        "id=\"wizard-step-2\"",
        "id=\"wizard-step-3\"",
        "id=\"wizard-local-list\"",
        "id=\"wizard-test\"",
        "id=\"wiz-workspace\"",
        "id=\"wizard-mode-list\"",
        "id=\"wizard-skip\"",
        "data-i18n=\"wizard.welcome\"",
        "data-i18n=\"wizard.choose\"",
    ] {
        assert!(html.contains(marker), "index.html is missing {marker}");
    }
    assert!(
        html.find("<script src=\"app-shell.js\"></script>").unwrap()
            < html.find("<script src=\"wizard.js\"></script>").unwrap(),
        "wizard.js must load after the shell whose helpers it uses"
    );
    // No hardcoded Chinese in the wizard markup or script: both languages come
    // from the dictionary (CJK is allowed only inside UI_STRINGS).
    let start = html.find("<!-- Welcome Wizard").expect("wizard markup");
    let end = html[start..].find("<!-- v1.4.0 Close").map(|i| start + i).unwrap_or(html.len());
    assert!(!has_cjk(&html[start..end]), "wizard HTML must not hardcode Chinese");
    assert!(!has_cjk(&wizard), "wizard.js must not hardcode Chinese; use t() keys");

    for needle in [
        "/api/setup/local",
        "/api/setup/test",
        "/api/setup/folders",
        "needs_setup",
        "maybeShowWizard",
        "autonomy_level: autonomy",
        "var autonomy = st.safetyMode === \"cautious\" ? \"cautious\" : \"balanced\";",
    ] {
        assert!(wizard.contains(needle), "wizard.js is missing {needle}");
    }
    assert!(
        !wizard.contains("autonomy_level: \"full\""),
        "the wizard must never hardcode full autonomy"
    );

    let mut checked = 0usize;
    for key in literal_t_keys(&wizard) {
        assert!(en.contains(&key), "wizard.js t(\"{key}\") missing from EN");
        assert!(zh.contains(&key), "wizard.js t(\"{key}\") missing from ZH");
        checked += 1;
    }
    assert!(checked > 40, "the wizard key sweep must see its real calls, saw {checked}");

    // Behavioural: the finish body sent to POST /api/settings is balanced +
    // workspace + smart by default, cautious when asked, and keeps explicit
    // free text trimmed.
    let body_fn = js_function(&wizard, "buildFinishBody");
    let script = format!(
        r#"
{body_fn}
var a = buildFinishBody({{ baseUrl: " https://api.deepseek.com/v1 ", apiKey: " sk-test ", model: " deepseek-chat ", wire: "openai", safetyMode: "smart", workspace: " /tmp/ws " }});
print(JSON.stringify(a));
var b = buildFinishBody({{ baseUrl: "http://127.0.0.1:11434/v1", model: "qwen", wire: "openai", safetyMode: "cautious", workspace: "/w" }});
print(JSON.stringify(b));
"#
    );
    let out = common::eval(&script);
    let mut lines = out.lines();
    let a: serde_json::Value = serde_json::from_str(lines.next().expect("line 1")).unwrap();
    let b: serde_json::Value = serde_json::from_str(lines.next().expect("line 2")).unwrap();
    assert_eq!(a["autonomy_level"], "balanced");
    assert_eq!(a["trust_mode"], false);
    assert_eq!(a["sandbox"], "workspace");
    assert_eq!(a["intercept"], "smart");
    assert_eq!(a["base_url"], "https://api.deepseek.com/v1");
    assert_eq!(a["workspace"], "/tmp/ws");
    assert_eq!(a["api_key"], "sk-test");
    assert_eq!(b["autonomy_level"], "cautious");
    assert_eq!(b["workspace"], "/w");

    // /wizard.js is actually served by the embedded asset table.
    let (app_router, token, _) = test_app();
    let resp = app_router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/wizard.js")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "/wizard.js must be embedded and served");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let served = String::from_utf8_lossy(&bytes);
    assert!(served.contains("CloseWizard"), "served wizard.js is not the shipped script");
}
