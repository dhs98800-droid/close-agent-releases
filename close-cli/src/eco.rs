//! v3.2 ecosystem CLI commands: local MCP manager, local plugin market, Office tools,
//! compatible hooks, webhooks, IM and the sub-agent provider catalog.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use serde_json::{json, Value};

use close_mcp::config::{McpConfig, ServerEntry};
use close_mcp::manager::McpManager;

pub fn mcp_add(args: McpAddArgs) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    let header_map = close_mcp::manager::parse_pairs(&args.header)?;
    let env_map = close_mcp::manager::parse_pairs(&args.env)?;
    let mut value = json!({});
    if let Some(cmd) = args.command.clone().filter(|s| !s.trim().is_empty()) {
        value["command"] = json!(cmd);
        value["args"] = json!(args.arg);
        if !env_map.is_empty() {
            value["env"] = json!(env_map);
        }
        if let Some(cwd) = args.cwd.clone().filter(|s| !s.trim().is_empty()) {
            value["cwd"] = json!(cwd);
        }
    }
    if let Some(url) = args.url.clone().filter(|s| !s.trim().is_empty()) {
        value["url"] = json!(url);
        if !header_map.is_empty() {
            value["headers"] = json!(header_map);
        }
        if let Some(t) = args.transport.clone() {
            value["transport"] = json!(t);
        }
    }
    if let Some(ms) = args.timeout_ms {
        value["timeout_ms"] = json!(ms);
    }
    if let Some(ms) = args.startup_timeout_ms {
        value["startup_timeout_ms"] = json!(ms);
    }
    if let Some(loading) = args.tool_loading.clone() {
        value["tool_loading"] = json!(loading);
    }
    let mut entry: ServerEntry =
        serde_json::from_value(value).context("invalid server fields")?;
    entry.enabled = true;
    // Unknown keys from serde flatten would make validation warnings; clear.
    entry.unknown.clear();
    mgr.add(&args.name, entry)?;
    println!("added MCP server '{}' -> {}", args.name, mgr.config_path().display());
    Ok(())
}

pub struct McpAddArgs {
    pub name: String,
    pub command: Option<String>,
    pub arg: Vec<String>,
    pub url: Option<String>,
    pub transport: Option<String>,
    pub header: Vec<String>,
    pub env: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub startup_timeout_ms: Option<u64>,
    pub cwd: Option<String>,
    pub tool_loading: Option<String>,
}

pub fn mcp_remove(name: &str) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    if mgr.remove(name)? {
        println!("removed MCP server '{name}'");
        Ok(())
    } else {
        anyhow::bail!("mcp server '{name}' is not configured")
    }
}

pub fn mcp_list(json_out: bool) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    let views = mgr.list(true, Some(Duration::from_secs(3)));
    if json_out {
        println!("{}", serde_json::to_string_pretty(&views)?);
        return Ok(());
    }
    if views.is_empty() {
        println!(
            "No MCP servers configured in {}",
            close_mcp::config::McpConfig::path().display()
        );
        return Ok(());
    }
    let mut failed = 0usize;
    for v in &views {
        match v.phase.as_str() {
            "connected" => println!(
                "ok    {}  ({} tools{}{}{})",
                v.name,
                v.tools.iter().filter(|t| t.enabled).count(),
                if v.tools_disabled > 0 { format!(", {} disabled", v.tools_disabled) } else { String::new() },
                if v.resources > 0 { format!(", {} resources", v.resources) } else { String::new() },
                if v.has_instructions { ", instructions" } else { "" }
            ),
            "disabled" => println!("off   {}  (disabled)", v.name),
            "waiting_authorization" => {
                let err = close_core::secret_mask::mask(&v.error.clone().unwrap_or_default());
                println!("auth  {}  ({})", v.name, err);
            }
            other => {
                failed += 1;
                let err = close_core::secret_mask::mask(&v.error.clone().unwrap_or_default());
                println!("fail  {}  [{}] {}", v.name, other, err);
            }
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} MCP server(s) failed to connect");
    }
    Ok(())
}

