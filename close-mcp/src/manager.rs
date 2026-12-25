//! MCP server manager: configured fleet, probes, per-tool toggles and views.
//!
//! Local-first parity with Agent Runtime packages/mcp/mcp-manager: every
//! entry in ~/.close-code/mcp.json is manageable at runtime (add, update,
//! remove, enable, disable, restart, probe, per-tool toggles) and views never
//! carry secrets (env values, header values). Entries are local processes or
//! local endpoints you configure yourself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use close_core::tool::ToolRegistry;

use crate::client::{
    McpClient, McpToolDef, SseTransport, StdioTransport, StreamableHttpTransport, Transport,
};
use crate::config::{McpConfig, ServerEntry};
use crate::namespace;
use crate::resources;
use crate::session::ServerTimeouts;
use crate::tool::McpTool;

/// Default startup budget for list/probe when an entry sets none.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Lifecycle phase of one managed server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerPhase {
    Disabled,
    Connected,
    WaitingCredentials,
    Failed,
    Configured,
}

impl ServerPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Connected => "connected",
            Self::WaitingCredentials => "waiting_credentials",
            Self::Failed => "failed",
            Self::Configured => "configured",
        }
    }
}

/// One tool exposed by a connected server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedTool {
    pub name: String,
    pub registered_name: String,
    pub description: String,
    pub enabled: bool,
}

/// Result of connecting one server.
#[derive(Clone)]
pub struct ConnectedServer {
    pub name: String,
    pub client: Arc<Mutex<McpClient>>,
    pub tools: Vec<ManagedTool>,
    pub resources: usize,
    pub resource_templates: usize,
    pub instructions: Option<String>,
    pub server_info: Value,
}

/// Why connecting one server failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectFailure {
    Disabled,
    Validation(String),
    Credentials(String),
    Connect(String),
}

impl ConnectFailure {
    pub fn phase(&self) -> ServerPhase {
        match self {
            Self::Disabled => ServerPhase::Disabled,
            Self::Credentials(_) => ServerPhase::WaitingCredentials,
            Self::Validation(_) | Self::Connect(_) => ServerPhase::Failed,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Disabled => "disabled".into(),
            Self::Validation(m) => m.clone(),
            Self::Credentials(m) => format!("waiting for credentials: {m}"),
            Self::Connect(m) => m.clone(),
        }
    }
}

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ConnectFailure {}

/// One server management view: safe to serialize to the GUI (no secrets).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerView {
    pub name: String,
    pub configured: bool,
    pub enabled: bool,
    pub transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub header_names: Vec<String>,
    #[serde(default)]
    pub env_names: Vec<String>,
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub tools: Vec<ManagedTool>,
    pub tools_disabled: usize,
    pub resources: usize,
    pub resource_templates: usize,
    pub has_instructions: bool,
}

/// Outcome of a one-shot probe (nothing is registered or reserved).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub ok: bool,
    pub tools: Vec<String>,
    pub resources: usize,
    pub resource_templates: usize,
    pub server_info: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub close_confirmed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ProbeResult {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            tools: Vec::new(),
            resources: 0,
            resource_templates: 0,
            server_info: json!({}),
            instructions: None,
            close_confirmed: true,
            error: Some(error.into()),
        }
    }
}

fn transport_timeouts(entry: &ServerEntry, startup_override: Option<Duration>) -> ServerTimeouts {
    let defaults = ServerTimeouts::default();
    let request = entry
        .timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(defaults.request);
    let handshake = startup_override
        .or_else(|| entry.startup_timeout_ms.map(Duration::from_millis))
        .or_else(|| entry.timeout_ms.map(Duration::from_millis))
        .unwrap_or(defaults.handshake);
    ServerTimeouts { handshake, request }
}

fn open_transport(entry: &ServerEntry) -> Result<Box<dyn Transport>, ConnectFailure> {
    let headers: Vec<(String, String)> = entry.headers.clone().into_iter().collect();
    match (&entry.url, &entry.command) {
        (Some(url), _) if entry.wants_streamable_http() => {
            StreamableHttpTransport::connect_with_headers(url, &headers)
                .map(|t| Box::new(t) as Box<dyn Transport>)
                .map_err(|e| ConnectFailure::Connect(e.to_string()))
        }
        (Some(url), _) => SseTransport::connect_with_policy_and_headers(
            url,
            crate::transport::ReconnectPolicy::default(),
            &headers,
        )
        .map(|t| Box::new(t) as Box<dyn Transport>)
        .map_err(|e| ConnectFailure::Connect(e.to_string())),
        (None, Some(command)) => {
            let env: Vec<(String, String)> =
                entry.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            StdioTransport::spawn_with_cwd(command, &entry.args, &env, entry.cwd.as_deref())
                .map(|t| Box::new(t) as Box<dyn Transport>)
                .map_err(|e| ConnectFailure::Connect(e.to_string()))
        }
        (None, None) => Err(ConnectFailure::Validation("entry has neither command nor url".into())),
    }
}

