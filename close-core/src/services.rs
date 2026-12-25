//! Service tree runtime: the six replaceable capabilities registered as
//! Cordis-style services on the microkernel's `ServiceHost`.
//!
//! Service definitions live in `close_microkernel::contracts`. This module
//! provides the default providers for provider / tools / sandbox / storage /
//! approval (MCP is provided by `close-plugins::services`, which depends on
//! `close-mcp`), mounts them as plugins with reversible effects, keeps the
//! shared registries the front ends actually use, reconciles plugin enablement
//! with the composed profile rows, and produces the live status snapshot shown
//! by the CLI and the GUI Services panel.
//!
//! Existing APIs stay intact: `ProviderRegistry`, `ToolRegistry`, `sandbox`,
//! `approval` and their callers keep their signatures; the service tree wraps
//! the same live registries so replacing the service replaces what the runtime
//! observes.

use crate::approval::{self, Decision};
use crate::config::Config;
use crate::profile::{CompositionReport, Row};
use crate::provider::ProviderRegistry;
use crate::sandbox::{self, Policy};
use crate::tool::ToolRegistry;
use close_microkernel::contracts::{
    names, ApprovalService, McpService, ProviderService, SandboxService, StorageService,
    ToolRegistryService, APPROVAL_SERVICE, MCP_SERVICE, PROVIDER_SERVICE, SANDBOX_SERVICE,
    STORAGE_SERVICE, TOOLS_SERVICE,
};
use close_microkernel::plugin::{
    PluginDefinition, PluginSpec, ServiceHost,
};
use close_microkernel::service::{ServiceChange, ServiceError};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

// ===========================================================================
// Service adapters
// ===========================================================================

/// `provider` service backed by Close's live `ProviderRegistry`.
pub struct CoreProviderService {
    registry: Arc<ProviderRegistry>,
}

impl CoreProviderService {
    pub fn new(registry: Arc<ProviderRegistry>) -> Self {
        Self { registry }
    }
}

impl ProviderService for CoreProviderService {
    fn provider_ids(&self) -> Vec<String> {
        self.registry.ids()
    }
    fn has_provider(&self, id: &str) -> bool {
        self.registry.get(id).is_some()
    }
    fn provider_count(&self) -> usize {
        self.registry.len()
    }
}

/// `tools` service backed by Close's live tool registry.
pub struct CoreToolService {
    tools: Arc<RwLock<ToolRegistry>>,
}

impl CoreToolService {
    pub fn new(tools: Arc<RwLock<ToolRegistry>>) -> Self {
        Self { tools }
    }
}

impl ToolRegistryService for CoreToolService {
    fn tool_names(&self) -> Vec<String> {
        let reg = self.tools.read();
        let mut names: Vec<String> = reg.specs_all().into_iter().map(|s| s.name).collect();
        names.sort();
        names
    }
    fn exposed_tool_names(&self) -> Vec<String> {
        let reg = self.tools.read();
        let mut names: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
        names.sort();
        names
    }
    fn has_tool(&self, name: &str) -> bool {
        self.tools.read().has(name)
    }
    fn tool_count(&self) -> usize {
        self.tools.read().len()
    }
}

/// `sandbox` service backed by Close's in-process capability policy.
pub struct CoreSandboxService;

impl SandboxService for CoreSandboxService {
    fn mode(&self) -> String {
        sandbox::mode().as_str().to_string()
    }
    fn workspace(&self) -> String {
        Policy::current().workspace().display().to_string()
    }
    fn describe(&self) -> String {
        Policy::current().describe()
    }
    fn check_write(&self, path: &std::path::Path) -> Result<(), String> {
        Policy::current().check_write(path).map_err(|d| d.to_string())
    }
    fn check_read(&self, path: &std::path::Path) -> Result<(), String> {
        Policy::current().check_read(path).map_err(|d| d.to_string())
    }
    fn kernel_backend_available(&self) -> bool {
        sandbox::kernel_backend_available()
    }
}

/// `approval` service backed by Close's in-place approval gate.
pub struct CoreApprovalService;

