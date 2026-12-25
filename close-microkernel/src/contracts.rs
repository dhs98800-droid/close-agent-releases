//! Core capability service definitions (the "seam" contracts).
//!
//! Aligns with reference's capability seams (`docs/architecture.md`: Service
//! Definition — Service Provider — Consumer): the six replaceable capabilities
//! Close's kernel exposes are declared here as object-safe traits and typed
//! `ServiceKey`s. Concrete providers live in `close-core`, `close-plugins`
//! and the front ends, and can be swapped at runtime without changing callers.

use crate::service::ServiceKey;
use serde::{Deserialize, Serialize};

/// Service names used by the registry, profile rows and status panels.
pub mod names {
    pub const PROVIDER: &str = "provider";
    pub const TOOLS: &str = "tools";
    pub const SANDBOX: &str = "sandbox";
    pub const MCP: &str = "mcp";
    pub const STORAGE: &str = "storage";
    pub const APPROVAL: &str = "approval";
    pub const PLUGINS: &str = "plugins";
}

pub static PROVIDER_SERVICE: ServiceKey<dyn ProviderService> = ServiceKey::new(names::PROVIDER);
pub static TOOLS_SERVICE: ServiceKey<dyn ToolRegistryService> = ServiceKey::new(names::TOOLS);
pub static SANDBOX_SERVICE: ServiceKey<dyn SandboxService> = ServiceKey::new(names::SANDBOX);
pub static MCP_SERVICE: ServiceKey<dyn McpService> = ServiceKey::new(names::MCP);
pub static STORAGE_SERVICE: ServiceKey<dyn StorageService> = ServiceKey::new(names::STORAGE);
pub static APPROVAL_SERVICE: ServiceKey<dyn ApprovalService> = ServiceKey::new(names::APPROVAL);
pub static PLUGINS_SERVICE: ServiceKey<dyn PluginInventoryService> = ServiceKey::new(names::PLUGINS);

/// Model provider registry seam.
pub trait ProviderService: Send + Sync {
    /// Stable provider ids currently registered.
    fn provider_ids(&self) -> Vec<String>;
    fn has_provider(&self, id: &str) -> bool;
    fn provider_count(&self) -> usize;
}

/// Model-facing tool registry seam.
pub trait ToolRegistryService: Send + Sync {
    /// Every registered tool name, sorted.
    fn tool_names(&self) -> Vec<String>;
    /// Tool names exposed to the model (the rest stay callable by name).
    fn exposed_tool_names(&self) -> Vec<String>;
    fn has_tool(&self, name: &str) -> bool;
    fn tool_count(&self) -> usize;
}

/// Sandbox / capability policy seam.
pub trait SandboxService: Send + Sync {
    /// Active tier: `read-only` | `workspace` | `danger`.
    fn mode(&self) -> String;
    /// Writable workspace root.
    fn workspace(&self) -> String;
    /// Human-readable one-line policy description.
    fn describe(&self) -> String;
    fn check_write(&self, path: &std::path::Path) -> Result<(), String>;
    fn check_read(&self, path: &std::path::Path) -> Result<(), String>;
    fn kernel_backend_available(&self) -> bool;
}

/// One MCP server's connection status, shared by status panels and tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub ok: bool,
    pub tools: usize,
    pub error: Option<String>,
}

/// MCP client seam: configured servers and the tools they contribute.
pub trait McpService: Send + Sync {
    fn server_statuses(&self) -> Vec<McpServerStatus>;
    fn tool_count(&self) -> usize;
    /// Reconnect/register from configuration and return the fresh statuses.
    fn reload(&self) -> Vec<McpServerStatus>;
    fn config_path(&self) -> String;
}

/// Key-value persistence seam backing service state.
pub trait StorageService: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn remove(&self, key: &str) -> Result<bool, String>;
    fn keys(&self) -> Result<Vec<String>, String>;
    /// Backend description, e.g. `file:<path>` or `memory`.
    fn backend(&self) -> String;
}

/// One installed plugin entry for the inventory service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInventoryEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    /// `wasm` | `manifest`
    pub kind: String,
    pub status: String,
}

/// Installed plugin inventory seam (WASM modules + manifest plugins).
pub trait PluginInventoryService: Send + Sync {
    fn entries(&self) -> Vec<PluginInventoryEntry>;
}

/// In-place approval gate seam (the tool call parks until resolved).
pub trait ApprovalService: Send + Sync {
    fn pending_count(&self) -> usize;
    fn pending_ids(&self) -> Vec<String>;
    /// Resolve one approval: `approve = true` approves, false denies.
    fn resolve(&self, approval_id: &str, approve: bool) -> Result<(), String>;
    /// Resolve every parked approval belonging to one session.
    fn resolve_all_for_session(&self, session_id: &str, approve: bool) -> usize;
    /// Wait ceiling for an approval given the configured timeout (0 = default).
    fn timeout_secs(&self, configured: u32) -> u64;
}
