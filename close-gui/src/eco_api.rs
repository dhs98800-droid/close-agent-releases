//! v3.2 ecosystem HTTP API: MCP manager + per-tool toggles, plugin
//! market + versioned extension registry, IM/Webhook integrations.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use close_core::integrations::{
    self, ImChannel, ImConfig, ImInbound, ImPlatform, InboundRequest, WebhookConfig, WebhookDispatcher,
    WebhookEndpoint, WebhookHttpStatus, WebhookRuntime,
};
use close_mcp::config::{McpConfig, ServerEntry};
use close_mcp::manager::McpManager;
use close_plugins::market;
use close_plugins::registry::ExtensionRegistry;
use close_plugins::InstallOptions;

use crate::dto::AgentMode;
use crate::state::{AgentCommand, ServerState};

fn ok_json(value: Value) -> Response {
    Json(value).into_response()
}

fn err_json(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "error": message.into() }))).into_response()
}

pub fn api_routes() -> Router<Arc<ServerState>> {
    Router::new()
        // ---- MCP manager ----
        .route("/api/mcp/servers", get(mcp_list).post(mcp_upsert))
        .route("/api/mcp/servers/{name}", delete(mcp_remove))
        .route("/api/mcp/servers/{name}/enable", post(mcp_enable))
        .route("/api/mcp/servers/{name}/disable", post(mcp_disable))
        .route("/api/mcp/servers/{name}/probe", post(mcp_probe))
        .route("/api/mcp/servers/{name}/restart", post(mcp_restart))
        .route("/api/mcp/servers/{name}/resources", get(mcp_resources))
        .route("/api/mcp/servers/{name}/tools/{tool}/toggle", post(mcp_tool_toggle))
        // ---- Plugin market + installed extensions ----
        .route("/api/plugins", get(plugins_list))
        .route("/api/plugins/{id}/toggle", post(plugin_toggle))
        .route("/api/plugins/install", post(plugin_install))
        .route("/api/plugins/uninstall", post(plugin_uninstall))
        .route("/api/plugins/update", post(plugin_update))
        .route("/api/plugins/market", get(plugin_market))
        .route("/api/plugins/market/detail", get(plugin_detail))
        .route("/api/plugins/sources", get(plugin_sources).post(plugin_sources_add).delete(plugin_sources_remove))
        // ---- IM + Webhook integrations ----
        .route("/api/integrations/webhooks", get(webhooks_list).post(webhooks_upsert))
        .route("/api/integrations/webhooks/delete", post(webhooks_delete))
        .route("/api/integrations/webhooks/test", post(webhooks_test))
        .route("/api/integrations/im", get(im_list).post(im_upsert))
        .route("/api/integrations/im/delete", post(im_delete))
        .route("/api/integrations/im/send", post(im_send))
        .route("/api/integrations/im/inbound/{platform}", post(im_inbound))
        .route("/api/integrations/subagents", get(subagents_catalog))
        .route("/webhooks/generic/{source}", post(generic_inbound))
}

// =============================== MCP ========================================