impl ApprovalService for CoreApprovalService {
    fn pending_count(&self) -> usize {
        approval::pending_count()
    }
    fn pending_ids(&self) -> Vec<String> {
        approval::pending_ids()
    }
    fn resolve(&self, approval_id: &str, approve: bool) -> Result<(), String> {
        let decision = if approve {
            Decision::Approve
        } else {
            Decision::Deny
        };
        approval::resolve(approval_id, decision).map_err(|e| e.to_string())
    }
    fn resolve_all_for_session(&self, session_id: &str, approve: bool) -> usize {
        let decision = if approve {
            Decision::Approve
        } else {
            Decision::Deny
        };
        approval::resolve_all_for_session(session_id, decision)
    }
    fn timeout_secs(&self, configured: u32) -> u64 {
        approval::timeout_secs(configured)
    }
}

/// `storage` service backed by an atomic JSON file (or memory for tests).
pub struct FileStorageService {
    path: Option<PathBuf>,
    data: RwLock<BTreeMap<String, String>>,
    backend: String,
}

impl FileStorageService {
    /// Open (or create lazily) a file-backed store at `path`.
    pub fn new(path: PathBuf) -> Self {
        let mut data = BTreeMap::new();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&raw) {
                data = map;
            }
        }
        let backend = format!("file:{}", path.display());
        Self {
            path: Some(path),
            data: RwLock::new(data),
            backend,
        }
    }

    /// Default store under the application data root.
    pub fn default_in_data_root() -> Self {
        Self::new(crate::paths::data_root().join("service_storage.json"))
    }

    /// Process-local store (tests, ephemeral embeddings).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: RwLock::new(BTreeMap::new()),
            backend: "memory".to_string(),
        }
    }

    fn persist(&self, data: &BTreeMap<String, String>) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let rendered = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, rendered).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl StorageService for FileStorageService {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.data.read().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let snapshot = {
            let mut data = self.data.write();
            data.insert(key.to_string(), value.to_string());
            data.clone()
        };
        self.persist(&snapshot)
    }
    fn remove(&self, key: &str) -> Result<bool, String> {
        let (existed, snapshot) = {
            let mut data = self.data.write();
            let existed = data.remove(key).is_some();
            (existed, data.clone())
        };
        if existed {
            self.persist(&snapshot)?;
        }
        Ok(existed)
    }
    fn keys(&self) -> Result<Vec<String>, String> {
        Ok(self.data.read().keys().cloned().collect())
    }
    fn backend(&self) -> String {
        self.backend.clone()
    }
}

// ===========================================================================
// ServiceRuntime
// ===========================================================================

type ProviderSlot = Arc<Mutex<Arc<ProviderRegistry>>>;
type ToolSlot = Arc<Mutex<Arc<RwLock<ToolRegistry>>>>;
type DynSlot<T> = Arc<Mutex<Arc<T>>>;

/// Live service tree + the shared registries it exposes.
pub struct ServiceRuntime {
    host: Arc<ServiceHost>,
    provider_slot: ProviderSlot,
    tool_slot: ToolSlot,
    sandbox_slot: DynSlot<dyn SandboxService>,
    storage_slot: DynSlot<dyn StorageService>,
    approval_slot: DynSlot<dyn ApprovalService>,
    profile_plugins: Mutex<Vec<PluginDefinition>>,
    profile_report: Mutex<Option<CompositionReport>>,
}

impl ServiceRuntime {
    /// Build a runtime with default providers and mount the base plugins
    /// according to the current profile composition.
    pub fn new() -> Arc<Self> {
        Self::new_on_host(ServiceHost::new())
    }

