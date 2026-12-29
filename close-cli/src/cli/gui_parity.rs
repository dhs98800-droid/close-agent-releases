//! v4.2.0: the CLI half of every GUI settings operation that used to be reachable
//! only from the Settings panel.
//!
//! One rule: the same operation reads, validates and writes the SAME files and
//! uses the SAME core helpers as the GUI route, so a change made in the pane
//! shows up in `close ...` and vice versa. No second schema, no second store.

use super::*;

use anyhow::{bail, Result};
use close_core::config::Config;
use crate::style::{self, Color, Style};

fn st() -> Style {
    Style::detect()
}

fn parse_on_off_cli(field: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => bail!("{field} must be on | off (got `{}`)", raw.trim()),
    }
}

fn save_cfg(cfg: &Config) -> Result<std::path::PathBuf> {
    let path = Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let warnings = cfg.save_reporting(&path)?;
    for w in warnings {
        println!("warning: {w}");
    }
    Ok(path)
}

// ------------------------------------------------------------------ vendor

pub(super) fn cmd_vendor(action: VendorAction) -> Result<()> {
    match action {
        VendorAction::List { json } => {
            let cfg = Config::load_user_config().unwrap_or_default();
            if json {
                let mut v = close_core::vendors::catalog_json_with_presets(&cfg.vendors);
                v["ok"] = serde_json::json!(true);
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            let s = st();
            println!(
                "{}",
                s.head(
                    "vendor list",
                    &format!("{} custom preset(s)", cfg.vendors.len())
                )
            );
            if cfg.vendors.is_empty() {
                println!(
                    "{}",
                    s.status(
                        style::SYM_IDLE,
                        Color::Dim,
                        "no custom vendor presets (built-in catalog is always available)"
                    )
                );
                println!(
                    "{}",
                    s.note("hint: close vendor set --id acme --label 'Acme AI' --hosts api.acme.example")
                );
                return Ok(());
            }
            let rows: Vec<Vec<String>> = cfg
                .vendors
                .iter()
                .map(|p| {
                    vec![
                        p.id.clone(),
                        p.label.clone(),
                        p.kind.clone(),
                        p.wire.clone(),
                        p.hosts.join(","),
                        p.context_window.to_string(),
                        if p.vision { "yes".into() } else { "no".into() },
                    ]
                })
                .collect();
            println!();
            print!(
                "{}",
                s.table(
                    &["ID", "LABEL", "KIND", "WIRE", "HOSTS", "CONTEXT", "VISION"],
                    &rows,
                    &[]
                )
            );
            Ok(())
        }
        VendorAction::Set {
            id,
            label,
            hosts,
            kind,
            wire,
            wire_api,
            path_prefix,
            self_managed,
            default_effort,
            efforts,
            context,
            vision,
            json,
        } => {
            let mut cfg = crate::parity::config_for_write()?;
            let existing = cfg.vendor_preset(&id).filter(|p| p.id == id.to_lowercase()).cloned();
            let lower_id = id.trim().to_lowercase();
            if let Some(existing) = &existing {
                // Built-in ids are immutable in the GUI too (they are not in
                // cfg.vendors at all), so only a custom preset reaches here.
                let _ = existing;
            }
            let base = existing.clone().unwrap_or_else(|| {
                serde_json::from_value::<close_core::vendor_presets::VendorPreset>(
                    serde_json::json!({ "id": lower_id, "label": label.clone().unwrap_or_default() }),
                )
                .unwrap_or_else(|_| close_core::vendor_presets::VendorPreset {
                    id: lower_id.clone(),
                    label: String::new(),
                    hosts: Vec::new(),
                    kind: "cloud".into(),
                    wire: "openai".into(),
                    context_window: 128_000,
                    vision: false,
                    default_effort: "high".into(),
                    efforts: Vec::new(),
                    wire_api: String::new(),
                    path_prefix: String::new(),
                    self_managed: false,
                })
            });
            let mut p = base;
            p.id = lower_id;
            if let Some(v) = label {
                p.label = v.trim().to_string();
            }
            if let Some(v) = hosts {
                p.hosts = v
                    .split([',', '\n', ';'])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            if let Some(v) = kind {
                let k = match v.trim().to_ascii_lowercase().as_str() {
                    // The HTML form calls a remote endpoint "remote"; the core
                    // catalog's word for it is "cloud".
                    "remote" => "cloud".to_string(),
                    other => other.to_string(),
                };
                p.kind = k;
            }
            if let Some(v) = wire {
                p.wire = v.trim().to_lowercase();
            }
            if let Some(v) = wire_api {
                p.wire_api = if v.trim().eq_ignore_ascii_case("auto") {
                    String::new()
                } else {
                    v.trim().to_lowercase()
                };
            }
            if let Some(v) = path_prefix {
                p.path_prefix = v.trim().to_string();
            }
            if let Some(v) = self_managed {
                p.self_managed = parse_on_off_cli("self-managed", &v)?;
            }
            if let Some(v) = default_effort {
                p.default_effort = v.trim().to_lowercase();
            }
            if let Some(v) = efforts {
                p.efforts = v
                    .split([',', ' ', '\n'])
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            if let Some(v) = context {
                p.context_window = v;
            }
            if let Some(v) = vision {
                p.vision = parse_on_off_cli("vision", &v)?;
            }
            let preset = p.normalized().map_err(|e| anyhow::anyhow!(e))?;
            cfg.vendors.retain(|existing| !existing.matches_id(&preset.id));
            cfg.vendors.push(preset.clone());
            if let Err(e) = close_core::vendor_presets::validate_catalog(&cfg.vendors) {
                bail!("{e}");
            }
            let path = save_cfg(&cfg)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "vendor": preset,
                    }))?
                );
            } else {
                println!(
                    "{}",
                    st().status(
                        style::SYM_OK,
                        Color::Ok,
                        &format!("saved vendor preset '{}' ({})", preset.id, path.display())
                    )
                );
            }
            Ok(())
        }
        VendorAction::Delete { id, json } => {
            let lower = id.trim().to_lowercase();
            let mut cfg = crate::parity::config_for_write()?;
            let Some(preset) = cfg.vendor_preset(&lower).cloned() else {
                bail!("custom vendor preset not found: {id}");
            };
            cfg.vendors.retain(|preset| !preset.matches_id(&lower));
            // Same rule as the GUI delete: pin the dialect onto profiles that
            // still relied on the preset, so removal cannot silently change the
            // next request.
            let mut detached = 0usize;
            for profile in &mut cfg.profiles {
                let uses_preset = profile.vendor.eq_ignore_ascii_case(&lower)
                    && (profile.thinking_wire.trim().is_empty()
                        || profile.thinking_wire.trim().eq_ignore_ascii_case("auto"));
                if uses_preset {
                    profile.thinking_wire = preset.wire.clone();
                    detached += 1;
                }
            }
            let path = save_cfg(&cfg)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "deleted": lower,
                        "detached_profiles": detached,
                    }))?
                );
            } else {
                println!(
                    "deleted vendor preset '{}' ({} profile(s) pinned to {}) · {}",
                    lower,
                    detached,
                    preset.wire,
                    path.display()
                );
            }
            Ok(())
        }
    }
}

