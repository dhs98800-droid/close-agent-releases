//! v3.2 MCP ecosystem end-to-end (local-first): resources, instructions,
//! per-tool toggles, manager views/probe, and Streamable HTTP with custom
//! headers against a loopback MCP server. No cloud account or OAuth involved.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use close_core::tool::ToolRegistry;
use close_mcp::config::{McpConfig, ServerEntry};
use close_mcp::manager::McpManager;
use close_mcp::resources;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close-v32-mcp-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn mock_server_entry() -> ServerEntry {
    let mut env = BTreeMap::new();
    env.insert("CLOSE_MCP_SERVER_INSTRUCTIONS".into(), "Use the mock carefully.".into());
    ServerEntry {
        command: Some(env!("CARGO_BIN_EXE_close-mcp-mock").to_string()),
        args: Vec::new(),
        env,
        url: None,
        headers: BTreeMap::new(),
        cwd: None,
        transport: None,
        timeout_ms: Some(5000),
        startup_timeout_ms: Some(5000),
        close_timeout_ms: None,
        enabled: true,
        disabled_tools: Vec::new(),
        tool_loading: None,
        unknown: BTreeMap::new(),
    }
}

#[test]
fn stdio_resources_instructions_and_per_tool_toggles_end_to_end() {
    let dir = temp_dir("stdio");
    let mut cfg = McpConfig::default();
    cfg.servers.insert("mock".into(), mock_server_entry());

    resources::clear_providers();
    let reg = ToolRegistry::new();
    let reports = close_mcp::register_with_config(&reg, &cfg);
    assert_eq!(reports.len(), 1);
    let r = &reports[0];
    assert!(r.ok, "{r:?}");
    assert_eq!(r.tools, 2);
    // v4.0.0 (P2-5): close mcp serve no longer advertises or answers fake
    // resources (the old CLOSE_MCP_MOCK_RESOURCES production branch is gone).
    assert_eq!(r.resources, 0);
    assert!(r.has_instructions);
    assert!(reg.has("mcp__mock__echo"));
    assert!(reg.has("mcp__mock__add"));
    assert!(reg.has("list_mcp_resources"), "shared resource tools registered");
    assert!(reg.has("list_mcp_resource_templates"));
    assert!(reg.has("read_mcp_resource"));

    let listed = reg
        .execute("list_mcp_resources", json!({"server": "mock"}), "c0")
        .unwrap();
    assert!(listed.success, "{}", listed.output);
    assert!(!listed.output.contains("close://"), "no fake resources: {}", listed.output);
    let out = reg
        .execute("read_mcp_resource", json!({"server": "mock", "uri": "close://readme"}), "c1")
        .unwrap();
    assert!(!out.success, "fake resource read must be refused: {}", out.output);
    assert!(!out.output.contains("close resource body"), "{}", out.output);
    let blob = reg
        .execute("read_mcp_resource", json!({"server": "mock", "uri": "close://blob"}), "c2")
        .unwrap();
    assert!(!blob.success);
    assert!(!blob.output.contains("QUJDRA=="), "binary payload must never be fabricated");

    let sections = close_mcp::prompt_sections();
    assert!(sections.contains("MCP resource servers"), "{sections}");
    assert!(sections.contains("mock"), "{sections}");
    assert!(sections.contains("Use the mock carefully."), "{sections}");

    // Per-tool toggle: 'add' is connected but not registered.
    cfg.servers.get_mut("mock").unwrap().disabled_tools = vec!["add".into()];
    resources::clear_providers();
    let reg2 = ToolRegistry::new();
    let reports = close_mcp::register_with_config(&reg2, &cfg);
    assert!(reports[0].ok);
    assert_eq!(reports[0].tools, 1);
    assert_eq!(reports[0].tools_disabled, 1);
    assert!(reg2.has("mcp__mock__echo"));
    assert!(!reg2.has("mcp__mock__add"));

    // Manager view reports phases, tools and toggles without any secret values.
    let manager = McpManager::with_config_path(dir.join("mcp.json"));
    let mut entry = mock_server_entry();
    entry.disabled_tools = vec!["add".into()];
    entry.env.insert("API_KEY".into(), "super-secret".into());
    manager.add("mock", entry).unwrap();
    let views = manager.list(true, None);
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].phase, "connected");
    assert_eq!(views[0].tools.len(), 2);
    assert_eq!(views[0].tools.iter().filter(|t| t.enabled).count(), 1);
    assert_eq!(views[0].resources, 0);
    assert!(views[0].has_instructions);
    let rendered = serde_json::to_string(&views).unwrap();
    assert!(rendered.contains("API_KEY"));
    assert!(!rendered.contains("super-secret"));
    let probe = manager.probe("mock", None);
    assert!(probe.ok, "{probe:?}");
    assert!(probe.tools.contains(&"echo".to_string()));
    assert_eq!(probe.resources, 0);
    assert_eq!(probe.instructions.as_deref(), Some("Use the mock carefully."));
    resources::clear_providers();
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Clone)]
struct HttpState {
    seen_headers: Arc<std::sync::Mutex<Vec<String>>>,
}