fn tool_views(name: &str, defs: &[McpToolDef], entry: &ServerEntry) -> Vec<ManagedTool> {
    defs.iter()
        .map(|def| ManagedTool {
            name: def.name.clone(),
            registered_name: namespace::tool_name(name, &def.name),
            description: def.description.clone(),
            enabled: entry.tool_enabled(&def.name),
        })
        .collect()
}

fn connect_inner(
    name: &str,
    entry: &ServerEntry,
    startup_override: Option<Duration>,
) -> Result<(ConnectedServer, Vec<McpToolDef>), ConnectFailure> {
    if !entry.enabled {
        return Err(ConnectFailure::Disabled);
    }
    entry.validate(name).map_err(ConnectFailure::Validation)?;
    let transport = open_transport(entry)?;
    let timeouts = transport_timeouts(entry, startup_override);
    let mut client = McpClient::with_timeouts(transport, name, timeouts);
    client
        .initialize()
        .map_err(|e| ConnectFailure::Connect(format!("{e:#}")))?;
    let defs = client
        .list_tools()
        .map_err(|e| ConnectFailure::Connect(format!("tools/list failed: {e:#}")))?;
    let mut resources_count = 0usize;
    let mut templates_count = 0usize;
    if client.supports_resources() {
        if let Ok(list) = client.list_all_resources() {
            resources_count = list.len();
        }
        if let Ok(list) = client.list_all_resource_templates() {
            templates_count = list.len();
        }
    }
    let instructions = client.instructions().map(str::to_string);
    let server_info = client.server_info().clone();
    let tools = tool_views(name, &defs, entry);
    Ok((
        ConnectedServer {
            name: name.to_string(),
            client: Arc::new(Mutex::new(client)),
            tools,
            resources: resources_count,
            resource_templates: templates_count,
            instructions,
            server_info,
        },
        defs,
    ))
}

/// Connect one configured entry, handshake, list tools/resources/instructions.
pub fn connect_entry(
    name: &str,
    entry: &ServerEntry,
    startup_override: Option<Duration>,
) -> Result<ConnectedServer, ConnectFailure> {
    connect_inner(name, entry, startup_override).map(|(c, _)| c)
}

/// Connect every enabled server in config and register its tools/resources.
pub fn register_configured(
    registry: &ToolRegistry,
    config: &McpConfig,
) -> Vec<crate::ServerReport> {
    // A new registry build replaces the visible provider set; clear stale
    // providers/instructions from earlier builds so removed servers disappear.
    resources::clear_providers();
    let mut names = namespace::NamespaceIndex::new();
    let mut reports = Vec::with_capacity(config.servers.len());
    let mut any_provider = false;
    for (name, entry) in &config.servers {
        if !entry.enabled {
            reports.push(crate::ServerReport::disabled(name));
            continue;
        }
        let (connected, defs) = match connect_inner(name, entry, None) {
            Ok(v) => v,
            Err(failure) => {
                tracing::warn!(server = %name, error = %failure, "mcp server unavailable");
                reports.push(crate::ServerReport::failed_with(
                    name,
                    failure.message(),
                    failure.phase().as_str(),
                ));
                continue;
            }
        };
        let mut registered = 0usize;
        let mut disabled = 0usize;
        let mut collisions = Vec::new();
        for def in &defs {
            if !entry.tool_enabled(&def.name) {
                disabled += 1;
                continue;
            }
            match names.claim(name, &def.name) {
                Ok(_) => {
                    registry.register(McpTool::new(name, def, Arc::clone(&connected.client)));
                    registered += 1;
                }
                Err(collision) => {
                    tracing::warn!(server = %name, collision = %collision, "mcp tool name collision");
                    collisions.push(collision.to_string());
                }
            }
        }
        resources::register_provider(name, Arc::clone(&connected.client));
        resources::set_server_instructions(name, connected.instructions.as_deref());
        any_provider = true;
        let mut report = crate::ServerReport::ok(
            name,
            registered,
            connected.resources,
            connected.instructions.is_some(),
        );
        report.tools_disabled = disabled;
        if !collisions.is_empty() {
            report.error = Some(format!(
                "{} tool name collision(s) skipped: {}",
                collisions.len(),
                collisions.join("; ")
            ));
        }
        reports.push(report);
    }
    if any_provider {
        resources::register_resource_tools(registry);
    }
    reports
}

