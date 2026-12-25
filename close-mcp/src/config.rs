//! MCP server configuration: `~/.close-code/mcp.json` (desktop-MCP compatible).
//!
//! v3.2 (extension ecosystem): the same file now carries the settings the
//! MCP manager and per-tool toggles need, while
//! remaining 100% readable by desktop MCP clients:
//!
//! * `headers` / `cwd` — request headers for HTTP transports and the working
//!   directory for stdio servers;
//! * `startup_timeout_ms` / `close_timeout_ms` — separate budgets beside the
//!   existing per-request `timeout_ms`;
//! * `disabled_tools` — per-tool enable toggles that survive restarts;
//! * `tool_loading` — `eager` (default) or `on-demand`.
//!
//! Every new field is optional and absent means the historical behaviour, so
//! an existing `mcp.json` behaves byte-for-byte as before.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpConfig {
    #[serde(default, rename = "mcpServers")]
    pub servers: BTreeMap<String, ServerEntry>,
    /// Unknown top-level keys, kept so a misspelled section is reported
    /// instead of silently ignored (MCP-003).
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEntry {
    /// stdio transport: the command to spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// HTTP transport: the endpoint URL (SSE or Streamable HTTP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional extra HTTP request headers (HTTP transports only).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Working directory for a stdio server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// v1.0.125 (P2-3): which HTTP transport `url` speaks.
    ///
    /// `"sse"` (default for an existing entry) = the deprecated two-endpoint
    /// HTTP+SSE handshake; `"http"` = Streamable HTTP (one endpoint, JSON or
    /// SSE replies, `Mcp-Session-Id`). Absent means "sse" so every existing
    /// mcp.json keeps working unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// Optional per-server deadline in milliseconds, used both for the
    /// initialize handshake and for each later request.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "timeoutMs")]
    pub timeout_ms: Option<u64>,
    /// Budget for the initial connection + tool discovery, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "startupTimeoutMs")]
    pub startup_timeout_ms: Option<u64>,
    /// Budget for transport closure and pending work to settle.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "closeTimeoutMs")]
    pub close_timeout_ms: Option<u64>,
    /// Optional: set false to skip a server without deleting its entry.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Per-tool toggles: tools listed here are connected but not registered.
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "disabledTools")]
    pub disabled_tools: Vec<String>,
    /// `eager` (default) or `on-demand`.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "toolLoading")]
    pub tool_loading: Option<String>,
    /// Keys this version does not know.
    ///
    /// Captured instead of dropped: a typo (`"timeout"` for `timeout_ms`) used
    /// to be ignored in silence, so the setting looked applied and was not
    /// (MCP-003). Callers report these through [`McpConfig::warnings`].
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

impl ServerEntry {
    /// True when this entry selects Streamable HTTP (`transport: "http"` or
    /// `transport: "streamable-http"`).
    ///
    /// Any other value — including none — keeps the historical HTTP+SSE
    /// handshake, so an existing `mcp.json` behaves exactly as it did before
    /// Streamable HTTP existed.
    pub fn wants_streamable_http(&self) -> bool {
        self.transport
            .as_deref()
            .map(str::trim)
            .map(|t| t.eq_ignore_ascii_case("http") || t.eq_ignore_ascii_case("streamable-http"))
            .unwrap_or(false)
    }

    /// A stdio entry is one with a command and no URL.
    pub fn is_stdio(&self) -> bool {
        self.url.is_none() && self.command.is_some()
    }

    /// True when this server's tool is switched on (not in `disabled_tools`).
    pub fn tool_enabled(&self, tool: &str) -> bool {
        !self.disabled_tools.iter().any(|t| t == tool)
    }

