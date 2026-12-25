//! Hermetic stdio end-to-end test: spawn the in-crate mock MCP server as a child
//! process and drive it through the real client (initialize → tools/list →
//! tools/call).

use close_mcp::client::{McpClient, StdioTransport};

#[test]
fn stdio_client_roundtrip_against_mock_server() {
    let exe = env!("CARGO_BIN_EXE_close-mcp-mock");
    let transport = StdioTransport::spawn(exe, &[], &[]).expect("spawn mock mcp server");
    let mut client = McpClient::new(Box::new(transport), "mock");

    client.initialize().expect("initialize");
    let tools = client.list_tools().expect("tools/list");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"echo"), "tools: {names:?}");
    assert!(names.contains(&"add"), "tools: {names:?}");

    let out = client.call_tool("echo", serde_json::json!({"t": "hello mcp"})).expect("call echo");
    assert!(out.contains("hello mcp"), "echo output: {out}");

    let sum = client.call_tool("add", serde_json::json!({"a": 20, "b": 22})).expect("call add");
    assert!(sum.contains("42"), "add output: {sum}");
}

/// T1.5-1: a configured server's tools are registered into the Close registry
/// under the `mcp__<server>__<tool>` namespace and flow into the generated docs.
#[test]
fn registers_mcp_tools_into_registry_and_docs() {
    let exe = env!("CARGO_BIN_EXE_close-mcp-mock");
    // Isolate config into a temp CLOSE_CODE_HOME.
    let dir = std::env::temp_dir().join(format!("close-mcp-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = format!(
        r#"{{"mcpServers":{{"mock":{{"command":{}}}}}}}"#,
        serde_json::to_string(exe).unwrap()
    );
    std::fs::write(dir.join("mcp.json"), cfg).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);

    let reg = close_core::tool::ToolRegistry::new();
    let reports = close_mcp::register_from_config(&reg);
    assert!(
        reports.iter().any(|r| r.name == "mock" && r.ok && r.tools == 2),
        "reports: {reports:?}"
    );
    assert!(reg.has("mcp__mock__echo"), "echo not registered");
    assert!(reg.has("mcp__mock__add"), "add not registered");

    // And it flows into the auto-generated tool reference.
    close_core::tool_docs::set_from_registry(&reg);
    let docs = close_core::tool_docs::tool_reference_or_default();
    assert!(docs.contains("mcp__mock__echo"), "mcp tool missing from generated docs");

    std::env::remove_var("CLOSE_CODE_HOME");
    let _ = std::fs::remove_dir_all(&dir);
}