pub fn mcp_set_enabled(name: &str, enabled: bool) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    mgr.set_enabled(name, enabled)?;
    println!("{} MCP server '{name}'", if enabled { "enabled" } else { "disabled" });
    Ok(())
}

pub fn mcp_probe(name: &str, json_out: bool) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    let result = mgr.probe(name, None);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else if result.ok {
        println!(
            "ok    {}  ({} tools, {} resources, {} templates)",
            name,
            result.tools.len(),
            result.resources,
            result.resource_templates
        );
        if let Some(ins) = &result.instructions {
            println!("  instructions: {}", ins.lines().next().unwrap_or(""));
        }
    } else {
        println!("fail  {}  ({})", name, result.error.unwrap_or_default());
    }
    if result.ok { Ok(()) } else { anyhow::bail!("probe failed for '{name}'") }
}

pub fn mcp_tool_list(server: &str, json_out: bool) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    let views = mgr.list(true, Some(Duration::from_secs(3)));
    let view = views
        .into_iter()
        .find(|v| v.name == server)
        .ok_or_else(|| anyhow::anyhow!("mcp server '{server}' is not configured"))?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&view.tools)?);
        return Ok(());
    }
    if view.tools.is_empty() {
        println!("server '{server}' is {} and lists no tools ({})", view.phase, view.error.unwrap_or_default());
        return Ok(());
    }
    for t in &view.tools {
        println!(
            "{}  {:<32} {}",
            if t.enabled { "on " } else { "off" },
            t.registered_name,
            t.description.lines().next().unwrap_or("")
        );
    }
    Ok(())
}

pub fn mcp_tool_toggle(server: &str, tool: &str, enabled: bool) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    mgr.set_tool_enabled(server, tool, enabled)?;
    println!(
        "{} tool '{tool}' on MCP server '{server}'",
        if enabled { "enabled" } else { "disabled" }
    );
    Ok(())
}

pub fn mcp_resources(server: &str, json_out: bool) -> anyhow::Result<()> {
    let mgr = McpManager::user();
    let value = mgr.resources(server)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        let resources = value["resources"].as_array().cloned().unwrap_or_default();
        let templates = value["resourceTemplates"].as_array().cloned().unwrap_or_default();
        println!("MCP server: {server}");
        for r in &resources {
            println!(
                "resource  {:<40} {}",
                r["uri"].as_str().unwrap_or(""),
                r["name"].as_str().unwrap_or("")
            );
        }
        for t in &templates {
            println!(
                "template  {:<40} {}",
                t["uriTemplate"].as_str().unwrap_or(""),
                t["name"].as_str().unwrap_or("")
            );
        }
        if resources.is_empty() && templates.is_empty() {
            println!("(no resources)");
        }
    }
    Ok(())
}

// ------------------------------ Plugin market -------------------------------

fn market_registry() -> close_plugins::ExtensionRegistry {
    let mut reg = close_plugins::ExtensionRegistry::load();
    reg.scan_disk(&close_plugins::plugins_dir());
    reg
}

fn index_sources(reg: &close_plugins::ExtensionRegistry, explicit: Option<&str>) -> Vec<String> {
    reg.effective_indexes(explicit)
}

pub fn plugin_source(add: Option<String>, remove: Option<String>) -> anyhow::Result<()> {
    let mut reg = market_registry();
    if let Some(src) = add {
        let src = src.trim().to_string();
        if src.is_empty() {
            anyhow::bail!("source must not be empty");
        }
        // Local-only market: index sources are local index.json paths.
        if src.starts_with("http://") || src.starts_with("https://") {
            anyhow::bail!("remote market indexes are disabled; use a local index.json path");
        }
        if !std::path::Path::new(&src).exists() {
            anyhow::bail!("index source '{src}' does not exist");
        }
        reg.add_index(&src);
        reg.save()?;
        println!("added market index '{src}'");
    }
    if let Some(src) = remove {
        let before = reg.indexes.len();
        reg.indexes.retain(|x| x != src.trim());
        if reg.indexes.len() == before {
            anyhow::bail!("index source '{src}' is not configured");
        }
        reg.save()?;
        println!("removed market index '{src}'");
    }
    if reg.indexes.is_empty() {
        println!("no market index configured");
    } else {
        for s in &reg.indexes {
            println!("{s}");
        }
    }
    Ok(())
}