// ------------------------------------------------------------------- image

pub(super) fn cmd_image(action: ImageAction) -> Result<()> {
    match action {
        ImageAction::Show { json } => {
            let cfg = Config::load_user_config().unwrap_or_default();
            let has_key = !cfg.image.api_key.trim().is_empty()
                || cfg.image.api_key_ref.as_deref().map(|r| !r.is_empty()).unwrap_or(false);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "base_url": cfg.image.base_url,
                        "model": cfg.image.model,
                        "size": cfg.image.size,
                        "has_key": has_key,
                        "configured": cfg.image.is_configured(),
                    }))?
                );
                return Ok(());
            }
            let pairs = vec![
                ("base-url", if cfg.image.base_url.is_empty() { "none".to_string() } else { cfg.image.base_url.clone() }),
                ("model", if cfg.image.model.is_empty() { "none".to_string() } else { cfg.image.model.clone() }),
                ("size", if cfg.image.size.is_empty() { "default".to_string() } else { cfg.image.size.clone() }),
                ("has-key", if has_key { "yes".to_string() } else { "no".to_string() }),
                ("configured", if cfg.image.is_configured() { "yes".to_string() } else { "no".to_string() }),
            ];
            let s = st();
            println!("{}", s.head("image", "config.toml [image]"));
            println!();
            print!("{}", s.kv_block(&pairs));
            Ok(())
        }
        ImageAction::Set {
            base_url,
            model,
            size,
            api_key,
        } => {
            if base_url.is_none() && model.is_none() && size.is_none() && api_key.is_none() {
                bail!("nothing to change — pass at least one of --base-url, --model, --size, --api-key");
            }
            let mut cfg = crate::parity::config_for_write()?;
            if let Some(v) = base_url {
                cfg.image.base_url = v.trim().to_string();
            }
            if let Some(v) = model {
                cfg.image.model = v.trim().to_string();
            }
            if let Some(v) = size {
                cfg.image.size = v.trim().to_string();
            }
            if let Some(v) = api_key {
                if v.contains('*') {
                    bail!("api-key looks masked (contains *); pass the full key");
                }
                if !v.trim().is_empty() {
                    cfg.image.api_key = v.trim().to_string();
                    cfg.image.api_key_ref = None;
                }
            }
            let path = save_cfg(&cfg)?;
            println!(
                "{}",
                st().status(
                    style::SYM_OK,
                    Color::Ok,
                    &format!(
                        "image configured={} model={} · {}",
                        cfg.image.is_configured(),
                        if cfg.image.model.is_empty() { "(none)" } else { &cfg.image.model },
                        path.display()
                    )
                )
            );
            Ok(())
        }
        ImageAction::Test { json } => {
            let cfg = Config::load_user_config().unwrap_or_default();
            if !cfg.image.is_configured() {
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "configured": false,
                            "result": false,
                            "reason": "not configured: set the endpoint and model first",
                        }))?
                    );
                }
                bail!("not configured: set the endpoint and model first (close image set --base-url … --model …)");
            }
            let image = cfg.image.clone();
            let verdict = close_core::tools::generate_image::probe(&image);
            if json {
                match &verdict {
                    Ok(bytes) => println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "configured": true,
                            "result": true,
                            "bytes": bytes,
                            "reason": format!("image generated ({bytes} bytes)"),
                        }))?
                    ),
                    Err(e) => println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "configured": true,
                            "result": false,
                            "reason": e,
                        }))?
                    ),
                }
            }
            match verdict {
                Ok(bytes) => {
                    if !json {
                        println!(
                            "{}",
                            st().status(
                                style::SYM_OK,
                                Color::Ok,
                                &format!("image endpoint works: generated {bytes} bytes")
                            )
                        );
                    }
                    Ok(())
                }
                Err(e) => bail!("image test failed: {e}"),
            }
        }
    }
}