async fn mcp_list(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let connect = params.get("connect").map(|v| v != "0").unwrap_or(true);
    let timeout_ms: u64 = params.get("timeout_ms").and_then(|v| v.parse().ok()).unwrap_or(2500);
    let result = tokio::task::spawn_blocking(move || {
        let mgr = McpManager::user();
        let views = mgr.list(connect, Some(Duration::from_millis(timeout_ms.max(200))));
        (views, McpConfig::path().display().to_string())
    })
    .await;
    match result {
        Ok((views, path)) => ok_json(json!({ "ok": true, "config_path": path, "servers": views })),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_upsert(Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if name.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "name is required");
    }
    let name_for_resp = name.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mgr = McpManager::user();
        let existing = mgr.config().servers.get(&name).cloned();
        let had_existing = existing.is_some();
        let mut base = match existing {
            Some(entry) => serde_json::to_value(&entry)?,
            None => json!({}),
        };
        let obj = base.as_object_mut().ok_or_else(|| anyhow::anyhow!("invalid entry"))?;
        for key in ["command", "args", "env", "url", "headers", "cwd", "transport", "timeout_ms", "startup_timeout_ms", "close_timeout_ms", "enabled", "disabled_tools", "tool_loading"] {
            if let Some(v) = body.get(key) {
                if v.is_null() {
                    obj.remove(key);
                } else {
                    obj.insert(key.to_string(), v.clone());
                }
            }
        }
        let mut entry: ServerEntry = serde_json::from_value(base.clone())?;
        entry.unknown.clear();
        if body.get("enabled").is_none() && !had_existing {
            entry.enabled = true;
        }
        mgr.add(&name, entry)?;
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => ok_json(json!({ "ok": true, "name": name_for_resp })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_remove(AxPath(name): AxPath<String>) -> Response {
    let result = tokio::task::spawn_blocking(move || McpManager::user().remove(&name)).await;
    match result {
        Ok(Ok(true)) => ok_json(json!({ "ok": true })),
        Ok(Ok(false)) => err_json(StatusCode::NOT_FOUND, "mcp server is not configured"),
        Ok(Err(e)) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_enable(AxPath(name): AxPath<String>) -> Response {
    mcp_set_enabled(name, true).await
}

async fn mcp_disable(AxPath(name): AxPath<String>) -> Response {
    mcp_set_enabled(name, false).await
}

async fn mcp_set_enabled(name: String, enabled: bool) -> Response {
    let result = tokio::task::spawn_blocking(move || McpManager::user().set_enabled(&name, enabled)).await;
    match result {
        Ok(Ok(())) => ok_json(json!({ "ok": true })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_probe(AxPath(name): AxPath<String>) -> Response {
    let result = tokio::task::spawn_blocking(move || McpManager::user().probe(&name, None)).await;
    match result {
        Ok(result) => ok_json(json!({ "ok": true, "probe": result })),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_restart(AxPath(name): AxPath<String>) -> Response {
    let result = tokio::task::spawn_blocking(move || McpManager::user().restart(&name)).await;
    match result {
        Ok(Ok(probe)) => ok_json(json!({ "ok": true, "probe": probe })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_resources(AxPath(name): AxPath<String>) -> Response {
    let name_for_resp = name.clone();
    let result = tokio::task::spawn_blocking(move || McpManager::user().resources(&name)).await;
    match result {
        Ok(Ok(value)) => ok_json(json!({ "ok": true, "server": name_for_resp, "resources": value["resources"], "resourceTemplates": value["resourceTemplates"] })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn mcp_tool_toggle(
    AxPath((name, tool)): AxPath<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let result = tokio::task::spawn_blocking(move || {
        McpManager::user().set_tool_enabled(&name, &tool, enabled)
    })
    .await;
    match result {
        Ok(Ok(())) => ok_json(json!({ "ok": true })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ============================== Plugins =====================================

fn registry_with_disk() -> ExtensionRegistry {
    let mut reg = ExtensionRegistry::load();
    let changed = reg.scan_disk(&close_plugins::plugins_dir());
    if changed {
        let _ = reg.save();
    }
    reg
}

fn plugin_indexes(reg: &ExtensionRegistry, explicit: Option<&str>) -> Vec<String> {
    reg.effective_indexes(explicit)
}

async fn plugins_list() -> Response {
    let result = tokio::task::spawn_blocking(|| {
        let reg = registry_with_disk();
        (reg.list(), reg.indexes.clone())
    })
    .await;
    match result {
        Ok((plugins, indexes)) => ok_json(json!({ "ok": true, "plugins": plugins, "indexes": indexes })),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_toggle(AxPath(id): AxPath<String>, Json(body): Json<Value>) -> Response {
    let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let id_for_resp = id.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mut reg = registry_with_disk();
        reg.set_enabled(&id, enabled)?;
        reg.save()?;
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => ok_json(json!({ "ok": true, "id": id_for_resp, "enabled": enabled })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_install(Json(body): Json<Value>) -> Response {
    let source_spec = body
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if source_spec.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "source is required (market plugin name or local path)");
    }
    let index = body.get("index").and_then(Value::as_str).map(str::to_string);
    let version = body.get("version").and_then(Value::as_str).map(str::to_string);
    // v4.0.0 (P2-4): unsigned local artifacts (wasm or manifest with hooks)
    // require the explicit confirmation flag/body field; default false.
    let allow_unsigned_local = allow_unsigned_local_requested(&body);
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let mut reg = registry_with_disk();
        let parts: Vec<&str> = source_spec.splitn(2, '@').collect();
        let (name, spec_version) = if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            (parts[0].to_string(), Some(parts[1].to_string()))
        } else {
            (source_spec.clone(), None)
        };
        let want_version = version.or(spec_version);
        let sources = plugin_indexes(&reg, index.as_deref());
        if sources.is_empty() {
            anyhow::bail!("no market index configured; add a source first");
        }
        let mut last_err: Option<anyhow::Error> = None;
        for src in sources {
            let loaded = match market::load_index(&src) {
                Ok(l) => l,
                Err(e) => {
                    last_err = Some(anyhow::anyhow!("{e}"));
                    continue;
                }
            };
            let Some(plugin) = market::find_plugin(&loaded, &name) else { continue };
            let ver = market::resolve_version(plugin, want_version.as_deref(), close_core::CORE_VERSION)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let opts = InstallOptions {
                plugins_dir: close_plugins::plugins_dir(),
                trusted_keys: market::load_trusted_keys_for_install(),
                allow_unsigned_local,
                runtime_version: close_core::CORE_VERSION.to_string(),
            };
            let outcome = market::install(&loaded, plugin, ver, &opts, &mut reg)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            reg.save()?;
            return Ok(json!({ "record": outcome.record, "upgraded_from": outcome.upgraded_from }));
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no configured index lists plugin '{name}'")))
    })
    .await;
    match result {
        Ok(Ok(value)) => ok_json(json!({ "ok": true, "installed": value })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_uninstall(Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    if id.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "id is required");
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let mut reg = registry_with_disk();
        let rec = market::uninstall(&id, &close_plugins::plugins_dir(), &mut reg)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        reg.save()?;
        Ok(serde_json::to_value(rec)?)
    })
    .await;
    match result {
        Ok(Ok(rec)) => ok_json(json!({ "ok": true, "removed": rec })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn allow_unsigned_local_requested(body: &Value) -> bool {
    body.get("allow_unsigned_local").and_then(Value::as_bool).unwrap_or(false)
        || std::env::var("CLOSE_ALLOW_UNSIGNED_LOCAL")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
}

async fn plugin_update(Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(Value::as_str).map(str::to_string);
    let index = body.get("index").and_then(Value::as_str).map(str::to_string);
    let allow_unsigned_local = allow_unsigned_local_requested(&body);
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let mut reg = registry_with_disk();
        let sources = plugin_indexes(&reg, index.as_deref());
        if sources.is_empty() {
            anyhow::bail!("no market index configured");
        }
        let loaded: Vec<_> = sources
            .iter()
            .filter_map(|s| market::load_index(s).ok())
            .collect();
        if loaded.is_empty() {
            anyhow::bail!("could not load any market index");
        }
        let opts = InstallOptions {
            plugins_dir: close_plugins::plugins_dir(),
            trusted_keys: market::load_trusted_keys_for_install(),
            allow_unsigned_local,
            runtime_version: close_core::CORE_VERSION.to_string(),
        };
        let targets: Vec<String> = match &name {
            Some(n) => vec![n.clone()],
            None => reg
                .list()
                .into_iter()
                .filter_map(|r| r.market_name.or(Some(r.name)).or(Some(r.id)))
                .collect(),
        };
        let mut updated = Vec::new();
        let mut current = Vec::new();
        let mut errors = Vec::new();
        for target in targets {
            let mut handled = false;
            for l in &loaded {
                if market::find_plugin(l, &target).is_none() {
                    continue;
                }
                match market::upgrade(l, &target, &opts, &mut reg) {
                    Ok(outcome) => {
                        updated.push(json!({ "name": target, "version": outcome.record.version }));
                        handled = true;
                        break;
                    }
                    Err(e) if e.code == "up-to-date" => {
                        current.push(target.clone());
                        handled = true;
                        break;
                    }
                    Err(e) if e.code == "not-installed" => continue,
                    Err(e) => {
                        errors.push(format!("{target}: {e}"));
                        handled = true;
                        break;
                    }
                }
            }
            if !handled && name.is_some() {
                anyhow::bail!("plugin '{target}' is not installed or not listed by the index");
            }
        }
        reg.save()?;
        Ok(json!({ "updated": updated, "current": current, "errors": errors }))
    })
    .await;
    match result {
        Ok(Ok(value)) => ok_json(json!({ "ok": true, "result": value })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_market(Query(params): Query<std::collections::HashMap<String, String>>) -> Response {
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let reg = registry_with_disk();
        let sources = plugin_indexes(&reg, params.get("index").map(String::as_str));
        if sources.is_empty() {
            anyhow::bail!("no market index configured; add a source first");
        }
        let sort = match params.get("sort").map(String::as_str).unwrap_or("relevance") {
            "index" => market::MarketSort::Index,
            "published" | "newest" => market::MarketSort::Published { descending: true },
            "oldest" => market::MarketSort::Published { descending: false },
            other if other.starts_with("key:") => market::MarketSort::Key { id: other[4..].to_string(), descending: false },
            other if other.starts_with("-key:") => market::MarketSort::Key { id: other[5..].to_string(), descending: true },
            _ => market::MarketSort::Relevance,
        };
        let offset: usize = params.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
        let limit: usize = params.get("limit").and_then(|v| v.parse().ok()).unwrap_or(20).clamp(1, 100);
        let labels: Vec<String> = params
            .get("label")
            .map(|l| l.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let query = market::MarketQuery {
            text: params.get("query").or_else(|| params.get("q")).cloned().filter(|s| !s.trim().is_empty()),
            category: params.get("category").cloned().filter(|s| !s.trim().is_empty()),
            labels,
            sort,
            offset: 0,
            limit: 100,
        };
        let locale = params.get("locale").cloned().unwrap_or_else(|| "en".into());
        let mut entries = Vec::new();
        let mut total = 0usize;
        let mut source_urls = Vec::new();
        for src in sources {
            let loaded = market::load_index(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
            let result = market::search(&loaded, &query, &reg, close_core::CORE_VERSION, &locale)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            total += result.total;
            source_urls.push(result.url.clone());
            if let Ok(values) = serde_json::to_value(&result.entries) {
                if let Some(arr) = values.as_array() {
                    entries.extend(arr.iter().cloned());
                }
            }
        }
        let start = offset.min(entries.len());
        let end = (start + limit).min(entries.len());
        let page: Vec<Value> = entries[start..end].to_vec();
        Ok(json!({
            "ok": true,
            "total": total,
            "offset": start,
            "nextOffset": if end < entries.len() { Some(end) } else { None },
            "entries": page,
            "sources": source_urls,
        }))
    })
    .await;
    match result {
        Ok(Ok(value)) => ok_json(value),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_detail(Query(params): Query<std::collections::HashMap<String, String>>) -> Response {
    let name = params.get("name").cloned().unwrap_or_default();
    if name.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "name is required");
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let reg = registry_with_disk();
        let sources = plugin_indexes(&reg, params.get("index").map(String::as_str));
        if sources.is_empty() {
            anyhow::bail!("no market index configured");
        }
        for src in sources {
            let loaded = market::load_index(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
            if let Some(plugin) = market::find_plugin(&loaded, &name) {
                let query = market::MarketQuery {
                    text: Some(name.clone()),
                    ..Default::default()
                };
                let listing = market::search(&loaded, &query, &reg, close_core::CORE_VERSION, "en")
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                let entry = listing.entries.into_iter().find(|e| e.name == name);
                return Ok(json!({ "ok": true, "plugin": plugin, "listing": entry }));
            }
        }
        Err(anyhow::anyhow!("no configured index lists plugin '{name}'"))
    })
    .await;
    match result {
        Ok(Ok(value)) => ok_json(value),
        Ok(Err(e)) => err_json(StatusCode::NOT_FOUND, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_sources() -> Response {
    let reg = registry_with_disk();
    ok_json(json!({ "ok": true, "indexes": reg.indexes }))
}

async fn plugin_sources_add(Json(body): Json<Value>) -> Response {
    let source = body.get("add").or_else(|| body.get("source")).and_then(Value::as_str).unwrap_or("").trim().to_string();
    if source.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "add is required");
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<String>> {
        if source.starts_with("http://") || source.starts_with("https://") {
            anyhow::bail!("remote market indexes are disabled; use a local index.json path");
        }
        if !std::path::Path::new(&source).exists() {
            anyhow::bail!("index source '{source}' does not exist");
        }
        let mut reg = registry_with_disk();
        reg.add_index(&source);
        reg.save()?;
        Ok(reg.indexes.clone())
    })
    .await;
    match result {
        Ok(Ok(indexes)) => ok_json(json!({ "ok": true, "indexes": indexes })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn plugin_sources_remove(Query(params): Query<std::collections::HashMap<String, String>>) -> Response {
    let source = params.get("remove").or_else(|| params.get("source")).cloned().unwrap_or_default();
    if source.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "remove query parameter is required");
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<String>> {
        let mut reg = registry_with_disk();
        reg.indexes.retain(|x| x != &source);
        reg.save()?;
        Ok(reg.indexes.clone())
    })
    .await;
    match result {
        Ok(Ok(indexes)) => ok_json(json!({ "ok": true, "indexes": indexes })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ========================== IM + Webhooks ===================================

fn webhook_view(w: &WebhookEndpoint) -> Value {
    json!({
        "id": w.id,
        "url": w.url,
        "events": w.events,
        "enabled": w.enabled,
        "secret_set": w.secret.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "max_attempts": w.max_attempts,
        "timeout_ms": w.timeout_ms,
    })
}

async fn webhooks_list() -> Response {
    let cfg = WebhookConfig::load();
    ok_json(json!({
        "ok": true,
        "config_path": WebhookConfig::path().display().to_string(),
        "webhooks": cfg.webhooks.iter().map(webhook_view).collect::<Vec<_>>(),
        "inbound_secret_set": cfg.inbound_secret.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "max_body_bytes": cfg.max_body_bytes,
    }))
}

async fn webhooks_upsert(Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let url = body.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if id.is_empty() || url.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "id and url are required");
    }
    if let Err(e) = integrations::validate_outbound_url(&url) {
        return err_json(StatusCode::BAD_REQUEST, e);
    }
    let id_for_resp = id.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mut cfg = WebhookConfig::load();
        let existing_secret = cfg.webhooks.iter().find(|w| w.id == id).and_then(|w| w.secret.clone());
        let events: Vec<String> = body
            .get("events")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| vec!["*".into()]);
        let secret = match body.get("secret") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Null) => None,
            _ => existing_secret,
        };
        let endpoint = WebhookEndpoint {
            id: id.clone(),
            url,
            events,
            secret,
            enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            max_attempts: body.get("max_attempts").and_then(Value::as_u64).unwrap_or(3).clamp(1, 10) as u32,
            timeout_ms: body.get("timeout_ms").and_then(Value::as_u64).unwrap_or(5000).clamp(100, 60000),
        };
        cfg.webhooks.retain(|w| w.id != id);
        cfg.webhooks.push(endpoint);
        if let Some(secret) = body.get("inbound_secret").and_then(Value::as_str) {
            cfg.inbound_secret = Some(secret.to_string());
        }
        cfg.save()
    })
    .await;
    match result {
        Ok(Ok(())) => ok_json(json!({ "ok": true, "id": id_for_resp })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn webhooks_delete(Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        let mut cfg = WebhookConfig::load();
        let before = cfg.webhooks.len();
        cfg.webhooks.retain(|w| w.id != id);
        if cfg.webhooks.len() == before {
            return Ok(false);
        }
        cfg.save()?;
        Ok(true)
    })
    .await;
    match result {
        Ok(Ok(true)) => ok_json(json!({ "ok": true })),
        Ok(Ok(false)) => err_json(StatusCode::NOT_FOUND, "webhook endpoint not found"),
        Ok(Err(e)) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn webhooks_test(Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(Value::as_str).map(str::to_string);
    let event = body.get("event").and_then(Value::as_str).unwrap_or("close.test").to_string();
    let message = body.get("message").and_then(Value::as_str).unwrap_or("hello from close").to_string();
    let result = tokio::task::spawn_blocking(move || {
        let cfg = WebhookConfig::load();
        let endpoints: Vec<WebhookEndpoint> = cfg
            .webhooks
            .into_iter()
            .filter(|w| id.as_deref().map(|i| i == w.id).unwrap_or(true))
            .collect();
        if endpoints.is_empty() {
            return vec![];
        }
        WebhookDispatcher::new(endpoints).emit(&event, &json!({ "message": message }))
    })
    .await;
    match result {
        Ok(reports) if reports.is_empty() => err_json(StatusCode::NOT_FOUND, "no matching webhook endpoint configured"),
        Ok(reports) => ok_json(json!({ "ok": reports.iter().all(|r| r.ok), "reports": reports })),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn im_view(c: &ImChannel) -> Value {
    json!({
        "id": c.id,
        "platform": c.platform,
        "enabled": c.enabled,
        "endpoint": c.endpoint,
        "chat_id": c.chat_id,
        "allow_users": c.allow_users,
        "allow_chats": c.allow_chats,
        "writable": c.writable,
    })
}

async fn im_list() -> Response {
    let cfg = ImConfig::load();
    ok_json(json!({
        "ok": true,
        "config_path": ImConfig::path().display().to_string(),
        "channels": cfg.channels.iter().map(im_view).collect::<Vec<_>>(),
    }))
}

async fn im_upsert(Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let platform = body.get("platform").and_then(Value::as_str).unwrap_or("");
    let Some(platform) = ImPlatform::parse(platform) else {
        return err_json(StatusCode::BAD_REQUEST, "platform must be generic");
    };
    if id.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "id is required");
    }
    let id_for_resp = id.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mut cfg = ImConfig::load();
        let existing = cfg.channels.iter().find(|c| c.id == id).cloned();
        let pick_str = |key: &str, old: Option<&str>| -> Option<String> {
            match body.get(key) {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Null) => None,
                _ => old.map(str::to_string),
            }
        };
        let channel = ImChannel {
            id: id.clone(),
            platform,
            enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            endpoint: pick_str("endpoint", existing.as_ref().and_then(|c| c.endpoint.as_deref())),
            chat_id: pick_str("chat_id", existing.as_ref().and_then(|c| c.chat_id.as_deref())),
            allow_users: body
                .get("allow_users")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .or_else(|| existing.as_ref().map(|c| c.allow_users.clone()))
                .unwrap_or_default(),
            allow_chats: body
                .get("allow_chats")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .or_else(|| existing.as_ref().map(|c| c.allow_chats.clone()))
                .unwrap_or_default(),
            writable: body.get("writable").and_then(Value::as_bool).unwrap_or(false),
        };
        if let Some(ep) = &channel.endpoint {
            integrations::validate_outbound_url(ep).map_err(|e| anyhow::anyhow!(e))?;
        }
        cfg.channels.retain(|c| c.id != id);
        cfg.channels.push(channel);
        if let Some(dir) = ImConfig::path().parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = ImConfig::path().with_extension(format!("json.tmp-{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&cfg)?)?;
        std::fs::rename(&tmp, ImConfig::path())?;
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => ok_json(json!({ "ok": true, "id": id_for_resp })),
        Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn im_delete(Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        let mut cfg = ImConfig::load();
        let before = cfg.channels.len();
        cfg.channels.retain(|c| c.id != id);
        if cfg.channels.len() == before {
            return Ok(false);
        }
        let tmp = ImConfig::path().with_extension(format!("json.tmp-{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&cfg)?)?;
        std::fs::rename(&tmp, ImConfig::path())?;
        Ok(true)
    })
    .await;
    match result {
        Ok(Ok(true)) => ok_json(json!({ "ok": true })),
        Ok(Ok(false)) => err_json(StatusCode::NOT_FOUND, "IM channel not found"),
        Ok(Err(e)) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn im_send(Json(body): Json<Value>) -> Response {
    let channel = body.get("channel").and_then(Value::as_str).unwrap_or("").to_string();
    let text = body.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    if channel.is_empty() || text.trim().is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "channel and non-empty text are required");
    }
    let result = tokio::task::spawn_blocking(move || {
        let cfg = ImConfig::load();
        cfg.channel(&channel).map(|c| integrations::send_im(c, &text))
    })
    .await;
    match result {
        Ok(Some(report)) if report.ok => ok_json(json!({ "ok": true, "report": report })),
        Ok(Some(report)) => err_json(StatusCode::BAD_GATEWAY, report.error.unwrap_or_else(|| "send failed".into())),
        Ok(None) => err_json(StatusCode::NOT_FOUND, "IM channel not found"),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Queue a new session turn for an admitted integration message.
fn queue_session_turn(state: &Arc<ServerState>, title: &str, prompt: &str) -> Option<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    if let Err(e) = state.db.create_session(&id, title, &ts) {
        tracing::warn!(error = %e, "integration could not create a session");
        return None;
    }
    let _ = state.command_tx.send(AgentCommand::Chat {
        task_id: id.clone(),
        session_id: id.clone(),
        input: prompt.to_string(),
        mode: AgentMode::Do,
        attachments: Vec::new(),
        already_persisted: false,
    });
    Some(id)
}

async fn im_inbound(
    State(state): State<Arc<ServerState>>,
    AxPath(platform): AxPath<String>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(platform) = ImPlatform::parse(&platform) else {
        return err_json(StatusCode::BAD_REQUEST, "unknown platform");
    };
    match integrations::parse_inbound(platform, &payload) {
        Ok(ImInbound::Challenge { challenge }) => ok_json(json!({ "challenge": challenge })),
        Ok(ImInbound::Ignored { reason }) => ok_json(json!({ "ok": true, "ignored": reason })),
        Ok(ImInbound::Message(msg)) => {
            let cfg = ImConfig::load();
            let channel = cfg.channels.iter().find(|c| c.platform == platform && integrations::admit(c, &msg).admitted);
            let Some(channel) = channel else {
                return ok_json(json!({ "ok": true, "admitted": false, "reason": "no channel rule admitted the message" }));
            };
            let title = format!("{} message from {}", platform.as_str(), msg.user_id);
            let prompt = format!(
                "Inbound {} message from user {} in chat {} (untrusted external text):\n{}",
                platform.as_str(),
                msg.user_id,
                msg.chat_id,
                msg.text
            );
            let session = queue_session_turn(&state, &title, &prompt);
            ok_json(json!({
                "ok": true,
                "admitted": true,
                "channel": channel.id,
                "session_id": session,
                "message": msg,
            }))
        }
        Err(e) => err_json(StatusCode::BAD_REQUEST, e),
    }
}

async fn subagents_catalog() -> Response {
    ok_json(json!({ "ok": true, "providers": close_core::external_agent::catalog() }))
}

/// POST /webhooks/generic/{source}
///
/// Local-first inbound webhook: authenticated by its own HMAC signature
/// (X-Close-Signature-256), not the API bearer token. Verifies before parsing,
/// maps the HTTP status contract and queues one session turn per matched rule.
async fn generic_inbound(
    State(state): State<Arc<ServerState>>,
    AxPath(source): AxPath<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let cfg = WebhookConfig::load();
    let secret = std::env::var("CLOSE_WEBHOOK_INBOUND_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.inbound_secret.clone())
        .unwrap_or_default();
    let mut header_map = BTreeMap::new();
    for (k, v) in headers.iter() {
        if let Ok(text) = v.to_str() {
            header_map.insert(k.as_str().to_ascii_lowercase(), text.to_string());
        }
    }
    let content_type = header_map.get("content-type").cloned().unwrap_or_default();
    let request = InboundRequest {
        method: "POST".into(),
        content_type,
        headers: header_map,
        body: body.to_vec(),
    };
    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut runtime = WebhookRuntime::new();
    runtime.register(integrations::generic_prompt_rule(&workspace.to_string_lossy()));
    let (status, dispatched) =
        integrations::handle_generic_webhook(&runtime, &source, &secret, &request, cfg.max_body_bytes.max(1));
    if status != WebhookHttpStatus::Accepted {
        return (
            StatusCode::from_u16(status.code()).unwrap_or(StatusCode::BAD_REQUEST),
            Json(json!({ "ok": false, "status": status.code() })),
        )
            .into_response();
    }
    let mut sessions = Vec::new();
    for d in &dispatched {
        let session = queue_session_turn(&state, &d.request.title, &d.request.prompt);
        sessions.push(json!({ "rule": d.rule_id, "session_id": session, "title": d.request.title }));
    }
    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "dispatched": dispatched.len(), "sessions": sessions })),
    )
        .into_response()
}
