//! Service-tree plugins owned by close-plugins: MCP client service and the
//! installed-plugin inventory service.
//!
//! `service-mcp` requires `tools` (so replacing the live tool registry makes
//! the MCP plugin reload against it), binds every configured server's tools
//! into that registry through an effect, and withdraws those tools on unload.
//! `service-plugins` provides a read-only inventory of installed WASM and
//! manifest plugins for the CLI/GUI status panels.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use close_core::services::ServiceRuntime;
use close_core::tool::ToolRegistry;
use close_microkernel::contracts::{
    McpServerStatus, McpService, PluginInventoryEntry, PluginInventoryService, MCP_SERVICE,
    PLUGINS_SERVICE, TOOLS_SERVICE,
};
use close_microkernel::plugin::{PluginDefinition, PluginSpec};
use parking_lot::{Mutex, RwLock};

use crate::manager::PluginManager;

/// MCP service backed by `mcp.json` and the live tool registry.
pub struct McpRegistryService {
    tools: RwLock<Option<Arc<RwLock<ToolRegistry>>>>,
    statuses: RwLock<Vec<McpServerStatus>>,
    registered: Mutex<Vec<String>>,
    config_path: PathBuf,
}

impl McpRegistryService {
    pub fn new() -> Self {
        Self::with_config_path(close_mcp::config::McpConfig::path())
    }

    pub fn with_config_path(path: PathBuf) -> Self {
        Self {
            tools: RwLock::new(None),
            statuses: RwLock::new(Vec::new()),
            registered: Mutex::new(Vec::new()),
            config_path: path,
        }
    }

    /// Bind the live tool registry this service registers tools into.
    pub fn bind(&self, tools: Arc<RwLock<ToolRegistry>>) {
        *self.tools.write() = Some(tools);
    }

    fn load_servers(&self) -> BTreeMap<String, close_mcp::config::ServerEntry> {
        match std::fs::read_to_string(&self.config_path) {
            Ok(text) => match close_mcp::config::McpConfig::parse(&text) {
                Ok((cfg, warnings)) => {
                    for w in warnings {
                        tracing::warn!("{w}");
                    }
                    cfg.servers
                }
                Err(e) => {
                    tracing::error!(path = %self.config_path.display(), error = %e, "mcp.json could not be parsed");
                    BTreeMap::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                tracing::error!(path = %self.config_path.display(), error = %e, "mcp.json could not be read");
                BTreeMap::new()
            }
        }
    }

    fn cleanup_tools(&self, tools: &Arc<RwLock<ToolRegistry>>) {
        let names: Vec<String> = self.registered.lock().drain(..).collect();
        if names.is_empty() {
            return;
        }
        let reg = tools.read();
        for n in names {
            reg.unregister(&n);
        }
    }

    /// Reconnect/register every configured server into the bound registry and
    /// return the fresh statuses.
    pub fn reload_with_reports(&self) -> Vec<McpServerStatus> {
        let Some(tools) = self.tools.read().clone() else {
            self.statuses.write().clear();
            return Vec::new();
        };
        self.cleanup_tools(&tools);
        let servers = self.load_servers();
        let reports = {
            let reg = tools.read();
            close_mcp::register_servers(&reg, &servers)
        };
        let statuses: Vec<McpServerStatus> = reports
            .into_iter()
            .map(|r| McpServerStatus {
                name: r.name,
                ok: r.ok,
                tools: r.tools,
                error: r.error,
            })
            .collect();
        // Track the names this service registered so unload/reload withdraws
        // exactly its own tools.
        {
            let reg = tools.read();
            let names: Vec<String> = reg
                .specs_all()
                .into_iter()
                .map(|s| s.name)
                .filter(|n| n.starts_with(close_core::tools::mcp_registry::MCP_PREFIX))
                .collect();
            *self.registered.lock() = names;
        }
        for s in &statuses {
            if s.ok {
                tracing::info!(server = %s.name, tools = s.tools, "mcp server ready");
            } else if s.error.as_deref() != Some("disabled") {
                tracing::warn!(server = %s.name, error = ?s.error, "mcp server unavailable");
            }
        }
        *self.statuses.write() = statuses.clone();
        statuses
    }

    /// Withdraw every tool this service registered and clear statuses.
    pub fn cleanup(&self) {
        if let Some(tools) = self.tools.read().clone() {
            self.cleanup_tools(&tools);
        }
        self.statuses.write().clear();
        *self.tools.write() = None;
    }
}

impl Default for McpRegistryService {
    fn default() -> Self {
        Self::new()
    }
}

impl McpService for McpRegistryService {
    fn server_statuses(&self) -> Vec<McpServerStatus> {
        self.statuses.read().clone()
    }

    fn tool_count(&self) -> usize {
        self.statuses.read().iter().map(|s| s.tools).sum()
    }

    fn reload(&self) -> Vec<McpServerStatus> {
        self.reload_with_reports()
    }

