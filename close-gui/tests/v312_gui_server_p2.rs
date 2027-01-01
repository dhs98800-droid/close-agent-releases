//! v3.0.11 / P2 audit fixes for close-gui server/state/dto.
//!
//! Every test drives the SHIPPED router (with the bearer-token gate) or an
//! existing public crate API, so the file compiles and turns RED on the
//! 8867bb9 baseline without referencing any new symbol.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::StreamExt as _;
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_p2_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_p2_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    STORE.call_once(|| {
        close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
    });
    close_core::config::Config::invalidate_cache();
}

fn config_lock() -> std::sync::MutexGuard<'static, ()> {
    CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("CLOSE_CODE_HOME").expect("CLOSE_CODE_HOME set by init_env"))
}

fn set_workspace(ws: &std::path::Path) {
    let mut cfg = close_core::config::Config::default();
    cfg.tools.allowed_dirs = vec![ws.to_path_buf()];
    cfg.save_plaintext(&home_dir().join("config.toml")).unwrap();
    close_core::config::Config::invalidate_cache();
}

struct TestApp {
    state: Arc<ServerState>,
    app: axum::Router,
    token: String,
    dir: tempfile::TempDir,
    db_path: PathBuf,
}

fn make_app() -> TestApp {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("p2.db");
    let db = Db::open_at(&db_path).unwrap();
    // Large capacity: the protocol-bridge test intentionally floods the event
    // bus and must not lose events to lag before the tap sees them.
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(20_000);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "p2-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    TestApp {
        state,
        app,
        token,
        dir,
        db_path,
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn send(
    t: &TestApp,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {}", t.token));
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => {
            builder = builder.header("content-length", "0");
            builder.body(Body::empty()).unwrap()
        }
    };
    let resp = t.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

async fn get(t: &TestApp, uri: &str) -> (StatusCode, serde_json::Value) {
    send(t, "GET", uri, None).await
}

async fn post(t: &TestApp, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    send(t, "POST", uri, Some(body)).await
}

async fn patch(t: &TestApp, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    send(t, "PATCH", uri, Some(body)).await
}

async fn delete(t: &TestApp, uri: &str) -> (StatusCode, serde_json::Value) {
    send(t, "DELETE", uri, None).await
}

fn drop_table(db_path: &std::path::Path, table: &str) {
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.execute_batch(&format!("DROP TABLE {table};")).unwrap();
}

// ---------------------------------------------------------------------------
// #1 GET /api/files confined to preview_roots (+ #11 offloaded)
// ---------------------------------------------------------------------------
#[tokio::test]
async fn files_tree_is_confined_to_preview_roots() {
    let _lock = config_lock();
    init_env();
    let t = make_app();
    let ws = t.dir.path().join("workspace");
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join("hello.txt"), "hi").unwrap();
    set_workspace(&ws);

    let outside = t.dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "nope").unwrap();
    let (st, body) = get(
        &t,
        &format!("/api/files?path={}", urlencode(&outside.to_string_lossy())),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "an arbitrary absolute path must be refused: {body}"
    );
    assert_eq!(body["error"], "outside_workspace");

    // Private state stays refused even when it is a directory under data root.
    let journal = close_core::journal::journal_dir("p2-tree-task");
    std::fs::create_dir_all(&journal).unwrap();
    let (st, body) = get(
        &t,
        &format!("/api/files?path={}", urlencode(&journal.to_string_lossy())),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "journal must be refused: {body}");
    assert_eq!(body["error"], "path_not_allowed");

    // The configured workspace itself still lists.
    let (st, body) = get(
        &t,
        &format!("/api/files?path={}", urlencode(&ws.to_string_lossy())),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "workspace listing failed: {body}");
    assert_eq!(body["ok"], true);
    assert!(
        body["tree"].to_string().contains("hello.txt"),
        "workspace tree missing hello.txt: {body}"
    );
}