pub struct PluginSearchArgs {
    pub query: String,
    pub index: Option<String>,
    pub locale: String,
    pub category: Option<String>,
    pub label: Vec<String>,
    pub sort: String,
    pub offset: usize,
    pub limit: usize,
    pub json: bool,
}

pub fn plugin_search(args: PluginSearchArgs) -> anyhow::Result<()> {
    let reg = market_registry();
    let sources = index_sources(&reg, args.index.as_deref());
    let source_count = sources.len();
    if sources.is_empty() {
        anyhow::bail!("no market index configured; pass --index <path-or-url> or run: close plugin source --add <path-or-url>");
    }
    let sort = match args.sort.as_str() {
        "index" => close_plugins::MarketSort::Index,
        "relevance" => close_plugins::MarketSort::Relevance,
        "published" | "newest" => close_plugins::MarketSort::Published { descending: true },
        "oldest" => close_plugins::MarketSort::Published { descending: false },
        other => {
            if let Some(id) = other.strip_prefix("key:") {
                close_plugins::MarketSort::Key { id: id.to_string(), descending: false }
            } else if let Some(id) = other.strip_prefix("-key:") {
                close_plugins::MarketSort::Key { id: id.to_string(), descending: true }
            } else {
                anyhow::bail!("unknown sort '{other}' (index | relevance | published | key:<id>)");
            }
        }
    };
    let mut all: Vec<Value> = Vec::new();
    let mut total = 0usize;
    for src in sources {
        let loaded = close_plugins::load_index(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
        let query = close_plugins::MarketQuery {
            text: if args.query.trim().is_empty() { None } else { Some(args.query.clone()) },
            category: args.category.clone(),
            labels: args.label.clone(),
            sort: sort.clone(),
            offset: 0,
            limit: 100,
        };
        let result = close_plugins::search(&loaded, &query, &reg, close_core::CORE_VERSION, &args.locale)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        total += result.total;
        for entry in &result.entries {
            all.push(serde_json::to_value(entry)?);
        }
    }
    let offset = args.offset.min(all.len());
    let end = (offset + args.limit).min(all.len());
    let page: Vec<Value> = all[offset..end].to_vec();
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "total": total,
                "offset": offset,
                "nextOffset": if end < all.len() { Some(end) } else { None },
                "entries": page,
            }))?
        );
        return Ok(());
    }
    if page.is_empty() {
        println!("no matching plugins ({} source(s))", source_count);
        return Ok(());
    }
    for e in &page {
        let name = e["name"].as_str().unwrap_or("");
        let title = e["title"].as_str().unwrap_or("");
        let def = e["default_version"].as_str().unwrap_or("-");
        let status = e["installation_status"].as_str().unwrap_or("");
        let installed = e["installed_version"].as_str().map(|v| format!(" v{v}")).unwrap_or_default();
        let desc = e["description"].as_str().unwrap_or("");
        println!(
            "{:<24} {:<16} default {:<8} [{}{}] {}",
            name, title, def, status, installed, desc
        );
    }
    println!("showing {}-{} of {}", offset + 1, end, all.len());
    Ok(())
}