async fn http_mcp(
    State(st): State<HttpState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let custom = headers
        .get("x-close-test")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    st.seen_headers.lock().unwrap().push(custom.clone());
    if custom != "local-header-ok" {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "missing header"}))).into_response();
    }
    let request: Value = serde_json::from_str(&body).unwrap_or(json!({}));
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    let Some(id) = request.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {}, "resources": {} },
            "serverInfo": { "name": "local-http-mock", "version": "1.0" },
            "instructions": "local http instructions"
        }),
        "tools/list" => json!({
            "tools": [{ "name": "ping", "description": "ping the local server", "inputSchema": { "type": "object", "properties": { "t": { "type": "string" } } } }]
        }),
        "tools/call" => {
            let t = request["params"]["arguments"]["t"].as_str().unwrap_or("");
            json!({ "content": [{ "type": "text", "text": format!("pong:{t}") }] })
        }
        "resources/list" => json!({ "resources": [{ "uri": "local://doc", "name": "doc", "mimeType": "text/plain" }] }),
        "resources/templates/list" => json!({ "resourceTemplates": [] }),
        "resources/read" => json!({ "contents": [{ "uri": "local://doc", "mimeType": "text/plain", "text": "local resource text" }] }),
        _ => json!({}),
    };
    (StatusCode::OK, Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))).into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streamable_http_with_custom_header_and_local_resources() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let state = HttpState { seen_headers: Arc::new(std::sync::Mutex::new(Vec::new())) };
    let app = Router::new().route("/mcp", post(http_mcp)).with_state(state.clone());
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            let _ = axum::serve(l, app).await;
        });
    });
    let url = format!("http://{addr}/mcp");
    let result = tokio::task::spawn_blocking(move || {
        let dir = temp_dir("http");
        let mut headers = BTreeMap::new();
        headers.insert("X-Close-Test".to_string(), "local-header-ok".to_string());
        let entry: ServerEntry = serde_json::from_value(json!({
            "url": url,
            "transport": "http",
            "headers": { "X-Close-Test": "local-header-ok" },
            "startup_timeout_ms": 5000,
            "timeout_ms": 5000
        }))
        .unwrap();
        assert_eq!(entry.headers, headers);
        let manager = McpManager::with_config_path(dir.join("mcp.json"));
        manager.add("localhttp", entry).unwrap();
        resources::clear_providers();
        let reg = ToolRegistry::new();
        let reports = close_mcp::register_with_config(&reg, &manager.config());
        assert!(reports[0].ok, "{:?}", reports[0]);
        assert_eq!(reports[0].tools, 1);
        assert_eq!(reports[0].resources, 1);
        assert!(reg.has("mcp__localhttp__ping"));
        let out = reg.execute("mcp__localhttp__ping", json!({"t": "hello"}), "c1").unwrap();
        assert!(out.success, "{}", out.output);
        assert!(out.output.contains("pong:hello"), "{}", out.output);
        let res = reg
            .execute("read_mcp_resource", json!({"server": "localhttp", "uri": "local://doc"}), "c2")
            .unwrap();
        assert!(res.success, "{}", res.output);
        assert!(res.output.contains("local resource text"), "{}", res.output);
        assert!(close_mcp::prompt_sections().contains("local http instructions"));
        resources::clear_providers();
        let _ = std::fs::remove_dir_all(&dir);
    })
    .await
    .expect("spawn_blocking join");
    let seen = state.seen_headers.lock().unwrap().clone();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|h| h == "local-header-ok"), "custom header sent: {seen:?}");
}