// ---------------------------------------------------------------------------
// #2 upload streaming + no clone
// ---------------------------------------------------------------------------
#[tokio::test]
async fn upload_still_saves_a_normal_multipart_file() {
    init_env();
    let t = make_app();
    let boundary = "P2SMALL";
    let content = b"hello upload";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let req = Request::builder()
        .method("POST")
        .uri("/api/upload?session_id=p2small")
        .header("authorization", format!("Bearer {}", t.token))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let resp = t.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "upload failed: {json}");
    assert_eq!(json["files"][0]["size"], content.len());
    let saved = json["files"][0]["path"].as_str().unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), content);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_rejects_an_oversized_file_while_the_field_is_still_streaming() {
    init_env();
    let t = make_app();
    use futures_util::stream;
    let boundary = "P2BOUND";
    let preamble = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let block = axum::body::Bytes::from(vec![b'a'; 8 * 1024 * 1024]);
    let mut chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = Vec::new();
    chunks.push(Ok(axum::body::Bytes::from(preamble)));
    // 26 * 8 MiB = 208 MiB crosses the 200 MiB per-file ceiling. The closing
    // boundary is NEVER sent: the stream stays pending forever. A handler that
    // buffers the whole field first (field.bytes()) would hang here; streaming
    // must answer 413 as soon as the ceiling is crossed.
    for _ in 0..26 {
        chunks.push(Ok(block.clone()));
    }
    let body_stream = stream::iter(chunks)
        .chain(stream::pending::<Result<axum::body::Bytes, std::io::Error>>());
    let req = Request::builder()
        .method("POST")
        .uri("/api/upload?session_id=p2big")
        .header("authorization", format!("Bearer {}", t.token))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from_stream(body_stream))
        .unwrap();
    let resp = tokio::time::timeout(
        Duration::from_secs(30),
        t.app.clone().oneshot(req),
    )
    .await
    .expect("oversized upload must be rejected without waiting for field EOF")
    .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "expected early 413, body: {}", String::from_utf8_lossy(&bytes)
    );
    assert_eq!(json["error"], "upload_too_large");
}

