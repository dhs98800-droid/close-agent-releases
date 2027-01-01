//! `mcp_invoke` - call one MCP tool by name.
//!
//! The MCP tool pool is disclosed to the model BY BUDGET (see
//! [`crate::tools::mcp_disclosure`]). While the pool fits the threshold its
//! tools are inlined and the model calls them directly. Once the pool is over
//! the threshold the tools are withheld, and this tool is how the model still
//! reaches them: one lookup (`tool_search`) plus one call, instead of the
//! whole pool riding along on every request.
//!
//! The name may be:
//!
//! * the registered name (`mcp__server__tool`),
//! * the server-qualified form (`server__tool`),
//! * the bare tool name, when it is unambiguous.
//!
//! An ambiguous or unknown name is REFUSED with the candidates listed, never
//! guessed: sending a call to the wrong server is worse than an error.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct McpInvokeTool;

impl Tool for McpInvokeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_invoke".to_string(),
            description: "Call one MCP server tool by name and return its result. Use it when the MCP tools are not on the wire: find the name with tool_search, then call it here. The name may be mcp__server__tool, server__tool, or the bare tool name when it is unique. Pass the server's arguments as an object."
                .to_string(),
            parameters: crate::tool::object_schema(
                vec!["tool"],
                serde_json::json!({
                    "tool": {
                        "type": "string",
                        "description": "The MCP tool to call, e.g. \"mcp__files__read\"."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "The arguments for the MCP tool, as the server declares them."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let name = args
            .get("tool")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "mcp_invoke: missing 'tool' (the MCP tool name, e.g. \"mcp__files__read\"); use tool_search to find one"
                )
            })?;
        let arguments = match args.get("arguments") {
            None | Some(serde_json::Value::Null) => serde_json::json!({}),
            Some(serde_json::Value::Object(map)) => serde_json::Value::Object(map.clone()),
            Some(other) => {
                return Err(anyhow::anyhow!(
                    "mcp_invoke: 'arguments' must be an object, got {}",
                    match other {
                        serde_json::Value::Array(_) => "an array",
                        serde_json::Value::String(_) => "a string",
                        serde_json::Value::Number(_) => "a number",
                        serde_json::Value::Bool(_) => "a boolean",
                        _ => "a non-object value",
                    }
                ))
            }
        };
        crate::tools::mcp_registry::call_tool(name, arguments)
    }

    /// Calling an MCP tool reaches a third party, so it is never read-only.
    fn read_only(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_name_is_refused_with_the_argument_name() {
        let err = McpInvokeTool.run(serde_json::json!({})).expect_err("must refuse");
        let msg = err.to_string();
        assert!(msg.contains("tool"), "the refusal must name the argument: {msg}");
    }

    #[test]
    fn non_object_arguments_are_refused() {
        let err = McpInvokeTool
            .run(serde_json::json!({ "tool": "mcp__demo__echo", "arguments": [1, 2] }))
            .expect_err("must refuse");
        assert!(
            err.to_string().contains("arguments"),
            "the refusal must name the argument: {err}"
        );
    }

    #[test]
    fn an_unknown_tool_is_refused_with_the_known_names() {
        let err = McpInvokeTool
            .run(serde_json::json!({ "tool": "mcp__nope__missing" }))
            .expect_err("must refuse");
        let msg = err.to_string();
        assert!(msg.contains("unknown MCP tool"), "{msg}");
    }

    #[test]
    fn the_tool_is_not_read_only() {
        assert!(!McpInvokeTool.read_only());
    }
}