/// The user-facing MCP manager (durable operations over mcp.json).
#[derive(Debug, Clone)]
pub struct McpManager {
    config_path: PathBuf,
}

impl McpManager {
    pub fn user() -> Self {
        Self { config_path: McpConfig::path() }
    }

    pub fn with_config_path(config_path: PathBuf) -> Self {
        Self { config_path }
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn config(&self) -> McpConfig {
        McpConfig::load_from(&self.config_path)
    }

    pub fn save_config(&self, cfg: &McpConfig) -> anyhow::Result<()> {
        cfg.save_to(&self.config_path)
    }

    pub fn add(&self, name: &str, entry: ServerEntry) -> anyhow::Result<()> {
        let mut cfg = self.config();
        entry.validate(name).map_err(|e| anyhow::anyhow!(e))?;
        cfg.upsert(name, entry)?;
        self.save_config(&cfg)
    }

    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        let mut cfg = self.config();
        let existed = cfg.remove(name);
        if existed {
            self.save_config(&cfg)?;
        }
        Ok(existed)
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> anyhow::Result<()> {
        let mut cfg = self.config();
        let entry = cfg
            .servers
            .get_mut(name)
            .ok_or_else(|| anyhow::anyhow!("mcp server '{name}' is not configured"))?;
        entry.enabled = enabled;
        self.save_config(&cfg)
    }

    pub fn set_tool_enabled(&self, server: &str, tool: &str, enabled: bool) -> anyhow::Result<()> {
        let mut cfg = self.config();
        cfg.set_tool_enabled(server, tool, enabled)?;
        self.save_config(&cfg)
    }

    pub fn probe(&self, name: &str, timeout: Option<Duration>) -> ProbeResult {
        let cfg = self.config();
        let Some(entry) = cfg.servers.get(name) else {
            return ProbeResult::failed(format!("mcp server '{name}' is not configured"));
        };
        let mut probe = entry.clone();
        probe.enabled = true;
        self.probe_entry(name, &probe, timeout)
    }

    fn probe_entry(&self, name: &str, entry: &ServerEntry, timeout: Option<Duration>) -> ProbeResult {
        let budget = timeout.unwrap_or(DEFAULT_PROBE_TIMEOUT);
        let mut probe = entry.clone();
        probe.startup_timeout_ms = Some(budget.as_millis().max(1) as u64);
        match connect_entry(name, &probe, Some(budget)) {
            Ok(connected) => ProbeResult {
                ok: true,
                tools: connected.tools.iter().map(|t| t.name.clone()).collect(),
                resources: connected.resources,
                resource_templates: connected.resource_templates,
                server_info: connected.server_info.clone(),
                instructions: connected.instructions.clone(),
                close_confirmed: true,
                error: None,
            },
            Err(failure) => ProbeResult::failed(failure.message()),
        }
    }

    pub fn list(&self, connect: bool, timeout: Option<Duration>) -> Vec<ServerView> {
        let cfg = self.config();
        cfg.servers
            .iter()
            .map(|(name, entry)| {
                let header_names: Vec<String> = entry.headers.keys().cloned().collect();
                let env_names: Vec<String> = entry.env.keys().cloned().collect();
                let transport = if entry.url.is_some() {
                    if entry.wants_streamable_http() { "http".into() } else { "sse".into() }
                } else {
                    "stdio".into()
                };
                let mut view = ServerView {
                    name: name.clone(),
                    configured: true,
                    enabled: entry.enabled,
                    transport,
                    command: entry.command.clone(),
                    url: entry.url.clone(),
                    header_names,
                    env_names,
                    phase: if entry.enabled {
                        ServerPhase::Configured.as_str().into()
                    } else {
                        ServerPhase::Disabled.as_str().into()
                    },
                    error: None,
                    tools: Vec::new(),
                    tools_disabled: entry.disabled_tools.len(),
                    resources: 0,
                    resource_templates: 0,
                    has_instructions: false,
                };
                if connect && entry.enabled {
                    match connect_inner(name, entry, timeout) {
                        Ok((connected, _)) => {
                            view.phase = ServerPhase::Connected.as_str().into();
                            view.tools = connected.tools.clone();
                            view.tools_disabled = connected.tools.iter().filter(|t| !t.enabled).count();
                            view.resources = connected.resources;
                            view.resource_templates = connected.resource_templates;
                            view.has_instructions = connected.instructions.is_some();
                        }
                        Err(failure) => {
                            view.phase = failure.phase().as_str().into();
                            view.error = Some(failure.message());
                        }
                    }
                }
                view
            })
            .collect()
    }

    pub fn restart(&self, name: &str) -> anyhow::Result<ProbeResult> {
        let cfg = self.config();
        let entry = cfg
            .servers
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("mcp server '{name}' is not configured"))?;
        if !entry.enabled {
            anyhow::bail!("mcp server '{name}' is disabled");
        }
        Ok(self.probe_entry(name, entry, None))
    }

