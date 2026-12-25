//! A tiny MCP stdio server used only by close-mcp's hermetic integration test
//! (`CARGO_BIN_EXE_close-mcp-mock`). It exposes `echo` and `add`.

use serde_json::json;
use close_core::tool::{FnTool, ToolRegistry, ToolSpec};

fn main() {
    let reg = ToolRegistry::new();
    reg.register(FnTool::new(
        ToolSpec {
            name: "echo".into(),
            description: "echo the given text".into(),
            parameters: json!({
                "type": "object",
                "properties": { "t": { "type": "string" } },
                "required": ["t"]
            }),
        },
        |args| Ok(args.get("t").and_then(|v| v.as_str()).unwrap_or("").to_string()),
    ));
    reg.register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add two integers".into(),
            parameters: json!({
                "type": "object",
                "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } },
                "required": ["a", "b"]
            }),
        },
        |args| {
            let a = args.get("a").and_then(|v| v.as_i64()).unwrap_or(0);
            let b = args.get("b").and_then(|v| v.as_i64()).unwrap_or(0);
            Ok((a + b).to_string())
        },
    ));
    let _ = close_mcp::server::run_stdio(std::sync::Arc::new(reg));
}