// -------------------------------------------------------- permission rules

fn permission_rules_path() -> std::path::PathBuf {
    Config::user_data_dir().join(close_core::permission_rules::RULES_FILE_NAME)
}

pub(super) fn cmd_permission_rules(action: PermissionRulesAction) -> Result<()> {
    let path = permission_rules_path();
    match action {
        PermissionRulesAction::List { json } => {
            let (file_allow, file_deny) =
                close_core::permission_rules::read_rules_file(&path).map_err(|e| anyhow::anyhow!(e))?;
            let env_allow = std::env::var("CLOSE_PERMISSION_ALLOW")
                .map(|raw| close_core::permission_rules::split_env_list(&raw))
                .unwrap_or_default();
            let env_deny = std::env::var("CLOSE_PERMISSION_DENY")
                .map(|raw| close_core::permission_rules::split_env_list(&raw))
                .unwrap_or_default();
            let allow_from_env = !env_allow.is_empty();
            let deny_from_env = !env_deny.is_empty();
            let allow = if allow_from_env { env_allow } else { file_allow };
            let deny = if deny_from_env { env_deny } else { file_deny };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "allow": allow,
                        "deny": deny,
                        "allow_from_env": allow_from_env,
                        "deny_from_env": deny_from_env,
                        "path": path.to_string_lossy(),
                        "restart_required": true,
                        "deny_wins": true,
                    }))?
                );
                return Ok(());
            }
            let s = st();
            println!(
                "{}",
                s.head(
                    "permission rules",
                    &format!("{} allow · {} deny", allow.len(), deny.len())
                )
            );
            println!("path: {}", path.display());
            if allow_from_env {
                println!("allow: (from CLOSE_PERMISSION_ALLOW)");
            }
            for r in &allow {
                println!("  allow  {r}");
            }
            if deny_from_env {
                println!("deny:  (from CLOSE_PERMISSION_DENY)");
            }
            for r in &deny {
                println!("  deny   {r}");
            }
            if allow.is_empty() && deny.is_empty() {
                println!("  (no custom rules — every command is asked about one at a time)");
            }
            println!("note: changes take effect after Close Agent restarts; deny wins over allow");
            Ok(())
        }
        PermissionRulesAction::Set { allow, deny, json } => {
            let allow = close_core::permission_rules::validate_rule_list(&allow, "allow")
                .map_err(|e| anyhow::anyhow!(e))?;
            let deny = close_core::permission_rules::validate_rule_list(&deny, "deny")
                .map_err(|e| anyhow::anyhow!(e))?;
            close_core::permission_rules::write_rules_file(&path, &allow, &deny)
                .map_err(|e| anyhow::anyhow!(e))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "allow": allow,
                        "deny": deny,
                        "path": path.to_string_lossy(),
                        "restart_required": true,
                    }))?
                );
            } else {
                println!(
                    "{}",
                    st().status(
                        style::SYM_OK,
                        Color::Ok,
                        &format!(
                            "saved permission rules: {} allow · {} deny · {}",
                            allow.len(),
                            deny.len(),
                            path.display()
                        )
                    )
                );
                println!("note: changes take effect after Close Agent restarts; deny wins over allow");
            }
            Ok(())
        }
    }
}