    pub fn resources(&self, server: &str) -> anyhow::Result<Value> {
        let cfg = self.config();
        let entry = cfg
            .servers
            .get(server)
            .ok_or_else(|| anyhow::anyhow!("mcp server '{server}' is not configured"))?;
        let (connected, _) =
            connect_inner(server, entry, None).map_err(|e| anyhow::anyhow!(e.message()))?;
        let mut guard = connected
            .client
            .lock()
            .map_err(|_| anyhow::anyhow!("mcp client mutex poisoned"))?;
        let resources = if guard.supports_resources() {
            guard.list_all_resources().unwrap_or_default()
        } else {
            Vec::new()
        };
        let templates = if guard.supports_resources() {
            guard.list_all_resource_templates().unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(json!({ "server": server, "resources": resources, "resourceTemplates": templates }))
    }
}

/// Decode a KEY=VALUE pair list into a map (CLI headers/env).
pub fn parse_pairs(pairs: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for pair in pairs {
        let Some((k, v)) = pair.split_once('=') else {
            anyhow::bail!("expected KEY=VALUE, got '{pair}'");
        };
        if k.trim().is_empty() {
            anyhow::bail!("key must not be empty in '{pair}'");
        }
        out.insert(k.trim().to_string(), v.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close-mcp-mgr-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("mcp.json")
    }

    #[test]
    fn parse_pairs_rejects_missing_equals_and_empty_keys() {
        let ok = parse_pairs(&["A=1".into(), "B=x=y".into()]).unwrap();
        assert_eq!(ok.get("A").map(String::as_str), Some("1"));
        assert_eq!(ok.get("B").map(String::as_str), Some("x=y"));
        assert!(parse_pairs(&["nope".into()]).is_err());
        assert!(parse_pairs(&["=v".into()]).is_err());
    }

    #[test]
    fn add_remove_enable_and_toggles_persist() {
        let path = temp_config("crud");
        let dir = path.parent().unwrap().to_path_buf();
        let mgr = McpManager::with_config_path(path);
        let entry: ServerEntry =
            serde_json::from_str(r#"{"url":"http://127.0.0.1:1/mcp","transport":"http"}"#).unwrap();
        mgr.add("svc", entry).unwrap();
        assert_eq!(mgr.config().servers.len(), 1);
        mgr.set_tool_enabled("svc", "danger", false).unwrap();
        assert!(!mgr.config().servers["svc"].tool_enabled("danger"));
        mgr.set_tool_enabled("svc", "danger", true).unwrap();
        assert!(mgr.config().servers["svc"].tool_enabled("danger"));
        mgr.set_enabled("svc", false).unwrap();
        assert!(!mgr.config().servers["svc"].enabled);
        let views = mgr.list(false, None);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].phase, "disabled");
        assert!(mgr.remove("svc").unwrap());
        assert!(!mgr.remove("svc").unwrap());
        assert!(mgr.set_enabled("svc", true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn views_never_leak_header_or_env_values() {
        let path = temp_config("secrets");
        let dir = path.parent().unwrap().to_path_buf();
        let mgr = McpManager::with_config_path(path);
        let entry: ServerEntry = serde_json::from_str(
            r#"{"url":"http://127.0.0.1:1/mcp","transport":"http","headers":{"X-Custom":"header-secret-value"},"env":{"API_KEY":"secret-value"}}"#,
        )
        .unwrap();
        mgr.add("svc", entry).unwrap();
        let views = mgr.list(false, None);
        let json = serde_json::to_string(&views).unwrap();
        assert!(json.contains("X-Custom"));
        assert!(json.contains("API_KEY"));
        assert!(!json.contains("header-secret-value"));
        assert!(!json.contains("secret-value"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