    /// Validate the cross-field rules the MCP client and the manager enforce.
    pub fn validate(&self, name: &str) -> Result<(), String> {
        let has_cmd = self.command.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false);
        let has_url = self.url.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false);
        if !has_cmd && !has_url {
            return Err(format!("mcp server '{name}' has neither 'command' nor 'url'"));
        }
        if has_cmd && has_url {
            return Err(format!("mcp server '{name}' cannot declare both 'command' and 'url'"));
        }
        if has_url && !self.args.is_empty() {
            return Err(format!("mcp server '{name}': 'args' applies only to stdio servers"));
        }
        if has_cmd && !self.headers.is_empty() {
            return Err(format!("mcp server '{name}': 'headers' applies only to HTTP servers"));
        }
        if let Some(loading) = &self.tool_loading {
            let l = loading.trim().to_ascii_lowercase();
            if l != "eager" && l != "on-demand" && l != "ondemand" {
                return Err(format!(
                    "mcp server '{name}': tool_loading must be 'eager' or 'on-demand'"
                ));
            }
        }
        if let Some(t) = &self.transport {
            let t = t.trim().to_ascii_lowercase();
            if !t.is_empty() && t != "sse" && t != "http" && t != "streamable-http" && t != "stdio" {
                return Err(format!("mcp server '{name}': unknown transport '{t}'"));
            }
        }
        Ok(())
    }

    /// True when tools should be loaded on demand rather than eagerly.
    pub fn wants_on_demand(&self) -> bool {
        self.tool_loading
            .as_deref()
            .map(|t| t.trim().eq_ignore_ascii_case("on-demand") || t.trim().eq_ignore_ascii_case("ondemand"))
            .unwrap_or(false)
    }
}

fn default_true() -> bool {
    true
}

/// Why the last `McpConfig::load()` could not use the file, if it could not.
static LAST_LOAD_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

impl McpConfig {
    pub fn path() -> std::path::PathBuf {
        close_core::config::Config::user_data_dir().join("mcp.json")
    }