// --------------------------------------------------------------------- net

pub(super) fn cmd_net(action: NetAction) -> Result<()> {
    match action {
        NetAction::Status { json } => {
            let cfg = Config::load_user_config().unwrap_or_default();
            cfg.install_net_policy();
            let mode = cfg.net.mode().as_str().to_string();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "mode": mode,
                        "allow": cfg.net.allow,
                        "limits": close_core::net::EGRESS_LIMITS,
                    }))?
                );
                return Ok(());
            }
            let s = st();
            println!("{}", s.head("net", &format!("outbound mode: {mode}")));
            println!("allow: {}", if cfg.net.allow.is_empty() { "(none)".to_string() } else { cfg.net.allow.join(", ") });
            println!("{}", close_core::net::EGRESS_LIMITS);
            Ok(())
        }
        NetAction::Egress { limit, json } => {
            let cfg = Config::load_user_config().unwrap_or_default();
            cfg.install_net_policy();
            let lines = close_core::net::egress_log();
            let start = lines.len().saturating_sub(limit);
            let tail = &lines[start..];
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "mode": close_core::net::policy().mode.as_str(),
                        "limits": close_core::net::EGRESS_LIMITS,
                        "lines": tail,
                    }))?
                );
                return Ok(());
            }
            let s = st();
            println!("mode: {}", close_core::net::policy().mode.as_str());
            if tail.is_empty() {
                println!("{}", s.note("no outbound decisions recorded in this process (the ring is per-process; off mode records nothing)"));
            } else {
                for line in tail {
                    println!("{line}");
                }
            }
            Ok(())
        }
    }
}

