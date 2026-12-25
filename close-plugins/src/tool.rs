//! Adapter exposing a WASM plugin as a `close_core::tool::Tool`.

use std::sync::Arc;

use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

use crate::host::CallContext;
use crate::manager::{PluginId, PluginManager};

/// A loaded wasm plugin surfaced to the agent as a callable tool named
/// `plugin__<id>`. Description/schema come from a sidecar `<id>.json` if
/// present, else a generic object schema.
pub struct WasmPluginTool {
    spec: ToolSpec,
    plugin: PluginId,
    manager: Arc<PluginManager>,
    ctx: CallContext,
}

impl WasmPluginTool {
    pub fn new(plugin: PluginId, manager: Arc<PluginManager>, ctx: CallContext) -> Self {
        let (description, parameters) = Self::read_sidecar(&plugin)
            .unwrap_or_else(|| {
                (
                    format!("WASM plugin '{plugin}' (no sidecar metadata)"),
                    serde_json::json!({ "type": "object", "properties": {} }),
                )
            });
        let spec = ToolSpec {
            name: format!("plugin__{plugin}"),
            description,
            parameters,
        };
        Self { spec, plugin, manager, ctx }
    }

    /// Read `~/.close-code/plugins/<id>.json` → (description, input-schema).
    fn read_sidecar(id: &PluginId) -> Option<(String, serde_json::Value)> {
        let path = crate::plugins_dir().join(format!("{id}.json"));
        let text = std::fs::read_to_string(path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let desc = v
            .get("description")
            .and_then(|x| x.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("WASM plugin '{id}'"));
        let schema = v
            .get("schema")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({ "type": "object", "properties": {} }));
        Some((desc, schema))
    }
}

impl Tool for WasmPluginTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let args_json = serde_json::to_string(&args)?;
        self.manager.call_tool(&self.plugin, &self.plugin.to_string(), &args_json, self.ctx.clone())
    }
}