    /// Why the last [`McpConfig::load`] fell back to defaults, or `None`.
    pub fn last_load_error() -> Option<String> {
        match LAST_LOAD_ERROR.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    fn record_load_error(reason: Option<String>) {
        match LAST_LOAD_ERROR.lock() {
            Ok(mut g) => *g = reason,
            Err(p) => *p.into_inner() = reason,
        }
    }

    /// Parse one document. Returns the config plus every ignored key, so a
    /// caller can print them; a malformed document is an error, never an
    /// empty config (MCP-003).
    pub fn parse(text: &str) -> anyhow::Result<(Self, Vec<String>)> {
        let text = text.strip_prefix('﻿').unwrap_or(text);
        let mut cfg: Self = serde_json::from_str(text)
            .map_err(|e| anyhow::anyhow!("mcp.json is not valid JSON: {e}"))?;
        let mut warnings = Vec::new();
        for (name, entry) in cfg.servers.iter_mut() {
            if entry.unknown.is_empty() {
                continue;
            }
            let keys: Vec<&str> = entry.unknown.keys().map(String::as_str).collect();
            warnings.push(format!(
                "mcp server '{name}' has key(s) this version does not understand: {} - they were ignored",
                keys.join(", ")
            ));
            entry.unknown.clear();
        }
        let top: Vec<String> = cfg.unknown.keys().cloned().collect();
        if !top.is_empty() {
            warnings.push(format!(
                "mcp.json has top-level key(s) this version does not understand: {} - they were ignored",
                top.join(", ")
            ));
            cfg.unknown.clear();
        }
        Ok((cfg, warnings))
    }

    /// Serialize to the on-disk shape (pretty JSON, stable key order).
    pub fn to_json(&self) -> anyhow::Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| anyhow::anyhow!("mcp.json serialize: {e}"))
    }

    /// Write atomically to `path` (temp file + rename).
    pub fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = self.to_json()?;
        let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        std::fs::write(&tmp, body.as_bytes())?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Write atomically to [`McpConfig::path()`].
    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&Self::path())
    }

    /// Load from an explicit path (tests, alternate profiles).
    pub fn load_from(path: &std::path::Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                let reason = format!("cannot read {}: {e}", path.display());
                tracing::error!(error = %reason, "mcp.json could not be read; no MCP servers are configured");
                Self::record_load_error(Some(reason));
                return Self::default();
            }
        };
        match Self::parse(&text) {
            Ok((cfg, warnings)) => {
                for warning in warnings {
                    tracing::warn!("{warning}");
                }
                Self::record_load_error(None);
                cfg
            }
            Err(e) => {
                let reason = format!("{}: {e}", path.display());
                tracing::error!(error = %reason, "mcp.json could not be used; no MCP servers are configured");
                Self::record_load_error(Some(reason));
                Self::default()
            }
        }
    }

    /// Read `~/.close-code/mcp.json`.
    ///
    /// A missing file is a normal empty config. A file that exists but cannot
    /// be used is reported at error level and remembered in
    /// [`McpConfig::last_load_error`]; it is never silently treated as "no
    /// servers configured" (MCP-003).
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    /// Add or replace a server entry in memory. Fails on validation.
    pub fn upsert(&mut self, name: &str, entry: ServerEntry) -> anyhow::Result<()> {
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("mcp server name must not be empty");
        }
        entry.validate(name).map_err(|e| anyhow::anyhow!(e))?;
        self.servers.insert(name.to_string(), entry);
        Ok(())
    }

    /// Remove a configured server; returns whether it existed.
    pub fn remove(&mut self, name: &str) -> bool {
        self.servers.remove(name).is_some()
    }

    /// Switch one tool of one server on or off and persist the change.
    pub fn set_tool_enabled(&mut self, server: &str, tool: &str, enabled: bool) -> anyhow::Result<()> {
        let entry = self
            .servers
            .get_mut(server)
            .ok_or_else(|| anyhow::anyhow!("mcp server '{server}' is not configured"))?;
        entry.disabled_tools.retain(|t| t != tool);
        if !enabled {
            entry.disabled_tools.push(tool.to_string());
        }
        entry.disabled_tools.sort();
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stdio_and_sse_entries() {
        let json = r#"{
          "mcpServers": {
            "fs":    { "command": "npx", "args": ["-y", "server-filesystem"], "env": {"A":"1"} },
            "remote":{ "url": "http://localhost:3001/sse" },
            "modern":{ "url": "http://localhost:3002/mcp", "transport": "http" },
            "slow":  { "command": "x", "timeout_ms": 5000 },
            "off":   { "command": "x", "enabled": false }
          }
        }"#;
        let cfg: McpConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.servers.len(), 5);
        assert_eq!(cfg.servers["fs"].command.as_deref(), Some("npx"));
        assert_eq!(cfg.servers["fs"].args.len(), 2);
        assert_eq!(cfg.servers["remote"].url.as_deref(), Some("http://localhost:3001/sse"));
        assert!(!cfg.servers["off"].enabled);
        assert_eq!(cfg.servers["modern"].transport.as_deref(), Some("http"));
        assert!(cfg.servers["remote"].transport.is_none(), "absent = legacy sse");
        assert_eq!(cfg.servers["slow"].timeout_ms, Some(5000));
        assert_eq!(cfg.servers["fs"].timeout_ms, None, "absent = default timeouts");
    }

    #[test]
    fn the_transport_field_selects_streamable_http() {
        let cfg: McpConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "a":{"url":"http://h/mcp","transport":"http"},
                "b":{"url":"http://h/mcp","transport":" Streamable-HTTP "},
                "c":{"url":"http://h/sse"},
                "d":{"url":"http://h/sse","transport":"sse"}
            }}"#,
        )
        .unwrap();
        assert!(cfg.servers["a"].wants_streamable_http());
        assert!(cfg.servers["b"].wants_streamable_http(), "value is trimmed and case-insensitive");
        assert!(!cfg.servers["c"].wants_streamable_http(), "absent keeps the legacy handshake");
        assert!(!cfg.servers["d"].wants_streamable_http());
    }

    /// MCP-003: a broken document is an error, not an empty config.
    #[test]
    fn a_malformed_document_is_an_error() {
        let err = McpConfig::parse(r#"{ "mcpServers": { oops } }"#)
            .expect_err("invalid JSON must not parse");
        assert!(err.to_string().contains("not valid JSON"), "{err}");
    }

    /// MCP-003: a key this version does not know is reported, not swallowed.
    #[test]
    fn unknown_keys_are_reported() {
        let (cfg, warnings) = McpConfig::parse(
            r#"{"mcpServers":{"fs":{"command":"npx","timeout":5000}},"extras":{}}"#,
        )
        .expect("valid JSON with strays");
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(warnings.len(), 2, "one per level: {warnings:?}");
        assert!(warnings[0].contains("timeout"), "{warnings:?}");
        assert!(warnings[0].contains("fs"), "the server must be named: {warnings:?}");
        assert!(warnings[1].contains("extras"), "{warnings:?}");
    }

    /// A clean document produces no warnings.
    #[test]
    fn a_clean_document_has_no_warnings() {
        let (cfg, warnings) = McpConfig::parse(
            r#"{"mcpServers":{"fs":{"command":"npx","timeout_ms":5000}}}"#,
        )
        .expect("valid");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.servers["fs"].timeout_ms, Some(5000));
    }

    #[test]
    fn an_entry_needs_only_a_command_or_a_url() {
        let entry: ServerEntry = serde_json::from_str(r#"{"command":"npx"}"#).unwrap();
        assert!(entry.enabled, "a server is enabled unless it says otherwise");
        assert!(entry.url.is_none());
        assert!(entry.args.is_empty());
        assert_eq!(entry.timeout_ms, None);
    }

    #[test]
    fn extended_fields_round_trip_and_validate() {
        let raw = r#"{"mcpServers":{"svc":{"url":"https://mcp.example.com/mcp","transport":"streamable-http",
            "headers":{"X-Api":"1"},"disabledTools":["danger"],"toolLoading":"on-demand","startupTimeoutMs":5000}}}"#;
        let (cfg, warnings) = McpConfig::parse(raw).expect("parse");
        assert!(warnings.is_empty(), "{warnings:?}");
        let e = &cfg.servers["svc"];
        assert_eq!(e.headers.get("X-Api").map(String::as_str), Some("1"));
        assert!(!e.tool_enabled("danger"));
        assert!(e.tool_enabled("safe"));
        assert!(e.wants_on_demand());
        assert_eq!(e.startup_timeout_ms, Some(5000));
        let json = cfg.to_json().unwrap();
        let again = McpConfig::parse(&json).unwrap().0;
        assert_eq!(again.servers["svc"].headers, e.headers);
        assert_eq!(again.servers["svc"].disabled_tools, e.disabled_tools);
    }

    #[test]
    fn cross_transport_fields_are_refused() {
        let entry: ServerEntry = serde_json::from_str(r#"{"url":"https://x/mcp","args":["a"]}"#).unwrap();
        assert!(entry.validate("svc").unwrap_err().contains("args"));
        let entry: ServerEntry = serde_json::from_str(r#"{"command":"x","headers":{"A":"1"}}"#).unwrap();
        assert!(entry.validate("svc").unwrap_err().contains("headers"));
        let entry: ServerEntry = serde_json::from_str(r#"{"command":"x","url":"https://x/mcp"}"#).unwrap();
        assert!(entry.validate("svc").unwrap_err().contains("both"));
        let ok: ServerEntry = serde_json::from_str(r#"{"url":"https://x/mcp","headers":{"Authorization":"Bearer local"}}"#).unwrap();
        assert!(ok.validate("svc").is_ok());
    }

    #[test]
    fn shipped_memory_mcp_reference_configs_parse_cleanly() {
        for (name, source) in [
            ("memorix", include_str!("../../examples/mcp-memory/memorix.json")),
            ("mcp-reference-memory", include_str!("../../examples/mcp-memory/mcp-reference-memory.json")),
            ("engram", include_str!("../../examples/mcp-memory/engram.json")),
        ] {
            let (cfg, warnings) = McpConfig::parse(source)
                .unwrap_or_else(|e| panic!("{name} reference config must parse: {e}"));
            assert!(warnings.is_empty(), "{name} produced warnings: {warnings:?}");
            assert_eq!(cfg.servers.len(), 1, "{name} must define exactly one server");
            let (server_name, entry) = cfg.servers.iter().next().unwrap();
            assert!(entry.enabled, "{name} entry must be usable when copied");
            assert!(entry.command.is_some(), "{name} must use stdio");
            assert!(entry.url.is_none());
            assert!(!server_name.is_empty());
        }
        let (memorix, _) = McpConfig::parse(include_str!("../../examples/mcp-memory/memorix.json")).unwrap();
        let entry = &memorix.servers["memorix"];
        assert_eq!(entry.command.as_deref(), Some("memorix"));
        assert_eq!(entry.args, vec!["serve".to_string()]);
        let (engram, _) = McpConfig::parse(include_str!("../../examples/mcp-memory/engram.json")).unwrap();
        assert_eq!(engram.servers["engram"].args, vec!["mcp".to_string()]);
        let (reference, _) = McpConfig::parse(include_str!("../../examples/mcp-memory/mcp-reference-memory.json")).unwrap();
        assert_eq!(reference.servers["reference_memory"].command.as_deref(), Some("mcp-server-memory"));
        assert!(reference.servers["reference_memory"].env.contains_key("MEMORY_FILE_PATH"));
    }
}