// ------------------------------------------------------------- tools stored

fn tools_dir() -> std::path::PathBuf {
    close_core::tools::self_evolve::tools_dir()
}

fn stored_tool_rows() -> Vec<serde_json::Value> {
    let dir = tools_dir();
    let mut items = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return items;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if !(name.ends_with(".json") || name.ends_with(".md")) {
            continue;
        }
        let meta = e.metadata().ok();
        let created = meta
            .as_ref()
            .and_then(|m| m.created().or_else(|_| m.modified()).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut status = "trial".to_string();
        if name.ends_with(".json") {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(s) = v.get("status").and_then(|s| s.as_str()) {
                        status = s.to_string();
                    }
                }
            }
        }
        items.push(serde_json::json!({
            "name": name.replace(".json", "").replace(".md", ""),
            "path": path.to_string_lossy(),
            "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
            "created": created,
            "status": status,
        }));
    }
    items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    items
}

pub(super) fn cmd_tools_stored(json: bool) -> Result<()> {
    let items = stored_tool_rows();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "tools": items,
                "quota": 125,
                "count": items.len(),
            }))?
        );
        return Ok(());
    }
    let s = st();
    println!(
        "{}",
        s.head(
            "tools stored",
            &format!("{} / 125 persisted self-evolve tools", items.len())
        )
    );
    if items.is_empty() {
        println!(
            "{}",
            s.status(style::SYM_IDLE, Color::Dim, "no persisted tools")
        );
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|t| {
            vec![
                t["name"].as_str().unwrap_or("-").to_string(),
                t["status"].as_str().unwrap_or("-").to_string(),
                t["size"].as_u64().unwrap_or(0).to_string(),
            ]
        })
        .collect();
    println!();
    print!("{}", s.table(&["NAME", "STATUS", "BYTES"], &rows, &[]));
    Ok(())
}

pub(super) fn cmd_tools_delete(target: &str) -> Result<()> {
    let root = tools_dir();
    let canon_root = root.canonicalize().map_err(|_| {
        anyhow::anyhow!("no persisted tools exist yet ({} does not exist)", root.display())
    })?;
    let raw = std::path::PathBuf::from(target);
    let mut candidates = vec![raw.clone()];
    if !target.contains('/') && !target.contains('\\') {
        candidates.push(root.join(target));
        candidates.push(root.join(format!("{target}.json")));
        candidates.push(root.join(format!("{target}.md")));
    }
    let Some(found) = candidates.iter().find(|p| p.exists()) else {
        bail!("that tool does not exist (it may have been deleted already): {target}");
    };
    let canon = found
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("cannot resolve {}: {e}", found.display()))?;
    if !canon.starts_with(&canon_root) {
        bail!("path is outside the tools directory: {target}");
    }
    std::fs::remove_file(&canon)
        .map_err(|e| anyhow::anyhow!("delete failed: {e}"))?;
    println!("{}", st().status(style::SYM_OK, Color::Ok, &format!("deleted {}", canon.display())));
    Ok(())
}

// -------------------------------------------------------------------- auth

pub(super) fn cmd_auth_migrate(json: bool) -> Result<()> {
    let path = Config::user_data_dir().join("config.toml");
    let report = close_core::secrets::migrate_config_file(&path).map_err(|e| anyhow::anyhow!("{e}"))?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "moved": report.moved.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
                "backup": report.backup.as_ref().map(|p| p.to_string_lossy().to_string()),
                "lines": report.lines,
            }))?
        );
    } else if report.moved.is_empty() {
        println!("no plaintext keys to move (config.toml unchanged)");
    } else {
        for line in &report.lines {
            println!("{line}");
        }
        println!("moved {} key(s) into the keychain", report.moved.len());
        if let Some(b) = &report.backup {
            println!("backup: {}", b.display());
        }
    }
    Ok(())
}