    /// Build a runtime on an existing service host (the kernel's own host, so
    /// `kernel.services()` and the runtime observe the same service tree).
    pub fn new_on_host(host: Arc<ServiceHost>) -> Arc<Self> {
        let provider_slot: ProviderSlot = Arc::new(Mutex::new(Arc::new(ProviderRegistry::new())));
        let tools_arc = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let reg = tools_arc.read();
            crate::tools::register_builtins(&reg);
        }
        let tool_slot: ToolSlot = Arc::new(Mutex::new(tools_arc));
        let storage_default: Arc<dyn StorageService> =
            Arc::new(FileStorageService::default_in_data_root());
        let sandbox_slot: DynSlot<dyn SandboxService> = Arc::new(Mutex::new(Arc::new(CoreSandboxService) as Arc<dyn SandboxService>));
        let storage_slot: DynSlot<dyn StorageService> = Arc::new(Mutex::new(storage_default));
        let approval_slot: DynSlot<dyn ApprovalService> = Arc::new(Mutex::new(Arc::new(CoreApprovalService) as Arc<dyn ApprovalService>));
        let runtime = Arc::new(Self {
            host,
            provider_slot,
            tool_slot,
            sandbox_slot,
            storage_slot,
            approval_slot,
            profile_plugins: Mutex::new(Vec::new()),
            profile_report: Mutex::new(None),
        });
        runtime.register_base_plugins();
        let report = crate::profile::compose_global().ok();
        if let Some(rep) = &report {
            *runtime.profile_report.lock() = Some(rep.report.clone());
        }
        runtime.reconcile_profile_report(report.as_ref().map(|c| &c.report));
        runtime
    }

    fn register_base_plugins(&self) {
        let pslot = Arc::clone(&self.provider_slot);
        let provider_def = PluginDefinition::new(
            PluginSpec::new("service-provider", "@close/provider")
                .with_description("Model provider registry seam")
                .with_provides([names::PROVIDER]),
            move |ctx| {
                let registry = pslot.lock().clone();
                ctx.provide(
                    PROVIDER_SERVICE,
                    Arc::new(CoreProviderService::new(registry)) as Arc<dyn ProviderService>,
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            },
        );
        let tslot = Arc::clone(&self.tool_slot);
        let tools_def = PluginDefinition::new(
            PluginSpec::new("service-tools", "@close/tools")
                .with_description("Model-facing tool registry seam")
                .with_provides([names::TOOLS]),
            move |ctx| {
                let tools = tslot.lock().clone();
                ctx.provide(
                    TOOLS_SERVICE,
                    Arc::new(CoreToolService::new(tools)) as Arc<dyn ToolRegistryService>,
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            },
        );
        let sslot = Arc::clone(&self.sandbox_slot);
        let sandbox_def = PluginDefinition::new(
            PluginSpec::new("service-sandbox", "@close/sandbox")
                .with_description("Capability / sandbox policy seam")
                .with_provides([names::SANDBOX]),
            move |ctx| {
                let svc = sslot.lock().clone();
                ctx.provide(SANDBOX_SERVICE, svc)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
        );
        let stslot = Arc::clone(&self.storage_slot);
        let storage_def = PluginDefinition::new(
            PluginSpec::new("service-storage", "@close/storage")
                .with_description("Key-value storage seam")
                .with_provides([names::STORAGE]),
            move |ctx| {
                let svc = stslot.lock().clone();
                ctx.provide(STORAGE_SERVICE, svc)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
        );
        let aslot = Arc::clone(&self.approval_slot);
        let approval_def = PluginDefinition::new(
            PluginSpec::new("service-approval", "@close/approval")
                .with_description("In-place approval gate seam")
                .with_provides([names::APPROVAL]),
            move |ctx| {
                let svc = aslot.lock().clone();
                ctx.provide(APPROVAL_SERVICE, svc)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
        );
        let mut list = self.profile_plugins.lock();
        for def in [provider_def, tools_def, sandbox_def, storage_def, approval_def] {
            if !list.iter().any(|d| d.spec.id == def.spec.id) {
                list.push(def);
            }
        }
    }

    pub fn host(&self) -> Arc<ServiceHost> {
        Arc::clone(&self.host)
    }

    pub fn providers(&self) -> Arc<ProviderRegistry> {
        self.provider_slot.lock().clone()
    }

    pub fn tools(&self) -> Arc<RwLock<ToolRegistry>> {
        self.tool_slot.lock().clone()
    }

    pub fn storage(&self) -> Arc<dyn StorageService> {
        self.storage_slot.lock().clone()
    }

    /// Register an additional profile-reconciled plugin (e.g. `service-mcp`
    /// from `close-plugins`), then mount it if its profile row is enabled.
    pub fn register_plugin(&self, def: PluginDefinition) {
        {
            let mut list = self.profile_plugins.lock();
            if let Some(existing) = list.iter_mut().find(|d| d.spec.id == def.spec.id) {
                *existing = def;
            } else {
                list.push(def);
            }
        }
        let report = self.profile_report.lock().clone();
        self.reconcile_profile_report(report.as_ref());
    }

    /// Apply a freshly composed profile report: unmount disabled plugins and
    /// mount enabled ones. `None` falls back to the shipped profile template.
    pub fn reconcile_profile(&self, report: Option<&CompositionReport>) {
        *self.profile_report.lock() = report.cloned();
        self.reconcile_profile_report(report);
    }

    fn reconcile_profile_report(&self, report: Option<&CompositionReport>) {
        let defs: Vec<PluginDefinition> = self.profile_plugins.lock().clone();
        reconcile_plugins_with_report(&self.host, defs, report);
    }

    /// Replace the live provider registry. The `provider` service binding is
    /// replaced (incrementing its generation) so active consumers reload.
    pub fn install_providers(&self, registry: Arc<ProviderRegistry>) -> Result<Option<ServiceChange>, ServiceError> {
        *self.provider_slot.lock() = Arc::clone(&registry);
        let active = self
            .host
            .plugin_info("service-provider")
            .map(|p| p.state == "active")
            .unwrap_or(false);
        if !active {
            return Ok(None);
        }
        let change = self.host.put_service(
            PROVIDER_SERVICE,
            Arc::new(CoreProviderService::new(registry)) as Arc<dyn ProviderService>,
            "runtime:provider",
        )?;
        Ok(Some(change))
    }

    /// Replace the live tool registry; the `tools` service is rebound so the
    /// MCP plugin (which requires `tools`) reloads against it.
    pub fn install_tools(
        &self,
        tools: Arc<RwLock<ToolRegistry>>,
    ) -> Result<Option<ServiceChange>, ServiceError> {
        *self.tool_slot.lock() = Arc::clone(&tools);
        let active = self
            .host
            .plugin_info("service-tools")
            .map(|p| p.state == "active")
            .unwrap_or(false);
        if !active {
            return Ok(None);
        }
        let change = self.host.put_service(
            TOOLS_SERVICE,
            Arc::new(CoreToolService::new(tools)) as Arc<dyn ToolRegistryService>,
            "runtime:tools",
        )?;
        Ok(Some(change))
    }

    pub fn install_sandbox(&self, svc: Arc<dyn SandboxService>) -> Result<ServiceChange, ServiceError> {
        *self.sandbox_slot.lock() = Arc::clone(&svc);
        self.host.put_service(SANDBOX_SERVICE, svc, "external:sandbox")
    }

    pub fn install_storage(&self, svc: Arc<dyn StorageService>) -> Result<ServiceChange, ServiceError> {
        *self.storage_slot.lock() = Arc::clone(&svc);
        self.host.put_service(STORAGE_SERVICE, svc, "external:storage")
    }

    pub fn install_approval(&self, svc: Arc<dyn ApprovalService>) -> Result<ServiceChange, ServiceError> {
        *self.approval_slot.lock() = Arc::clone(&svc);
        self.host.put_service(APPROVAL_SERVICE, svc, "external:approval")
    }

    /// Replace the MCP service binding (e.g. GUI's live registry-bound MCP
    /// adapter). Requires `service-mcp` registered via `register_plugin`.
    pub fn install_mcp(&self, svc: Arc<dyn McpService>) -> Result<ServiceChange, ServiceError> {
        self.host.put_service(MCP_SERVICE, svc, "runtime:mcp")
    }

    /// Rich JSON status for `GET /api/services` and `close services --json`.
    pub fn snapshot_json(&self) -> Value {
        let snap = self.host.snapshot();
        let services: Vec<Value> = snap
            .services
            .iter()
            .map(|svc| {
                let detail = match svc.name.as_str() {
                    n if n == names::PROVIDER => match self.host.service(PROVIDER_SERVICE) {
                        Some(p) => json!({
                            "provider_ids": p.provider_ids(),
                            "count": p.provider_count(),
                        }),
                        None => Value::Null,
                    },
                    n if n == names::TOOLS => match self.host.service(TOOLS_SERVICE) {
                        Some(t) => json!({
                            "tool_count": t.tool_count(),
                            "exposed_count": t.exposed_tool_names().len(),
                            "tool_names": t.tool_names(),
                        }),
                        None => Value::Null,
                    },
                    n if n == names::SANDBOX => match self.host.service(SANDBOX_SERVICE) {
                        Some(s) => json!({
                            "mode": s.mode(),
                            "workspace": s.workspace(),
                            "describe": s.describe(),
                            "kernel_backend_available": s.kernel_backend_available(),
                        }),
                        None => Value::Null,
                    },
                    n if n == names::MCP => match self.host.service(MCP_SERVICE) {
                        Some(m) => json!({
                            "config_path": m.config_path(),
                            "tool_count": m.tool_count(),
                            "servers": m.server_statuses(),
                        }),
                        None => Value::Null,
                    },
                    n if n == names::STORAGE => match self.host.service(STORAGE_SERVICE) {
                        Some(s) => json!({
                            "backend": s.backend(),
                            "keys": s.keys().unwrap_or_default(),
                        }),
                        None => Value::Null,
                    },
                    n if n == names::APPROVAL => match self.host.service(APPROVAL_SERVICE) {
                        Some(a) => json!({
                            "pending_count": a.pending_count(),
                            "pending_ids": a.pending_ids(),
                        }),
                        None => Value::Null,
                    },
                    n if n == names::PLUGINS => match self.host.service(close_microkernel::contracts::PLUGINS_SERVICE) {
                        Some(p) => json!({
                            "entries": p.entries(),
                        }),
                        None => Value::Null,
                    },
                    _ => Value::Null,
                };
                json!({
                    "name": svc.name,
                    "type_name": svc.type_name,
                    "provider": svc.provider,
                    "generation": svc.generation,
                    "replace_count": svc.replace_count,
                    "detail": detail,
                })
            })
            .collect();
        let profile = match self.profile_report.lock().clone() {
            Some(report) => {
                let mut v = serde_json::to_value(&report).unwrap_or(Value::Null);
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                v
            }
            None => match crate::profile::compose_global() {
                Ok(comp) => {
                    let mut v = serde_json::to_value(&comp.report).unwrap_or(Value::Null);
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("ok".into(), json!(true));
                    }
                    v
                }
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            },
        };
        json!({
            "services": services,
            "plugins": snap.plugins,
            "active_order": snap.mount_order,
            "events": snap.events,
            "event_names": snap.event_names,
            "profile": profile,
            "hmr": crate::profile::global_hmr().status(),
        })
    }
}

/// Mount enabled plugins and unmount disabled ones according to profile rows.
pub fn reconcile_plugins_with_report(
    host: &Arc<ServiceHost>,
    defs: Vec<PluginDefinition>,
    report: Option<&CompositionReport>,
) {
    for def in defs {
        let id = def.spec.id.clone();
        let enabled = report
            .map(|r| plugin_row_enabled(r, &id, &def.spec.name))
            .unwrap_or(true);
        if enabled {
            match host.plugin_info(&id) {
                Some(info) if info.state == "active" || info.state == "pending" => {}
                Some(info) if info.state == "failed" => {
                    let _ = host.reload(&id);
                }
                _ => {
                    if let Err(e) = host.mount(def.clone()) {
                        tracing::warn!(plugin = %id, error = %e, "service plugin failed to mount");
                    }
                }
            }
        } else if host.plugin_info(&id).is_some() {
            if let Err(e) = host.unmount(&id) {
                tracing::warn!(plugin = %id, error = %e, "service plugin failed to unmount");
                let _ = host.remove_failed(&id);
            }
        }
    }
}

/// Whether a profile row enables (`!disabled`) the plugin with this id/name.
/// A plugin with no matching row is enabled by default.
pub fn plugin_row_enabled(report: &CompositionReport, id: &str, name: &str) -> bool {
    report
        .rows
        .iter()
        .filter(|r| r.kind == "plugin")
        .rfind(|r| r.id == id || r.name.as_deref() == Some(name))
        .map(|r| !r.disabled)
        .unwrap_or(true)
}

/// Helper for callers that only have rows.
pub fn rows_plugin_enabled(rows: &[Row], id: &str, name: &str) -> bool {
    rows.iter()
        .filter(|r| r.kind == "plugin")
        .rfind(|r| r.id == id || r.name.as_deref() == Some(name))
        .map(|r| !r.disabled)
        .unwrap_or(true)
}

/// Called from the HMR reload path: reconcile the global runtime (if it has
/// been initialized) with the freshly composed profile rows. Never initializes
/// the global runtime on its own, so background watchers do not touch user
/// state in tests or tools that never booted it.
pub fn apply_profile_composition(report: &CompositionReport) {
    if let Some(rt) = GLOBAL.get() {
        rt.reconcile_profile(Some(report));
    }
}

static GLOBAL: OnceLock<Arc<ServiceRuntime>> = OnceLock::new();

/// The process-wide service runtime, booted on first use.
pub fn global() -> &'static Arc<ServiceRuntime> {
    GLOBAL.get_or_init(ServiceRuntime::new)
}

/// Alias used by front-end boots.
pub fn ensure_global() -> &'static Arc<ServiceRuntime> {
    global()
}

/// Best-effort profile JSON (never panics; reports errors inline).
pub fn profile_json() -> Value {
    match crate::profile::compose_global() {
        Ok(comp) => {
            let mut v = serde_json::to_value(&comp.report).unwrap_or(Value::Null);
            if let Some(obj) = v.as_object_mut() {
                obj.insert("ok".into(), json!(true));
            }
            v
        }
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

/// Short summary string for a service by name (CLI/GUI cards).
pub fn service_details(host: &ServiceHost, name: &str) -> Option<String> {
    match name {
        n if n == names::PROVIDER => host.service(PROVIDER_SERVICE).map(|p| {
            format!("{} provider(s): {}", p.provider_count(), p.provider_ids().join(", "))
        }),
        n if n == names::TOOLS => host.service(TOOLS_SERVICE).map(|t| {
            format!("{} tool(s), {} exposed to the model", t.tool_count(), t.exposed_tool_names().len())
        }),
        n if n == names::SANDBOX => host.service(SANDBOX_SERVICE).map(|s| s.describe()),
        n if n == names::MCP => host.service(MCP_SERVICE).map(|m| {
            format!("{} server(s), {} tool(s)", m.server_statuses().len(), m.tool_count())
        }),
        n if n == names::STORAGE => host.service(STORAGE_SERVICE).map(|s| format!("backend {}", s.backend())),
        n if n == names::APPROVAL => host.service(APPROVAL_SERVICE).map(|a| {
            format!("{} pending approval(s)", a.pending_count())
        }),
        _ => None,
    }
}

/// Load the effective configuration through the profile layers when layer
/// files exist; returns `None` when the legacy single-file path should run.
pub(crate) fn layered_config_raw(base_raw: &str) -> anyhow::Result<String> {
    crate::profile::compose_document_user(base_raw)
}

/// Best-effort layered config parse for callers without key resolution.
pub fn composed_config_prefs_at(root: &std::path::Path) -> anyhow::Result<Config> {
    let comp = crate::profile::compose_active_at(root).map_err(|e| anyhow::anyhow!(e))?;
    let raw = comp.to_toml_string().map_err(|e| anyhow::anyhow!(e))?;
    toml::from_str::<Config>(&raw).map_err(|e| anyhow::anyhow!(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_storage_is_replaceable_and_reports_backend() {
        let svc = FileStorageService::in_memory();
        assert_eq!(svc.backend(), "memory");
        svc.set("k", "v").unwrap();
        assert_eq!(svc.get("k").unwrap().as_deref(), Some("v"));
        assert_eq!(svc.keys().unwrap(), vec!["k".to_string()]);
        assert!(svc.remove("k").unwrap());
        assert!(!svc.remove("k").unwrap());
    }

    #[test]
    fn file_storage_persists_across_instances() {
        let dir = std::env::temp_dir().join(format!("close-svc-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("store.json");
        let a = FileStorageService::new(path.clone());
        a.set("alpha", "1").unwrap();
        let b = FileStorageService::new(path);
        assert_eq!(b.get("alpha").unwrap().as_deref(), Some("1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sandbox_adapter_reflects_the_live_policy() {
        let svc = CoreSandboxService;
        assert!(!svc.mode().is_empty());
        assert!(!svc.describe().is_empty());
        assert!(!svc.workspace().is_empty());
    }
}
