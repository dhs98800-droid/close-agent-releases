//! Shared MCP resource tools and the scoped provider registry.
//!
//! Mirrors Agent Runtime `packages/mcp/mcp-resources`:
//!
//! * three shared tools — `list_mcp_resources`, `list_mcp_resource_templates`,
//!   `read_mcp_resource` — each requiring an explicit `server` name;
//! * the first registered provider enables the shared tools, and the last
//!   removal can withdraw them;
//! * resource text is rendered with server attribution and binary base64
//!   `blob` payloads are replaced by a length description instead of flooding
//!   model context;
//! * server instructions are published as a separate system-prompt section.
//!
//! A connection failure never removes a provider: the client entry stays active
//! and resource calls simply report the connection error. The provider table is
//! keyed by configured server name, which is the same registry prompt building
//! reads.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use parking_lot::RwLock;
use serde_json::{json, Value};

use close_core::tool::{object_schema, str_param, FnTool, ToolRegistry, ToolSpec};

use crate::client::McpClient;

/// Provider table: configured server name -> live client.
fn providers() -> &'static RwLock<BTreeMap<String, Arc<Mutex<McpClient>>>> {
    static TABLE: OnceLock<RwLock<BTreeMap<String, Arc<Mutex<McpClient>>>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Literal server instructions keyed by server name.
fn instructions() -> &'static RwLock<BTreeMap<String, String>> {
    static TABLE: OnceLock<RwLock<BTreeMap<String, String>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Publish (or clear) one server's literal instructions.
pub fn set_server_instructions(server: &str, text: Option<&str>) {
    let mut table = instructions().write();
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => {
            table.insert(server.to_string(), t.to_string());
        }
        None => {
            table.remove(server);
        }
    }
}

/// Register (or replace) the resource provider for `server`.
pub fn register_provider(server: &str, client: Arc<Mutex<McpClient>>) {
    providers().write().insert(server.to_string(), client);
}

/// Withdraw the provider for `server`; returns whether one existed.
pub fn unregister_provider(server: &str) -> bool {
    providers().write().remove(server).is_some()
}

/// Sorted server names visible to resource calls (same source the prompt uses).
pub fn provider_names() -> Vec<String> {
    providers().read().keys().cloned().collect()
}

/// Number of live resource providers.
pub fn provider_count() -> usize {
    providers().read().len()
}

/// The client registered for `server`, if any.
pub fn provider(server: &str) -> Option<Arc<Mutex<McpClient>>> {
    providers().read().get(server).cloned()
}

/// Clear all providers (tests and reloads).
pub fn clear_providers() {
    providers().write().clear();
    instructions().write().clear();
}

/// System-prompt section naming the visible MCP resource servers.
///
/// Empty string when no server is visible, so an empty configuration adds no
/// prompt tokens (Agent Runtime reference:
/// `packages/mcp/mcp-resources/README.md` "Model Experience").
pub fn resource_servers_section() -> String {
    let names = provider_names();
    if names.is_empty() {
        return String::new();
    }
    format!(
        "\n\n## MCP resource servers\n\nUse list_mcp_resources, list_mcp_resource_templates, or read_mcp_resource with one of these names as the server argument: {}",
        json!(names)
    )
}

/// System-prompt section carrying every non-blank server's instructions.
pub fn instructions_section() -> String {
    let table = instructions().read();
    if table.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n## MCP server instructions\n");
    for (server, text) in table.iter() {
        out.push_str(&format!("\n### MCP server: {server}\n{text}\n"));
    }
    out
}

/// Replace every string-valued `blob` field in a resource result with a
/// description of its base64 length, recursively, keeping every other field.
pub fn redact_blobs(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if k == "blob" {
                    if let Some(blob) = v.as_str() {
                        out.insert(
                            k.clone(),
                            Value::String(format!(
                                "[binary resource: {} base64 characters; available to programmatic callers]",
                                blob.len()
                            )),
                        );
                        continue;
                    }
                }
                out.insert(k.clone(), redact_blobs(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_blobs).collect()),
        other => other.clone(),
    }
}