pub(super) fn cmd_auth_retry(json: bool) -> Result<()> {
    let prewarm = close_core::config::prewarm_key_refs();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": prewarm.failures.is_empty(),
                "state": prewarm.state.as_str(),
                "references": prewarm.references,
                "resolved": prewarm.resolved,
                "failures": prewarm.failures,
            }))?
        );
    } else {
        println!(
            "keychain prewarm: state={} references={} resolved={} failures={}",
            prewarm.state.as_str(),
            prewarm.references,
            prewarm.resolved,
            prewarm.failures.len()
        );
        for f in &prewarm.failures {
            println!("  {f}");
        }
    }
    if !prewarm.failures.is_empty() {
        bail!("{} key reference(s) could not be read", prewarm.failures.len());
    }
    Ok(())
}

// -------------------------------------------------- running-app operations

fn app_call(
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let app = crate::commands_ops::running_app()?;
    let url = format!("{}{path}", app.base);
    let req = match method {
        "POST" => app.client.post(url).bearer_auth(&app.token),
        _ => app.client.get(url).bearer_auth(&app.token),
    };
    let req = match body {
        Some(b) => req.json(&b),
        None => req,
    };
    let resp = req.send()?;
    let status = resp.status();
    let value: serde_json::Value = resp.json().unwrap_or(serde_json::Value::Null);
    if !status.is_success() || value.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        bail!(
            "request failed (HTTP {}): {}",
            status.as_u16(),
            value
                .get("message")
                .or_else(|| value.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("no detail")
        );
    }
    Ok(value)
}

pub(super) fn cmd_update_status(json: bool) -> Result<()> {
    let v = app_call("GET", "/api/update/status", None)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let s = st();
    let state = v.get("state").and_then(|x| x.as_str()).unwrap_or("?");
    println!("{}", s.head("update status", state));
    for key in ["version", "current", "platform", "error", "manual_url"] {
        if let Some(val) = v.get(key).and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
            println!("{key}: {val}");
        }
    }
    for key in ["enabled", "configured"] {
        if let Some(val) = v.get(key).and_then(|x| x.as_bool()) {
            println!("{key}: {}", if val { "yes" } else { "no" });
        }
    }
    if let Some(p) = v.get("progress") {
        println!(
            "progress: {}/{}",
            p.get("done").and_then(|x| x.as_u64()).unwrap_or(0),
            p.get("total").and_then(|x| x.as_u64()).unwrap_or(0)
        );
    }
    Ok(())
}

pub(super) fn cmd_update_download(platform: Option<&str>, json: bool) -> Result<()> {
    let key = platform
        .map(str::to_string)
        .unwrap_or_else(|| close_core::update::platform_key().to_string());
    let v = app_call(
        "POST",
        "/api/update/download",
        Some(serde_json::json!({ "platform": key })),
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("update download started for {key} (poll with `close update status`)");
    }
    Ok(())
}

pub(super) fn cmd_update_cancel(json: bool) -> Result<()> {
    let v = app_call("POST", "/api/update/cancel", None)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("update download cancelled");
    }
    Ok(())
}

pub(super) fn cmd_session_cancel(id: &str) -> Result<()> {
    let full = {
        let db = close_gui::db::Db::open()?;
        crate::parity::resolve_session(&db, id)?
    };
    let v = app_call(
        "POST",
        &format!("/api/sessions/{full}/cancel"),
        None,
    )?;
    let _ = v;
    println!("cancelled session {full}");
    Ok(())
}

pub(super) fn cmd_item_status(id: &str, status: &str) -> Result<()> {
    let full = crate::commands_session::resolve_item_id(id)?;
    let status = status.trim();
    if !matches!(status, close_gui::items::ITEM_TODO | close_gui::items::ITEM_IN_PROGRESS | close_gui::items::ITEM_DONE) {
        bail!(
            "unknown item status: {status} (expected {}/{}/{})",
            close_gui::items::ITEM_TODO,
            close_gui::items::ITEM_IN_PROGRESS,
            close_gui::items::ITEM_DONE
        );
    }
    let db = close_gui::db::Db::open()?;
    let updated = close_gui::items::set_item_status(&db, &full, status)?;
    if !updated {
        bail!("that item does not exist: {id}");
    }
    println!("item {full} -> {status}");
    Ok(())
}