    fn config_path(&self) -> String {
        self.config_path.display().to_string()
    }
}

/// Read-only inventory of installed WASM modules and manifest plugins.
/// Reads only file names and sidecar metadata; never touches trusted keys.
pub struct NativePluginInventory;

impl NativePluginInventory {
    pub fn entries_now() -> Vec<PluginInventoryEntry> {
        let mut out = Vec::new();
        let dir = crate::plugins_dir();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let file_name = entry.file_name().to_string_lossy().to_string();
                if !file_name.ends_with(".wasm") {
                    continue;
                }
                let (id, version) = PluginManager::parse_filename(&file_name);
                let sidecar = dir.join(format!("{id}.json"));
                let display = std::fs::read_to_string(&sidecar)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
                    .unwrap_or_else(|| id.as_str().to_string());
                out.push(PluginInventoryEntry {
                    id: id.as_str().to_string(),
                    name: display,
                    version,
                    kind: "wasm".to_string(),
                    status: "installed".to_string(),
                });
            }
        }
        for m in close_core::plugin_manifest::installed() {
            out.push(PluginInventoryEntry {
                id: m.id.clone(),
                name: if m.name.trim().is_empty() {
                    m.id.clone()
                } else {
                    m.name.clone()
                },
                version: m.version.clone(),
                kind: "manifest".to_string(),
                status: "installed".to_string(),
            });
        }
        out.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.id.cmp(&b.id)));
        out
    }
}

impl PluginInventoryService for NativePluginInventory {
    fn entries(&self) -> Vec<PluginInventoryEntry> {
        Self::entries_now()
    }
}

/// Register and reconcile the MCP and plugin-inventory plugins on `rt`.
///
/// Idempotent: `register_plugin` replaces the stored definition and reconciles
/// against the current profile report, so calling this from multiple front
/// ends never mounts duplicate plugins.
pub fn ensure_services(rt: &Arc<ServiceRuntime>) {
    let host = rt.host();
    let mcp_mounted = host.plugin_info("service-mcp").is_some();
    let inventory_mounted = host.plugin_info("service-plugins").is_some();
    if mcp_mounted && inventory_mounted {
        return;
    }
    let weak = Arc::downgrade(rt);
    let mcp_service: Arc<McpRegistryService> = Arc::new(McpRegistryService::new());
    let mcp_def = PluginDefinition::new(
        PluginSpec::new("service-mcp", "@close/mcp")
            .with_description("MCP client seam: configured servers and their tools")
            .with_requires([TOOLS_SERVICE.name()])
            .with_provides(["mcp"]),
        move |ctx| {
            if ctx.get(TOOLS_SERVICE).is_none() {
                return Err("tools service is not available".to_string());
            }
            let runtime = weak
                .upgrade()
                .ok_or_else(|| "service runtime was dropped".to_string())?;
            mcp_service.bind(runtime.tools());
            let statuses = mcp_service.reload_with_reports();
            let cleanup = Arc::clone(&mcp_service);
            ctx.effect("mcp:cleanup", Box::new(move || cleanup.cleanup()))
                .map_err(|e| e.to_string())?;
            ctx.provide(MCP_SERVICE, mcp_service.clone() as Arc<dyn McpService>)
                .map(|_| ())
                .map_err(|e| e.to_string())?;
            let _ = statuses;
            Ok(())
        },
    );
    if !mcp_mounted {
        rt.register_plugin(mcp_def);
    }

    let inventory_def = PluginDefinition::new(
        PluginSpec::new("service-plugins", "@close/plugins")
            .with_description("Installed WASM / manifest plugin inventory")
            .with_provides(["plugins"]),
        |ctx| {
            ctx.provide(
                PLUGINS_SERVICE,
                Arc::new(NativePluginInventory) as Arc<dyn PluginInventoryService>,
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        },
    );
    if !inventory_mounted {
        rt.register_plugin(inventory_def);
    }
}

/// Convenience: ensure services on the process-wide runtime.
pub fn ensure_global_services() -> &'static Arc<ServiceRuntime> {
    let rt = close_core::services::ensure_global();
    ensure_services(rt);
    rt
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn mcp_service_reloads_an_empty_config_cleanly() {
        let dir = std::env::temp_dir().join(format!("close-mcp-svc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let svc = McpRegistryService::with_config_path(dir.join("mcp.json"));
        let tools = Arc::new(RwLock::new(ToolRegistry::new()));
        svc.bind(tools.clone());
        let statuses = svc.reload_with_reports();
        assert!(statuses.is_empty());
        assert_eq!(svc.tool_count(), 0);
        assert!(svc.config_path().ends_with("mcp.json"));
        svc.cleanup();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inventory_reads_manifest_plugins() {
        static ONCE: AtomicUsize = AtomicUsize::new(0);
        let _ = ONCE.fetch_add(1, Ordering::SeqCst);
        let entries = NativePluginInventory::entries_now();
        // No assertion about host contents; the call must be safe and sorted.
        let mut sorted = entries.clone();
        sorted.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.id.cmp(&b.id)));
        assert_eq!(entries, sorted);
    }
}