pub fn plugin_detail_cmd(name: &str, index: Option<&str>, json_out: bool) -> anyhow::Result<()> {
    let reg = market_registry();
    let sources = index_sources(&reg, index);
    for src in sources {
        let loaded = close_plugins::load_index(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
        if let Some(plugin) = close_plugins::market::find_plugin(&loaded, name) {
            if json_out {
                println!("{}", serde_json::to_string_pretty(plugin)?);
            } else {
                println!("{} - {}", plugin.name, plugin.title.pick("en"));
                if let Some(d) = &plugin.description {
                    println!("{}", d.pick("en"));
                }
                if let Some(a) = &plugin.author {
                    println!("author: {a}");
                }
                for v in &plugin.versions {
                    let src_desc = match &v.source {
                        close_plugins::market::MarketSource::Local { path } => format!("local:{path}"),
                    };
                    println!(
                        "  {}  kind={}  {}  {}",
                        v.version,
                        v.kind,
                        if v.yanked { "YANKED" } else { "active" },
                        src_desc
                    );
                    if let Some(c) = &v.changelog {
                        println!("    {c}");
                    }
                }
            }
            return Ok(());
        }
    }
    anyhow::bail!("no configured index lists plugin '{name}'")
}

pub struct PluginInstallArgs {
    pub path_or_name: String,
    pub index: Option<String>,
    pub version: Option<String>,
    pub allow_unsigned_local: bool,
}

pub fn plugin_install(args: PluginInstallArgs) -> anyhow::Result<()> {
    let path = PathBuf::from(&args.path_or_name);
    // Backwards-compatible path installs when no market name/version is requested.
    if args.index.is_none() && args.version.is_none() && path.exists() {
        if path.is_dir() {
            return crate::plugin_install_dir(&args.path_or_name);
        }
        if path.extension().and_then(|e| e.to_str()) == Some("wasm") {
            return crate::plugin_add(&args.path_or_name);
        }
    }
    let mut reg = market_registry();
    let sources = index_sources(&reg, args.index.as_deref());
    if sources.is_empty() {
        anyhow::bail!("no market index configured; pass --index <path-or-url> or a local plugin directory/wasm path");
    }
    let (name, version_from_spec) = match args.path_or_name.split_once('@') {
        Some((n, v)) if !n.is_empty() && !v.is_empty() => (n.to_string(), Some(v.to_string())),
        _ => (args.path_or_name.clone(), None),
    };
    let want_version = args.version.clone().or(version_from_spec);
    let mut last_err = None;
    for src in sources {
        let loaded = match close_plugins::load_index(&src) {
            Ok(l) => l,
            Err(e) => {
                last_err = Some(anyhow::anyhow!("{e}"));
                continue;
            }
        };
        let Some(plugin) = close_plugins::market::find_plugin(&loaded, &name) else { continue };
        let version = close_plugins::market::resolve_version(plugin, want_version.as_deref(), close_core::CORE_VERSION)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let opts = close_plugins::InstallOptions {
            plugins_dir: close_plugins::plugins_dir(),
            trusted_keys: close_plugins::market::load_trusted_keys_for_install(),
            allow_unsigned_local: args.allow_unsigned_local,
            runtime_version: close_core::CORE_VERSION.to_string(),
        };
        let outcome = close_plugins::market::install(&loaded, plugin, version, &opts, &mut reg)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        reg.save()?;
        println!(
            "installed {} {} (id {}, kind {}, signature_verified={}){}",
            outcome.record.market_name.as_deref().unwrap_or(&name),
            outcome.record.version,
            outcome.record.id,
            outcome.record.kind,
            outcome.record.signature_verified,
            outcome
                .upgraded_from
                .map(|v| format!(" [upgraded from {v}]"))
                .unwrap_or_default()
        );
        return Ok(());
    }
    if let Some(e) = last_err {
        return Err(e);
    }
    anyhow::bail!("no configured index lists plugin '{name}'")
}

pub fn plugin_update(
    name: Option<&str>,
    index: Option<&str>,
    allow_unsigned_local: bool,
) -> anyhow::Result<()> {
    let mut reg = market_registry();
    let sources = index_sources(&reg, index);
    if sources.is_empty() {
        anyhow::bail!("no market index configured; pass --index <path-or-url>");
    }
    let loaded_list: Vec<close_plugins::market::LoadedIndex> = sources
        .iter()
        .filter_map(|s| close_plugins::load_index(s).ok())
        .collect();
    if loaded_list.is_empty() {
        anyhow::bail!("could not load any market index");
    }
    let opts = close_plugins::InstallOptions {
        plugins_dir: close_plugins::plugins_dir(),
        trusted_keys: close_plugins::market::load_trusted_keys_for_install(),
        allow_unsigned_local,
        runtime_version: close_core::CORE_VERSION.to_string(),
    };
    let targets: Vec<String> = match name {
        Some(n) => vec![n.to_string()],
        None => reg
            .list()
            .into_iter()
            .filter_map(|r| r.market_name.or(Some(r.name)).or(Some(r.id)))
            .collect(),
    };
    let mut upgraded = 0usize;
    let mut skipped = 0usize;
    for target in targets {
        let mut done = false;
        for loaded in &loaded_list {
            if close_plugins::market::find_plugin(loaded, &target).is_none() {
                continue;
            }
            match close_plugins::market::upgrade(loaded, &target, &opts, &mut reg) {
                Ok(outcome) => {
                    upgraded += 1;
                    println!("upgraded {target} -> {}", outcome.record.version);
                    done = true;
                    break;
                }
                Err(e) if e.code == "up-to-date" => {
                    skipped += 1;
                    println!("{target}: {}", e.message);
                    done = true;
                    break;
                }
                Err(e) if e.code == "not-installed" => {
                    continue;
                }
                Err(e) => return Err(anyhow::anyhow!("{e}")),
            }
        }
        if !done && name.is_some() {
            anyhow::bail!("plugin '{target}' is not installed or not listed by the index");
        }
    }
    reg.save()?;
    println!("{upgraded} upgraded, {skipped} already current");
    Ok(())
}

pub fn plugin_set_enabled(id: &str, enabled: bool) -> anyhow::Result<()> {
    let mut reg = market_registry();
    reg.set_enabled(id, enabled)?;
    reg.save()?;
    println!("{} extension '{id}'", if enabled { "enabled" } else { "disabled" });
    Ok(())
}

pub fn plugin_list_json() -> anyhow::Result<()> {
    let reg = market_registry();
    println!("{}", serde_json::to_string_pretty(&reg.list())?);
    Ok(())
}

// -------------------------------- Office ------------------------------------

pub fn office_convert(input: &str, format: &str, output: Option<&str>) -> anyhow::Result<()> {
    let path = PathBuf::from(input);
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {input}"))?;
    let (out, info) = close_core::office::convert_bytes(input, &bytes, format)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let out_path = match output.filter(|s| !s.trim().is_empty()) {
        Some(o) => PathBuf::from(o),
        None => {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
            path.with_file_name(format!("{stem}-converted.{}", info.format))
        }
    };
    close_core::office::save_converted(&path, &out_path, &out).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "converted {} -> {} ({} bytes, format {})",
        input,
        out_path.display(),
        info.bytes,
        info.format
    );
    Ok(())
}

