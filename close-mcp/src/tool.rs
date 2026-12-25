//! `McpTool` — a `close_core::tool::Tool` that proxies a remote MCP server tool.

use std::sync::{Arc, Mutex};

use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

use crate::client::{McpClient, McpToolDef};
use crate::namespace;

/// One remote MCP tool, exposed under its namespaced registry name.
pub struct McpTool {
    spec: ToolSpec,
    client: Arc<Mutex<McpClient>>,
    wire_name: String,
}

impl McpTool {
    /// Wrap `def` so it can run through `client`.
    ///
    /// The registry name is `mcp__<server>__<tool>` with both parts sanitised
    /// (see [`crate::namespace`]) while `wire_name` stays exactly what the
    /// server advertised, because that — not the sanitised form — is what
    /// `tools/call` must carry.
    pub fn new(server: &str, def: &McpToolDef, client: Arc<Mutex<McpClient>>) -> Self {
        let spec = ToolSpec {
            name: namespace::tool_name(server, &def.name),
            description: format!("[MCP:{server}] {}", def.description),
            parameters: def.input_schema.clone(),
        };
        Self { spec, client, wire_name: def.name.clone() }
    }
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp: client mutex poisoned"))?;
        client.call_tool(&self.wire_name, args)
    }
}