/// Render one resource result with server attribution and redacted blobs.
///
/// A resource READ returns `{"contents":[...]}`; list calls return
/// `{"resources":[...]}` or `{"resourceTemplates":[...]}`. All three share
/// the same shape: `MCP server: <server>\n<json>`.
pub fn render_resource_result(server: &str, value: &Value) -> String {
    format!("MCP server: {server}\n{}", serde_json::to_string_pretty(&redact_blobs(value)).unwrap_or_else(|_| "{}".into()))
}

/// Render a list of resources/templates with attribution.
pub fn render_resource_list(
    server: &str,
    field: &str,
    items: &[Value],
    next_cursor: Option<&str>,
) -> String {
    let mut page = serde_json::Map::new();
    page.insert(field.to_string(), Value::Array(items.to_vec()));
    if let Some(c) = next_cursor {
        page.insert("nextCursor".to_string(), Value::String(c.to_string()));
    }
    render_resource_result(server, &Value::Object(page))
}

fn locked_client(server: &str) -> anyhow::Result<Arc<Mutex<McpClient>>> {
    provider(server).ok_or_else(|| {
        anyhow::anyhow!(
            "MCP server '{server}' is not configured or not visible; configured servers: {}",
            if provider_names().is_empty() {
                "(none)".to_string()
            } else {
                provider_names().join(", ")
            }
        )
    })
}

fn server_arg(args: &Value) -> anyhow::Result<String> {
    let server = args
        .get("server")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("'server' is required and must name a configured MCP server"))?;
    Ok(server.to_string())
}

/// Execute `list_mcp_resources` for one server.
pub fn list_resources(server: &str, cursor: Option<&str>) -> anyhow::Result<String> {
    let client = locked_client(server)?;
    let mut guard = client
        .lock()
        .map_err(|_| anyhow::anyhow!("mcp resource client mutex poisoned"))?;
    let page = guard.list_resources(cursor)?;
    let items = page
        .get("resources")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let next = page.get("nextCursor").and_then(Value::as_str);
    Ok(render_resource_list(server, "resources", &items, next))
}