pub struct OfficeRenderArgs {
    pub input: String,
    pub pages: Vec<usize>,
    pub sheet: Option<String>,
    pub range: Option<String>,
    pub dpi: Option<u32>,
    pub renderer: Option<String>,
    pub json: bool,
}

pub fn office_render(args: OfficeRenderArgs) -> anyhow::Result<()> {
    let bytes = std::fs::read(&args.input).with_context(|| format!("cannot read {}", args.input))?;
    let render_args = close_core::office::RenderArgs {
        input: args.input.clone(),
        pages: if args.pages.is_empty() { None } else { Some(args.pages.clone()) },
        sheet: args.sheet.clone(),
        range: args.range.clone(),
        dpi: args.dpi,
        renderer: args.renderer.clone(),
    };
    let result = close_core::office::render_document(&args.input, &bytes, &render_args)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!(
            "renderer {} - {} page(s)",
            result.renderer, result.page_count
        );
        for p in &result.pages {
            println!(
                "--- {} ---",
                p.page
                    .map(|n| format!("page {n}"))
                    .or_else(|| p.sheet.clone().map(|s| format!("sheet {s}")))
                    .unwrap_or_default()
            );
            println!("{}", p.text);
        }
    }
    Ok(())
}

pub fn office_recalculate(input: &str, format: &str, output: Option<&str>) -> anyhow::Result<()> {
    let path = PathBuf::from(input);
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {input}"))?;
    let (out, info) = close_core::office::recalculate_bytes(input, &bytes, format)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let out_path = match output.filter(|s| !s.trim().is_empty()) {
        Some(o) => PathBuf::from(o),
        None => path.with_file_name(format!(
            "{}-recalculated.{}",
            path.file_stem().and_then(|s| s.to_str()).unwrap_or("workbook"),
            info.format
        )),
    };
    close_core::office::save_converted(&path, &out_path, &out).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "recalculated {} -> {} ({} bytes, format {})",
        input,
        out_path.display(),
        info.bytes,
        info.format
    );
    Ok(())
}

