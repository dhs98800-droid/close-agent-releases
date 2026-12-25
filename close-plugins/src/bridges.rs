//! T1-2: a small **bridge abstraction** + two example bridge plugins.
//!
//! The MCP client (`close-mcp`) and the LSP client (`close-lsp`) already expose
//! stable public functions. This module adds a thin, uniform `Bridge` interface
//! on top of them so a bridge can be surfaced as a tool **without copying any
//! internal implementation**: each bridge only adapts arguments and formats the
//! result. Existing callers (`grep_files`, the GUI runtime) are unchanged.
//!
//! * `lsp_bridge`  — thin wrapper over `close_lsp::find_symbol` / `find_references`.
//! * `mcp_bridge`  — thin wrapper over the `close-mcp` client (list / call).
//!
//! (`hello_plugin` in `examples/` remains the WebAssembly ABI example.)

use serde_json::{json, Value};

use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};

/// A bridge adapts an external tool surface (LSP/MCP) to Close's tool registry.
/// Implementations must be thin: adapt args, call the underlying public API,
/// format the result. No duplicated logic.
pub trait Bridge: Send + Sync + 'static {
    fn spec(&self) -> ToolSpec;
    fn call(&self, args: &Value) -> anyhow::Result<String>;
}

/// Generic [`Tool`] wrapper: turns any [`Bridge`] into a registrable tool.
struct BridgeTool {
    inner: Box<dyn Bridge>,
}

impl Tool for BridgeTool {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        self.inner.call(&args)
    }
}

/// Thin LSP bridge over `close_lsp::{find_symbol,find_references}`.
pub struct LspBridge;

impl Bridge for LspBridge {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "lsp_bridge".into(),
            description: "Look up symbols through an LSP server (thin bridge over close-lsp). \
                          action=symbol finds definitions, action=references finds usages."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["symbol", "references"] },
                    "query": { "type": "string", "description": "symbol name" }
                },
                "required": ["action", "query"]
            }),
        }
    }

    fn call(&self, args: &Value) -> anyhow::Result<String> {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("symbol");
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        if query.is_empty() {
            anyhow::bail!("lsp_bridge: 'query' is required");
        }
        let syms = match action {
            "symbol" => close_lsp::find_symbol(query),
            "references" => close_lsp::find_references(query),
            other => anyhow::bail!("lsp_bridge: unknown action '{other}'"),
        };
        Ok(match syms {
            Some(list) => {
                let mut s = format!("LSP {} '{}': {} result(s)\n", action, query, list.len());
                for sym in list {
                    s.push_str(&format!("{}:{}: {}\n", sym.path, sym.line, sym.text));
                }
                s
            }
            None => format!("LSP unavailable for {action} '{query}' (disabled or no server)\n"),
        })
    }
}

/// Thin MCP bridge over the `close-mcp` client + config.
pub struct McpBridge;

impl Bridge for McpBridge {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_bridge".into(),
            description: "Talk to MCP servers through a thin wrapper over the close-mcp client. \
                          action=list lists configured servers; action=call invokes a tool."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "call"] },
                    "server": { "type": "string" },
                    "tool": { "type": "string" },
                    "arguments": { "type": "object" }
                },
                "required": ["action"]
            }),
        }
    }

    fn call(&self, args: &Value) -> anyhow::Result<String> {
        let cfg = close_mcp::config::McpConfig::load();
        match args.get("action").and_then(|v| v.as_str()).unwrap_or("list") {
            "list" => {
                let mut s = String::from("Configured MCP servers:\n");
                for (name, entry) in &cfg.servers {
                    let how = entry.url.clone().or_else(|| entry.command.clone()).unwrap_or_default();
                    s.push_str(&format!("- {name} [{}] {how}\n", if entry.enabled { "enabled" } else { "disabled" }));
                }
                if cfg.servers.is_empty() {
                    s.push_str("(none — declare servers in ~/.close-code/mcp.json)\n");
                }
                Ok(s)
            }
            "call" => {
                let server = args.get("server").and_then(|v| v.as_str()).unwrap_or("");
                let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                let call_args = args.get("arguments").cloned().unwrap_or(json!({}));
                let entry = cfg
                    .servers
                    .get(server)
                    .ok_or_else(|| anyhow::anyhow!("mcp_bridge: unknown server '{server}'"))?;
                let transport: Box<dyn close_mcp::client::Transport> = if let Some(url) = &entry.url {
                    Box::new(close_mcp::client::SseTransport::connect(url)?)
                } else if let Some(cmd) = &entry.command {
                    let env: Vec<(String, String)> = entry.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    Box::new(close_mcp::client::StdioTransport::spawn(cmd, &entry.args, &env)?)
                } else {
                    anyhow::bail!("mcp_bridge: server '{server}' has neither 'command' nor 'url'");
                };
                let mut c = close_mcp::client::McpClient::new(transport, server);
                c.initialize()?;
                c.call_tool(tool, call_args)
            }
            other => anyhow::bail!("mcp_bridge: unknown action '{other}'"),
        }
    }
}

/// Register the example bridge plugins into `registry`.
pub fn register_bridges(registry: &ToolRegistry) {
    registry.register(BridgeTool { inner: Box::new(LspBridge) });
    registry.register(BridgeTool { inner: Box::new(McpBridge) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_names_are_stable() {
        assert_eq!(LspBridge.spec().name, "lsp_bridge");
        assert_eq!(McpBridge.spec().name, "mcp_bridge");
    }

    #[test]
    fn lsp_bridge_disabled_is_graceful() {
        std::env::set_var("CLOSE_LSP", "0");
        let out = LspBridge.call(&json!({"action":"symbol","query":"nothing"})).unwrap();
        std::env::remove_var("CLOSE_LSP");
        assert!(out.contains("unavailable"), "{out}");
    }

    #[test]
    fn bridges_have_required_args_in_schema() {
        let s = LspBridge.spec().parameters;
        assert!(s["required"].as_array().unwrap().iter().any(|v| v == "query"));
        let m = McpBridge.spec().parameters;
        assert!(m["required"].as_array().unwrap().iter().any(|v| v == "action"));
    }

    #[test]
    fn bad_action_errors() {
        assert!(LspBridge.call(&json!({"action":"nope","query":"x"})).is_err());
        assert!(McpBridge.call(&json!({"action":"nope"})).is_err());
    }
}