/// Execute `list_mcp_resource_templates` for one server.
pub fn list_resource_templates(server: &str, cursor: Option<&str>) -> anyhow::Result<String> {
    let client = locked_client(server)?;
    let mut guard = client
        .lock()
        .map_err(|_| anyhow::anyhow!("mcp resource client mutex poisoned"))?;
    let page = guard.list_resource_templates(cursor)?;
    let items = page
        .get("resourceTemplates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let next = page.get("nextCursor").and_then(Value::as_str);
    Ok(render_resource_list(server, "resourceTemplates", &items, next))
}

/// Execute `read_mcp_resource` for one server and URI.
pub fn read_resource(server: &str, uri: &str) -> anyhow::Result<String> {
    let client = locked_client(server)?;
    let mut guard = client
        .lock()
        .map_err(|_| anyhow::anyhow!("mcp resource client mutex poisoned"))?;
    let value = guard.read_resource(uri)?;
    Ok(render_resource_result(server, &value))
}

/// Build the three shared resource tools.
pub fn resource_tool_specs() -> Vec<ToolSpec> {
    let list_params = object_schema(
        vec!["server"],
        json!({
            "server": str_param("Configured MCP server name to list resources from"),
            "cursor": str_param("Optional pagination cursor from a previous result; pass nextCursor unchanged")
        }),
    );
    let read_params = object_schema(
        vec!["server", "uri"],
        json!({
            "server": str_param("Configured MCP server name to read from"),
            "uri": str_param("Resource URI, listed by list_mcp_resources or expanded from a template")
        }),
    );
    vec![
        ToolSpec {
            name: "list_mcp_resources".into(),
            description: "List resources exposed by one configured MCP server. Requires an explicit server name; without a cursor every page is collected. Pass a returned nextCursor as cursor to continue.".into(),
            parameters: list_params.clone(),
        },
        ToolSpec {
            name: "list_mcp_resource_templates".into(),
            description: "List resource templates exposed by one configured MCP server. Requires an explicit server name; expand a template by filling its URI template and call read_mcp_resource.".into(),
            parameters: list_params,
        },
        ToolSpec {
            name: "read_mcp_resource".into(),
            description: "Read one MCP resource by server name and URI. Resource text enters conversation history; binary blobs are described by length rather than inlined.".into(),
            parameters: read_params,
        },
    ]
}

/// Register the three shared resource tools into `registry`.
///
/// Idempotent: registering again replaces the same tool names in place.
pub fn register_resource_tools(registry: &ToolRegistry) {
    let specs = resource_tool_specs();
    let list_spec = specs[0].clone();
    registry.register(FnTool::new(list_spec, |args| {
        let server = server_arg(&args)?;
        let cursor = args.get("cursor").and_then(Value::as_str);
        list_resources(&server, cursor)
    }));
    let templates_spec = specs[1].clone();
    registry.register(FnTool::new(templates_spec, |args| {
        let server = server_arg(&args)?;
        let cursor = args.get("cursor").and_then(Value::as_str);
        list_resource_templates(&server, cursor)
    }));
    let read_spec = specs[2].clone();
    registry.register(FnTool::new(read_spec, |args| {
        let server = server_arg(&args)?;
        let uri = args
            .get("uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("'uri' is required for read_mcp_resource"))?;
        read_resource(&server, uri)
    }));
}

/// Withdraw the shared resource tools from `registry`; returns how many went.
pub fn unregister_resource_tools(registry: &ToolRegistry) -> usize {
    ["list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource"]
        .iter()
        .filter(|name| registry.unregister(name))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Transport;
    use crate::protocol::PROTOCOL_VERSION;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::time::Duration;

    struct Fake {
        inbound: Receiver<String>,
        outbound: Sender<String>,
    }

    impl Transport for Fake {
        fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
            self.outbound.send(line.to_string()).map_err(|_| anyhow::anyhow!("closed"))
        }
        fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
            self.recv_line_timeout(Duration::from_secs(2))
        }
        fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
            match self.inbound.recv_timeout(timeout) {
                Ok(line) => Ok(Some(line)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    Err(crate::transport::TransportError::timeout(timeout).into())
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(None),
            }
        }
    }

    fn mock_client(supports_resources: bool, calls: Arc<Mutex<Vec<String>>>) -> McpClient {
        let (in_tx, in_rx) = channel::<String>();
        let (out_tx, out_rx) = channel::<String>();
        std::thread::spawn(move || {
            while let Ok(line) = out_rx.recv() {
                let req: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                calls.lock().unwrap().push(method.to_string());
                let id = req.get("id").cloned();
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": if supports_resources { json!({"resources": {}}) } else { json!({}) },
                        "instructions": "  be careful  ",
                        "serverInfo": { "name": "mock", "version": "1" }
                    }),
                    "resources/list" => json!({ "resources": [{ "uri": "file:///a", "name": "a", "mimeType": "text/plain" }] }),
                    "resources/templates/list" => json!({ "resourceTemplates": [{ "uriTemplate": "file:///{p}", "name": "t" }] }),
                    "resources/read" => {
                        let uri = req["params"]["uri"].as_str().unwrap_or("");
                        if uri == "bad" {
                            json!({ "error": "not found" })
                        } else {
                            json!({ "contents": [{ "uri": uri, "mimeType": "text/plain", "text": "hello" }] })
                        }
                    }
                    _ => json!({}),
                };
                if let Some(id) = id {
                    let _ = in_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
                }
            }
        });
        let mut client = McpClient::new(Box::new(Fake { inbound: in_rx, outbound: out_tx }), "mock");
        client.initialize().unwrap();
        client
    }

    #[test]
    fn initialize_captures_capabilities_instructions_and_server_info() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let client = mock_client(true, calls);
        assert!(client.supports_resources());
        assert_eq!(client.instructions(), Some("be careful"));
        assert_eq!(client.server_info()["name"], "mock");
        assert!(client.supports("resources"));
        assert!(!client.supports("prompts"));
    }

    #[test]
    fn a_server_without_resources_answers_empty_without_a_request() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut client = mock_client(false, Arc::clone(&calls));
        let page = client.list_resources(None).unwrap();
        assert_eq!(page["resources"], json!([]));
        let page = client.list_resource_templates(None).unwrap();
        assert_eq!(page["resourceTemplates"], json!([]));
        assert!(client.read_resource("file:///a").is_err());
        let sent = calls.lock().unwrap().clone();
        assert!(!sent.iter().any(|m| m.starts_with("resources/")), "{sent:?}");
    }

    #[test]
    fn resources_are_listed_read_and_rendered_with_attribution() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let client = Arc::new(Mutex::new(mock_client(true, calls)));
        clear_providers();
        register_provider("mock", Arc::clone(&client));
        let reg = ToolRegistry::new();
        register_resource_tools(&reg);
        let names: Vec<String> = reg.specs_all().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"list_mcp_resources".to_string()));
        let out = reg.execute("list_mcp_resources", json!({"server": "mock"}), "c1").unwrap();
        assert!(out.success, "{}", out.output);
        assert!(out.output.starts_with("MCP server: mock\n"), "{}", out.output);
        assert!(out.output.contains("file:///a"));
        let out = reg
            .execute("read_mcp_resource", json!({"server": "mock", "uri": "file:///a"}), "c2")
            .unwrap();
        assert!(out.success);
        assert!(out.output.contains("hello"));
        let bad = reg
            .execute("read_mcp_resource", json!({"server": "mock", "uri": "bad"}), "c3")
            .unwrap();
        assert!(!bad.success);
        let missing = reg.execute("read_mcp_resource", json!({"uri": "x"}), "c4").unwrap();
        assert!(!missing.success);
        assert!(missing.output.contains("server"));
        let unknown = reg
            .execute("list_mcp_resources", json!({"server": "nope"}), "c5")
            .unwrap();
        assert!(!unknown.success);
        assert!(unknown.output.contains("nope"));
        clear_providers();
    }

    #[test]
    fn blobs_are_redacted_recursively_and_other_fields_kept() {
        let value = json!({
            "contents": [
                { "uri": "file:///x", "mimeType": "application/octet-stream", "blob": "QUJDRA==" },
                { "uri": "file:///y", "text": "ok" }
            ]
        });
        let rendered = render_resource_result("srv", &value);
        assert!(rendered.contains("[binary resource: 8 base64 characters; available to programmatic callers]"));
        assert!(!rendered.contains("QUJDRA=="));
        assert!(rendered.contains("file:///y"));
        assert!(rendered.contains("MCP server: srv"));
    }

    #[test]
    fn prompt_sections_are_empty_until_a_provider_exists() {
        clear_providers();
        assert_eq!(resource_servers_section(), "");
        assert_eq!(instructions_section(), "");
        let calls = Arc::new(Mutex::new(Vec::new()));
        register_provider("b", Arc::new(Mutex::new(mock_client(true, calls))));
        set_server_instructions("b", Some("be careful"));
        assert!(resource_servers_section().contains("[\"b\"]"));
        assert!(instructions_section().contains("be careful"));
        assert!(unregister_provider("b"));
        assert_eq!(provider_count(), 0);
        set_server_instructions("b", None);
        assert_eq!(instructions_section(), "");
    }
}