// ------------------------------ Hooks / Webhooks / IM -----------------------

pub fn hooks_list(workspace: &str) -> anyhow::Result<()> {
    let ws = PathBuf::from(workspace);
    let engine = close_core::hooks::HookEngine::load(&ws);
    println!(
        "native hooks: {}  compatible hooks: {}",
        engine.len() - engine.compat_hooks().len(),
        engine.compat_hooks().len()
    );
    for h in engine.compat_hooks() {
        println!("  {}", close_core::hooks_compat::describe(h));
    }
    Ok(())
}

pub fn webhook_list() -> anyhow::Result<()> {
    let cfg = close_core::integrations::WebhookConfig::load();
    if cfg.webhooks.is_empty() {
        println!("no webhooks configured in {}", close_core::integrations::WebhookConfig::path().display());
        return Ok(());
    }
    for w in &cfg.webhooks {
        println!(
            "{}  {}  events=[{}] enabled={} signed={}",
            w.id,
            w.url,
            w.events.join(","),
            w.enabled,
            w.secret.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
        );
    }
    Ok(())
}

pub fn webhook_test(id: Option<&str>, event: &str, message: &str) -> anyhow::Result<()> {
    let cfg = close_core::integrations::WebhookConfig::load();
    let endpoints: Vec<_> = cfg
        .webhooks
        .into_iter()
        .filter(|w| id.map(|want| w.id == want).unwrap_or(true))
        .collect();
    if endpoints.is_empty() {
        anyhow::bail!("no matching webhook endpoint configured");
    }
    let dispatcher = close_core::integrations::WebhookDispatcher::new(endpoints);
    let reports = dispatcher.emit(event, &json!({ "message": message }));
    let mut failed = 0usize;
    for r in &reports {
        println!(
            "{}  {}  event={} status={:?} attempts={} {}",
            if r.ok { "ok  " } else { "fail" },
            r.endpoint_id,
            r.event,
            r.status,
            r.attempts,
            r.error.clone().unwrap_or_default()
        );
        if !r.ok {
            failed += 1;
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} webhook delivery(ies) failed");
    }
    Ok(())
}

pub fn im_list() -> anyhow::Result<()> {
    let cfg = close_core::integrations::ImConfig::load();
    if cfg.channels.is_empty() {
        println!("no IM channels configured in {}", close_core::integrations::ImConfig::path().display());
        return Ok(());
    }
    for c in &cfg.channels {
        println!(
            "{}  platform={} enabled={} endpoint={} allow_users={} allow_chats={} writable={}",
            c.id,
            c.platform.as_str(),
            c.enabled,
            c.endpoint.as_deref().unwrap_or("-"),
            c.allow_users.len(),
            c.allow_chats.len(),
            c.writable
        );
    }
    Ok(())
}

pub fn im_send(channel: &str, text: &str) -> anyhow::Result<()> {
    let cfg = close_core::integrations::ImConfig::load();
    let ch = cfg
        .channel(channel)
        .ok_or_else(|| anyhow::anyhow!("IM channel '{channel}' is not configured"))?;
    let report = close_core::integrations::send_im(ch, text);
    if report.ok {
        println!("sent via {} (status {:?})", channel, report.status);
        Ok(())
    } else {
        anyhow::bail!("send failed via {channel}: {}", report.error.unwrap_or_default())
    }
}

pub fn subagents(json_out: bool) -> anyhow::Result<()> {
    let catalog = close_core::external_agent::catalog();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&catalog)?);
        return Ok(());
    }
    for p in &catalog {
        println!(
            "{:<12} {:<11} inherits_parent={:<5} continuable={:<5} {}",
            p.name, p.kind, p.inherits_parent_context, p.continuable, p.description
        );
    }
    Ok(())
}
