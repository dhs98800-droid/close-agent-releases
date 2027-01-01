//! v4.1.0 — GUI /api/skills endpoint exposes installed skill packs with
//! routing metadata and the active [skills] routing settings.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

const TOKEN: &str = "v410-skills-token";

fn temp_root(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("close-v410-gui-{tag}-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn call(app: &axum::Router, uri: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[test]
fn services_panel_renders_skills_with_bilingual_keys() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let panel = std::fs::read_to_string(dir.join("services-panel.js")).unwrap();
    assert!(panel.contains("/api/skills"), "panel must read the skills endpoint");
    assert!(panel.contains("skillsCard"), "panel must render the skills card");
    let core = std::fs::read_to_string(dir.join("lang/en.json")).unwrap();
    for key in [
        "skills.title",
        "skills.colName",
        "skills.colDescription",
        "skills.colTriggers",
        "skills.colWhen",
        "skills.route",
        "skills.sourceBundled",
        "skills.sourceProject",
        "skills.sourceInstalled",
        "skills.none",
    ] {
        let needle = format!("\"{key}\":");
        let count = core.matches(&needle).count();
        assert!(
            count >= 1,
            "key {key} must exist in the English catalogue (found {count})"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_api_lists_packs_triggers_and_route_settings() {
    let root = temp_root("skills");
    let home = root.join("home");
    let data = root.join("data");
    let ws = root.join("ws");
    let pack = ws.join(".close").join("skills").join("review-pack");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("SKILL.md"),
        "---\nname: review-pack\ndescription: Review a code change for concrete defects.\nwhen_to_use: the user asks for a code review\ntriggers: review, diff, \u{4ee3}\u{7801}\u{5ba1}\u{67e5}\ntags: review\n---\n\n# Review Procedure\nRead the diff first.\n",
    )
    .unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_PLUGIN_DIR", root.join("manifests"));
    std::fs::create_dir_all(&home).unwrap();

    let (event_tx, _) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&root.join("test.db")).unwrap();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        TOKEN.to_string(),
    ));
    let app = router(state);

    let uri = format!("/api/skills?cwd={}", ws.to_string_lossy());
    let (status, body) = call(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["ok"], true);
    let skills = v["skills"].as_array().expect("skills array");
    let review = skills
        .iter()
        .find(|s| s["name"] == "review-pack")
        .unwrap_or_else(|| panic!("review-pack missing: {body}"));
    assert_eq!(review["description"], "Review a code change for concrete defects.");
    assert_eq!(review["when_to_use"], "the user asks for a code review");
    assert_eq!(review["source"], "project");
    assert_eq!(review["triggers"][0], "review");
    assert_eq!(
        review["triggers"][2],
        "\u{4ee3}\u{7801}\u{5ba1}\u{67e5}"
    );
    assert_eq!(review["tags"][0], "review");
    assert!(
        skills.iter().any(|s| s["name"] == "office" && s["source"] == "bundled"),
        "bundled office skill must be listed: {body}"
    );
    assert_eq!(v["route"]["enabled"], true);
    assert_eq!(v["route"]["mode"], "hint");
    assert_eq!(v["route"]["threshold"], 1.5);
}