pub(super) fn cmd_item_cancel(id: &str, session: &str) -> Result<()> {
    let full = crate::commands_session::resolve_item_id(id)?;
    match app_call(
        "POST",
        &format!("/api/items/{full}/tasks/{session}/cancel"),
        None,
    ) {
        Ok(_) => {
            println!("requested stop of task session {session} on item {full}");
            Ok(())
        }
        Err(_) => {
            // v5.0.0: no live GUI app — stop the task locally: the row becomes
            // stopped in the shared store and any in-process turn is cancelled.
            let db = close_gui::db::Db::open()?;
            let stopped = close_gui::items::mark_task_stopped_now(
                &db,
                session,
                "Stopped by the user: the task did not finish.",
            )?;
            let rt = close_cli::close_local::ensure_installed();
            let local = rt.cancel_session(session);
            if !stopped && !local {
                bail!("no running task session {session} on item {full}");
            }
            println!("stopped task session {session} on item {full}");
            Ok(())
        }
    }
}

/// v4.3.0: unified pause from the CLI. With the app running this goes through
/// the same atomic endpoint the GUI rail uses (rows stopped + worker sessions
/// cancelled, queued work dropped). With the app closed nothing can be running,
/// so the rows are settled directly with an honest note.
pub(super) fn cmd_item_stop_all(id: &str, json: bool) -> Result<()> {
    let full = crate::commands_session::resolve_item_id(id)?;
    match app_call("POST", &format!("/api/items/{full}/stop-all"), None) {
        Ok(v) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                let n = v.get("stopped_count").and_then(|x| x.as_u64()).unwrap_or(0);
                let cancelled = v.get("cancelled").and_then(|x| x.as_u64()).unwrap_or(0);
                println!("stopped {n} task(s) on item {full} (runtime cancelled {cancelled})");
                if let Some(rows) = v.get("stopped").and_then(|x| x.as_array()) {
                    for row in rows {
                        let title = row.get("title").and_then(|x| x.as_str()).unwrap_or("task");
                        let sid = row.get("session_id").and_then(|x| x.as_str()).unwrap_or("?");
                        println!("- {title} ({sid}) -> stopped");
                    }
                }
            }
            Ok(())
        }
        Err(_) => {
            // v5.0.0: no live GUI app — stop locally. stop_all_tasks moves the
            // rows to stopped in the shared store (which a worker in another
            // process polls), and the in-process local runtime flips its cancel
            // flags for any worker owned by this process.
            let db = close_gui::db::Db::open()?;
            let stopped = close_gui::items::stop_all_tasks(&db, &full)?;
            let rt = close_cli::close_local::ensure_installed();
            let mut cancelled = 0usize;
            for t in &stopped {
                if rt.cancel_session(&t.session_id) {
                    cancelled += 1;
                }
            }
            let item_status = close_gui::items::get_item(&db, &full)
                .ok()
                .flatten()
                .map(|d| d.item.status)
                .unwrap_or_default();
            if json {
                let rows: Vec<serde_json::Value> = stopped
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "session_id": t.session_id,
                            "title": t.title,
                            "status": close_gui::items::TASK_STOPPED,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "item_id": full,
                        "item_status": item_status,
                        "stopped_count": rows.len(),
                        "stopped": rows,
                        "cancelled": cancelled,
                        "runtime_down": false,
                    }))?
                );
            } else {
                println!(
                    "stopped {} task(s) on item {full} (local runtime cancelled {cancelled})",
                    stopped.len()
                );
                for t in &stopped {
                    println!("- {} ({}) -> stopped", t.title, t.session_id);
                }
            }
            Ok(())
        }
    }
}