// ---------------------------------------------------------------------------
// #3 byte-consistent preview truncation + lossy non-UTF-8 + preimage parity
// ---------------------------------------------------------------------------
#[tokio::test]
async fn preview_text_truncates_by_bytes_on_char_boundary_and_decodes_lossily() {
    let _lock = config_lock();
    init_env();
    let t = make_app();
    let ws = t.dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    set_workspace(&ws);

    const MAX: usize = 200 * 1024;
    // MAX+1 bytes: the byte ceiling splits the trailing 2-byte 'é'.
    let mut boundary_bytes = vec![b'a'; MAX - 1];
    boundary_bytes.extend_from_slice("é".as_bytes());
    assert_eq!(boundary_bytes.len(), MAX + 1);
    let boundary_file = ws.join("boundary.txt");
    std::fs::write(&boundary_file, &boundary_bytes).unwrap();

    let (st, body) = get(
        &t,
        &format!(
            "/api/files/content?path={}",
            urlencode(&boundary_file.to_string_lossy())
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preview failed: {body}");
    assert_eq!(body["truncated"], true);
    let content = body["content"].as_str().unwrap();
    assert!(
        content.len() <= MAX,
        "content must stay within the byte ceiling, got {} bytes",
        content.len()
    );
    assert_eq!(content.len(), MAX - 1, "cut must land before the split 'é'");
    assert!(
        content.chars().all(|c| c == 'a'),
        "the split multi-byte char must not be replaced or kept partially"
    );

    // Non-UTF-8 is decoded lossily instead of 500 read_failed.
    let binary_file = ws.join("binary.txt");
    std::fs::write(&binary_file, [0xFFu8, 0xFE, b'o', b'k', 0x80]).unwrap();
    let (st, body) = get(
        &t,
        &format!(
            "/api/files/content?path={}",
            urlencode(&binary_file.to_string_lossy())
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "non-UTF-8 preview must be readable: {body}");
    let content = body["content"].as_str().unwrap();
    assert!(content.contains("ok"), "lossy content: {content:?}");
    assert!(content.contains('\u{FFFD}'), "invalid bytes become U+FFFD: {content:?}");
    assert_eq!(body["truncated"], false);

    // /api/preimage uses the same byte ceiling + boundary rule.
    let task = "p2-preimage-boundary";
    let jdir = close_core::journal::journal_dir(task);
    std::fs::create_dir_all(&jdir).unwrap();
    let backup = jdir.join("f_0123456789abcdef_boundary.txt");
    std::fs::write(&backup, &boundary_bytes).unwrap();
    let original = ws.join("original.txt");
    std::fs::write(&original, "after").unwrap();
    let mut manifest = close_core::journal::UndoManifest::create(task);
    manifest.changes.push(close_core::journal::FileChange {
        path: original.clone(),
        kind: "modified".into(),
        backup_path: Some(backup.clone()),
        ..Default::default()
    });
    close_core::journal::save_manifest_in(&jdir, &manifest).unwrap();
    let (st, body) = get(
        &t,
        &format!(
            "/api/preimage?task={}&path={}",
            task,
            urlencode(&original.to_string_lossy())
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preimage failed: {body}");
    assert_eq!(body["truncated"], true);
    let content = body["content"].as_str().unwrap();
    assert!(
        content.len() <= MAX,
        "preimage content must stay within the byte ceiling, got {} bytes",
        content.len()
    );
    assert_eq!(content.len(), MAX - 1);
    assert!(content.chars().all(|c| c == 'a'));
}

// ---------------------------------------------------------------------------
// #4 path_is_under: sibling prefix always refused; Linux case rule unit-tested
// in server.rs, HTTP check here for the prefix sibling and (on Linux) case.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn preview_refuses_name_prefix_and_case_differing_siblings() {
    let _lock = config_lock();
    init_env();
    let t = make_app();
    let ws = t.dir.path().join("proj");
    std::fs::create_dir_all(&ws).unwrap();
    set_workspace(&ws);

    let prefix_evil = t.dir.path().join("proj_evil");
    std::fs::create_dir_all(&prefix_evil).unwrap();
    let f = prefix_evil.join("secret.txt");
    std::fs::write(&f, "nope").unwrap();
    let (st, body) = get(
        &t,
        &format!("/api/files/content?path={}", urlencode(&f.to_string_lossy())),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "prefix sibling: {body}");
    assert_eq!(body["error"], "outside_workspace");

    if cfg!(target_os = "linux") {
        // On a case-sensitive filesystem /x/Proj is a DIFFERENT directory from
        // /x/proj and must not be treated as inside it (audit P2-4).
        let case_evil = t.dir.path().join("Proj");
        std::fs::create_dir_all(&case_evil).unwrap();
        let cf = case_evil.join("secret.txt");
        std::fs::write(&cf, "nope").unwrap();
        let (st, body) = get(
            &t,
            &format!("/api/files/content?path={}", urlencode(&cf.to_string_lossy())),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "case sibling on Linux: {body}");
        assert_eq!(body["error"], "outside_workspace");
    }
}

// ---------------------------------------------------------------------------
// #5 ProtocolBridge keeps a live turn's seq when finished turns hit the cap
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protocol_bridge_keeps_live_turn_seq_when_finished_turns_fill_the_cap() {
    init_env();
    let t = make_app();
    let uri = format!("/api/events?token={}", t.token);
    let resp = t
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let first = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("hello frame")
        .unwrap()
        .unwrap();
    let hello = first.into_data().unwrap_or_default();
    assert!(
        String::from_utf8_lossy(&hello).contains("\"type\":\"hello\""),
        "expected the hello frame first, got {:?}",
        String::from_utf8_lossy(&hello)
    );

    // Start a LIVE turn -> its first event is seq 1.
    t.state.broadcast(AgentEvent::StatusChanged {
        status: "running".into(),
        task_id: Some("live-turn".into()),
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Fill the bridge's 4096-turn bookkeeping ceiling with finished turns.
    for i in 0..4096usize {
        let id = format!("old-turn-{i}");
        t.state.broadcast(AgentEvent::StatusChanged {
            status: "running".into(),
            task_id: Some(id.clone()),
        });
        t.state.broadcast(AgentEvent::AssistantDone { task_id: id });
    }
    // The live turn's next event must continue at seq 2, never reset to 1.
    t.state.broadcast(AgentEvent::AssistantDelta {
        task_id: "live-turn".into(),
        text: "after-eviction".into(),
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut buf = String::new();
    let mut live_seq: Option<u64> = None;
    while live_seq.is_none() {
        let frame = tokio::time::timeout_at(deadline, body.frame())
            .await
            .expect("timed out waiting for the live turn's delta on /api/events")
            .unwrap()
            .unwrap();
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buf.push_str(&String::from_utf8_lossy(&data));
        while let Some(pos) = buf.find("\n\n") {
            let block: String = buf.drain(..pos + 2).collect();
            for line in block.lines() {
                let Some(payload) = line.strip_prefix("data:") else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(payload.trim()) else {
                    continue;
                };
                if v["type"] == "message_delta" && v["turn_id"] == "live-turn" {
                    assert_eq!(v["text"], "after-eviction");
                    live_seq = v["seq"].as_u64();
                }
            }
        }
    }
    assert_eq!(
        live_seq,
        Some(2),
        "a live turn's seq must continue at 2; evicting finished turns must not reset it to 1"
    );
}

fn fn_body<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("async fn {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in server.rs"));
    let rest = &src[start + needle.len()..];
    let mut cut = rest.len();
    for marker in [
        "\nasync fn ",
        "\npub async fn ",
        "\nfn ",
        "\npub fn ",
        "\npub(crate) fn ",
        "\nstruct ",
        "\nimpl ",
        "\n#[cfg(test)]",
    ] {
        if let Some(i) = rest.find(marker) {
            cut = cut.min(i);
        }
    }
    &rest[..cut]
}

const SERVER_RS: &str = concat!(
    include_str!("../src/server.rs"),
    include_str!("../src/server/routing.rs"),
    include_str!("../src/server/assets.rs"),
    include_str!("../src/server/protocol.rs"),
    include_str!("../src/server/services.rs"),
    include_str!("../src/server/sessions.rs"),
    include_str!("../src/server/providers.rs"),
    include_str!("../src/server/folders.rs"),
    include_str!("../src/server/settings.rs"),
    include_str!("../src/server/permissions.rs"),
    include_str!("../src/server/files.rs"),
    include_str!("../src/server/tools.rs"),
    include_str!("../src/server/automation.rs")
);

// ---------------------------------------------------------------------------
// #6 api_vendors_post stages the preset before validating the catalog
// ---------------------------------------------------------------------------
#[test]
fn vendors_post_validates_the_staged_catalog() {
    let body = fn_body(SERVER_RS, "api_vendors_post");
    let push_at = body
        .find("cfg.vendors.push(")
        .expect("api_vendors_post must push the staged preset");
    let validate_at = body
        .find("validate_catalog(&cfg.vendors)")
        .expect("api_vendors_post must validate the catalog");
    assert!(
        push_at < validate_at,
        "the new preset must be pushed BEFORE validate_catalog so the check sees it"
    );
}

#[tokio::test]
async fn vendors_post_refusal_is_not_persisted_and_valid_add_lands() {
    let _lock = config_lock();
    init_env();
    let t = make_app();
    let cfg_path = home_dir().join("config.toml");
    close_core::config::Config::default()
        .save_plaintext(&cfg_path)
        .unwrap();
    close_core::config::Config::invalidate_cache();

    // Unknown wire -> normalized() rejects with 400 and writes nothing.
    let (st, body) = post(
        &t,
        "/api/vendors",
        serde_json::json!({
            "action": "add",
            "vendor": {
                "id": "p2bad",
                "label": "P2 Bad",
                "hosts": ["bad.example"],
                "kind": "cloud",
                "wire": "not-a-wire"
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "invalid vendor: {body}");
    assert_eq!(body["error"], "invalid_vendor");
    let on_disk = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    assert!(!on_disk.contains("p2bad"), "rejected vendor leaked to config: {on_disk}");

    // A valid vendor persists.
    let (st, body) = post(
        &t,
        "/api/vendors",
        serde_json::json!({
            "action": "add",
            "vendor": {
                "id": "p2good",
                "label": "P2 Good",
                "hosts": ["good.example"],
                "kind": "cloud",
                "wire": "openai"
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "valid vendor rejected: {body}");
    let on_disk = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(on_disk.contains("p2good"), "valid vendor not persisted: {on_disk}");
}

// ---------------------------------------------------------------------------
// #7 history pagination params are validated symmetrically
// ---------------------------------------------------------------------------
#[tokio::test]
async fn history_rejects_malformed_limit_and_before_id() {
    init_env();
    let t = make_app();
    let ts = "2026-01-01T00:00:00Z";
    t.state.db.create_session("hist-s", "h", ts).unwrap();
    assert!(t.state.push_history_to("hist-s", "user", "m1".into(), None) > 0);
    assert!(t.state.push_history_to("hist-s", "assistant", "m2".into(), None) > 0);
    assert!(t.state.push_history_to("hist-s", "user", "m3".into(), None) > 0);

    let (st, body) = get(&t, "/api/history?session=hist-s&limit=abc").await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "bad_limit");

    let (st, body) = get(&t, "/api/history?session=hist-s&limit=2&before_id=abc").await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "malformed before_id must not be silently ignored: {body}"
    );
    assert_eq!(body["error"], "bad_before_id");

    let (st, body) = get(&t, "/api/history?session=hist-s&limit=2&before_id=-1").await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "negative before_id: {body}");
    assert_eq!(body["error"], "bad_before_id");

    // Valid before_id = the seq of the second entry pages strictly older rows.
    let (st, all) = get(&t, "/api/history?session=hist-s").await;
    assert_eq!(st, StatusCode::OK, "{all}");
    let entries = all.as_array().expect("history array");
    assert_eq!(entries.len(), 3, "history: {all}");
    let before_seq = entries[1]["seq"].as_i64().expect("entry seq");
    let (st, page) = get(
        &t,
        &format!("/api/history?session=hist-s&limit=10&before_id={before_seq}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{page}");
    let page = page.as_array().unwrap();
    assert_eq!(page.len(), 1, "only entries with seq < before_id: {page:?}");
    assert!(
        page.iter()
            .all(|e| e["seq"].as_i64().unwrap() < before_seq),
        "page: {page:?}"
    );
}

// ---------------------------------------------------------------------------
// #8 ghost session/folder writes answer 404
// ---------------------------------------------------------------------------
#[tokio::test]
async fn writes_against_missing_sessions_and_folders_are_404() {
    init_env();
    let t = make_app();

    let (st, body) = post(
        &t,
        "/api/session/truncate",
        serde_json::json!({"session_id": "ghost", "message_id": 1}),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "truncate ghost: {body}");
    assert_eq!(body["error"], "session_not_found");

    let (st, body) = patch(&t, "/api/sessions/ghost", serde_json::json!({"title": "x"})).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "rename ghost: {body}");
    assert_eq!(body["error"], "session_not_found");

    let (st, body) = post(&t, "/api/sessions/ghost/archive", serde_json::json!({})).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "archive ghost: {body}");
    assert_eq!(body["error"], "session_not_found");

    let (st, body) = post(
        &t,
        "/api/sessions/ghost/folder",
        serde_json::json!({"folder_id": ""}),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "folder move ghost: {body}");
    assert_eq!(body["error"], "session_not_found");

    let (st, body) = post(&t, "/api/sessions/ghost/fork", serde_json::json!({})).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "fork ghost: {body}");
    assert_eq!(body["error"], "session_not_found");

    let (st, body) = delete(&t, "/api/folders/ghost-folder").await;
    assert_eq!(st, StatusCode::NOT_FOUND, "delete ghost folder: {body}");
    assert_eq!(body["error"], "folder_not_found");

    // A real folder deletes once, then the second delete is 404 (the old
    // db::delete_folder returned Ok(true) for a missing row).
    let (st, body) = post(&t, "/api/folders", serde_json::json!({"name": "P2Folder"})).await;
    assert_eq!(st, StatusCode::OK, "create folder: {body}");
    let folder_id = body["id"].as_str().unwrap().to_string();
    let (st, body) = delete(&t, &format!("/api/folders/{folder_id}")).await;
    assert_eq!(st, StatusCode::OK, "delete real folder: {body}");
    let (st, body) = delete(&t, &format!("/api/folders/{folder_id}")).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "second delete: {body}");
    assert_eq!(body["error"], "folder_not_found");
}

// ---------------------------------------------------------------------------
// #9 DB failures are 500 db_error; only validation / missing rows are 4xx
// ---------------------------------------------------------------------------
#[tokio::test]
async fn items_validation_is_400_and_db_errors_are_500() {
    init_env();
    let t = make_app();
    let (st, body) = post(&t, "/api/items", serde_json::json!({"title": "   "})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "empty title: {body}");
    assert_eq!(body["error"], "item_invalid");

    let (st, body) = post(&t, "/api/items", serde_json::json!({"title": "valid"})).await;
    assert_eq!(st, StatusCode::OK, "create item: {body}");
    let item_id = body["item"]["id"].as_str().unwrap().to_string();

    let (st, body) = post(
        &t,
        &format!("/api/items/{item_id}/status"),
        serde_json::json!({"status": "bogus"}),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "bad status: {body}");
    assert_eq!(body["error"], "item_invalid");

    // Break the table from a second connection: every failure is now SQLite.
    drop_table(&t.db_path, "items");

    let (st, body) = post(&t, "/api/items", serde_json::json!({"title": "valid two"})).await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "DB error on create must be 500 db_error: {body}"
    );
    assert_eq!(body["error"], "db_error");

    let (st, body) = post(
        &t,
        &format!("/api/items/{item_id}/status"),
        serde_json::json!({"status": "done"}),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "DB error on status must be 500 db_error: {body}"
    );
    assert_eq!(body["error"], "db_error");
}

#[tokio::test]
async fn fork_and_session_lookup_db_errors_are_500() {
    init_env();
    let t = make_app();
    let ts = "2026-01-01T00:00:00Z";
    t.state.db.create_session("fork-src", "src", ts).unwrap();
    assert!(t.state.push_history_to("fork-src", "user", "hi".into(), None) > 0);
    // Drop the FTS table the fork writes to after copying: fork_session fails
    // with a SQLite error, which used to be mapped to 400 fork_failed.
    drop_table(&t.db_path, "message_fts");
    let (st, body) = post(&t, "/api/sessions/fork-src/fork", serde_json::json!({})).await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "fork DB error must be 500 db_error: {body}"
    );
    assert_eq!(body["error"], "db_error");

    // Lookup DB errors are also 500, not 200 ok or 404.
    let t2 = make_app();
    drop_table(&t2.db_path, "sessions");
    let (st, body) = post(
        &t2,
        "/api/session/truncate",
        serde_json::json!({"session_id": "whatever", "message_id": 1}),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "lookup DB error must be 500 db_error: {body}"
    );
    assert_eq!(body["error"], "db_error");
}

// ---------------------------------------------------------------------------
// #10 POST /api/settings refuses a masked api_key and writes nothing
// ---------------------------------------------------------------------------
#[tokio::test]
async fn settings_post_refuses_a_masked_api_key_without_writing() {
    let _lock = config_lock();
    init_env();
    let t = make_app();
    let cfg_path = home_dir().join("config.toml");
    let mut cfg = close_core::config::Config::default();
    let mut m = close_core::config::ModelConfig::default();
    m.provider = "custom".into();
    m.api_key = "sk-real-secret-987654321".into();
    m.base_url = "https://api.example.test/v1".into();
    m.model_name = "test-model".into();
    cfg.model = Some(m);
    cfg.save_plaintext(&cfg_path).unwrap();
    close_core::config::Config::invalidate_cache();
    let before = std::fs::read_to_string(&cfg_path).unwrap();

    let (st, body) = post(
        &t,
        "/api/settings",
        serde_json::json!({"api_key": "sk-****4321"}),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "masked api_key must be refused: {body}"
    );
    assert_eq!(body["error"], "api_key_masked");
    let after = std::fs::read_to_string(&cfg_path).unwrap();
    assert_eq!(after, before, "a refused settings save must not touch config.toml");
    assert!(!after.contains("sk-****4321"), "masked key was persisted: {after}");
}

// ---------------------------------------------------------------------------
// #11 big synchronous fs work is offloaded to spawn_blocking
// ---------------------------------------------------------------------------
#[test]
fn blocking_fs_work_is_offloaded_in_file_handlers() {
    for handler in ["api_files_tree", "api_files_content", "api_preimage", "api_asset"] {
        let body = fn_body(SERVER_RS, handler);
        assert!(
            body.contains("spawn_blocking"),
            "{handler} must run its metadata/read/list work through tokio::task::spawn_blocking"
        );
    }
}

#[test]
fn upload_handler_streams_fields_instead_of_buffering() {
    let body = fn_body(SERVER_RS, "api_upload");
    assert!(
        body.contains(".chunk()"),
        "api_upload must read the field chunk by chunk"
    );
    assert!(
        !body.contains("field.bytes().await"),
        "api_upload must not buffer the whole field with field.bytes()"
    );
    assert!(
        !body.contains("let write_data = data.clone()"),
        "api_upload must move the buffer into the writer instead of cloning it"
    );
}

// ---------------------------------------------------------------------------
// #12 state push_history / push_history_tool_start surface write failures
// ---------------------------------------------------------------------------
fn expect_error_event(rx: &mut tokio::sync::broadcast::Receiver<AgentEvent>) -> (Option<String>, String) {
    match rx.try_recv().expect("a write failure must broadcast an AgentEvent::Error") {
        AgentEvent::Error { task_id, message } => (task_id, message),
        other => panic!("expected AgentEvent::Error, got {other:?}"),
    }
}

#[tokio::test]
async fn push_history_write_failure_alerts_the_user() {
    init_env();
    let t = make_app();
    let ts = "2026-01-01T00:00:00Z";
    t.state.db.create_session("warn-msg", "s", ts).unwrap();
    t.state.set_active_session("warn-msg".to_string());
    let mut rx = t.state.event_tx.subscribe();
    drop_table(&t.db_path, "messages");

    let id = t.state.push_history("assistant", "hello".into(), None);
    assert_eq!(id, 0, "failed write returns 0");
    let (task_id, message) = expect_error_event(&mut rx);
    assert!(task_id.is_none());
    assert!(
        message.contains("local database"),
        "user-facing failure must explain the write did not land: {message}"
    );
}

#[tokio::test]
async fn push_history_tool_start_write_failure_alerts_the_user() {
    init_env();
    let t = make_app();
    let ts = "2026-01-01T00:00:00Z";
    t.state.db.create_session("warn-tool", "s", ts).unwrap();
    let mut rx = t.state.event_tx.subscribe();
    drop_table(&t.db_path, "messages");

    let row_id = t
        .state
        .push_history_tool_start("warn-tool", "read_file", "{}", "call-1");
    assert_eq!(row_id, 0, "failed write returns 0");
    let (task_id, message) = expect_error_event(&mut rx);
    assert!(task_id.is_none());
    assert!(
        message.contains("local database"),
        "user-facing failure must explain the tool row did not land: {message}"
    );
}

// ---------------------------------------------------------------------------
// #28 mask_api_key caps the visible part of short keys
// ---------------------------------------------------------------------------
#[test]
fn mask_api_key_does_not_reveal_most_of_a_short_key() {
    use close_gui::dto::mask_api_key;
    let masked = mask_api_key("sk-123456");
    assert_eq!(masked, "****56", "9-char key must not expose sk- + 4 chars");
    let visible = masked.chars().filter(|c| *c != '*').count();
    assert!(
        visible * 5 <= 9 * 2,
        "9-char key must reveal at most 40%: {masked}"
    );
    assert!(!masked.contains("123"), "secret middle leaked: {masked}");
    // The long-key contract used elsewhere stays unchanged.
    assert_eq!(mask_api_key("sk-abcdef1234567890"), "sk-****7890");
}
