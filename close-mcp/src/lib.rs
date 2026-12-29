//! close-mcp - Model Context Protocol support for Close Agent.
//!
//! Client: stdio, SSE and Streamable HTTP transports; tools, resources,
//! instructions and a local runtime manager. Server: close mcp serve.
//! Servers are declared in ~/.close-code/mcp.json (desktop-MCP compatible
//! mcpServers object). A server that fails to start is reported and skipped -
//! it never crashes startup (degrade, don't die).

pub mod client;
pub mod config;
pub mod jsonrpc;
pub mod manager;
pub mod namespace;
pub mod protocol;
pub mod resources;
pub mod server;
pub mod session;
pub mod tool;
pub mod transport;

use std::collections::BTreeMap;

use close_core::tool::ToolRegistry;

use config::{McpConfig, ServerEntry};

/// Outcome of trying to connect one configured MCP server.
#[derive(Debug, Clone)]
pub struct ServerReport {
    pub name: String,
    pub ok: bool,
    pub tools: usize,
    pub resources: usize,
    pub tools_disabled: usize,
    pub has_instructions: bool,
    pub status: String,
    pub error: Option<String>,
}

impl ServerReport {
    pub fn ok(name: &str, tools: usize, resources: usize, has_instructions: bool) -> Self {
        Self {
            name: name.to_string(),
            ok: true,
            tools,
            resources,
            tools_disabled: 0,
            has_instructions,
            status: "connected".into(),
            error: None,
        }
    }

    pub fn disabled(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ok: false,
            tools: 0,
            resources: 0,
            tools_disabled: 0,
            has_instructions: false,
            status: "disabled".into(),
            error: Some("disabled".into()),
        }
    }

    pub fn failed_with(name: &str, error: impl Into<String>, status: &str) -> Self {
        Self {
            name: name.to_string(),
            ok: false,
            tools: 0,
            resources: 0,
            tools_disabled: 0,
            has_instructions: false,
            status: status.to_string(),
            error: Some(error.into()),
        }
    }
}

/// Read mcp.json, connect every enabled server, and register its tools into
/// registry. Never fails: unreachable servers are reported in the return value.
pub fn register_from_config(registry: &ToolRegistry) -> Vec<ServerReport> {
    let cfg = config::McpConfig::load();
    register_servers(registry, &cfg.servers)
}

/// Connect the given servers and register their tools.
pub fn register_servers(
    registry: &ToolRegistry,
    servers: &BTreeMap<String, ServerEntry>,
) -> Vec<ServerReport> {
    let cfg = McpConfig { servers: servers.clone(), unknown: BTreeMap::new() };
    manager::register_configured(registry, &cfg)
}

/// Register one explicit config document (startup seam used by GUI/CLI/tests).
pub fn register_with_config(registry: &ToolRegistry, config: &McpConfig) -> Vec<ServerReport> {
    manager::register_configured(registry, config)
}

/// Resource-server name list ONLY (no third-party `instructions`). Safe to
/// place in a system prompt because it contains server names and Close tool
/// names, never server-authored instruction prose (v5.2.0).
pub fn resource_servers_prompt_section() -> String {
    resources::resource_servers_section()
}

/// Instructions published by connected servers, for on-demand UNTRUSTED data
/// context (user channel or tool output), never system instruction text.
pub fn mcp_instructions_for_context() -> String {
    resources::instructions_section()
}

/// Prompt sections for connected servers: literal instructions plus the
/// resource-server name list. Empty when no server published either.
pub fn prompt_sections() -> String {
    let mut out = String::new();
    out.push_str(&resources::resource_servers_section());
    out.push_str(&resources::instructions_section());
    out
}

/// Hide the child console window on Windows (used by the stdio transport).
#[cfg(windows)]
pub(crate) fn util_hide_console(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
pub(crate) fn util_hide_console(_cmd: &mut std::process::Command) {}
