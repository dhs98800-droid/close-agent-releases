use super::*;

/// v1.3.5: GET /api/update/status — the single snapshot the chip polls.
///
/// A failed CHECK is not an error the user sees (an offline laptop is normal):
/// it appears only in `check_error`, and the UI ignores that field.
pub(super) async fn api_update_status(
    State(state): State<Arc<ServerState>>,
) -> Json<serde_json::Value> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let mut body = state.update.status().to_json();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("ok".into(), serde_json::Value::Bool(true));
        obj.insert(
            "enabled".into(),
            serde_json::Value::Bool(cfg.update.enabled),
        );
        obj.insert(
            "configured".into(),
            serde_json::Value::Bool(cfg.update.is_usable()),
        );
        obj.insert(
            "manual_url".into(),
            serde_json::Value::String(cfg.update.manual_url()),
        );
    }
    Json(body)
}

/// v1.3.5: POST /api/update/check — check now (the 10 s / 6 h scheduler is
/// separate, so the user never waits for it).
pub(super) async fn api_update_check(State(state): State<Arc<ServerState>>) -> Response {
    let svc = state.update.clone();
    let status = tokio::task::spawn_blocking(move || svc.check_now(true))
        .await
        .unwrap_or_default();
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let mut body = status.to_json();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("ok".into(), serde_json::Value::Bool(true));
        obj.insert(
            "manual_url".into(),
            serde_json::Value::String(cfg.update.manual_url()),
        );
    }
    Json(body).into_response()
}

/// v1.3.5: POST /api/update/download — fetch, verify and stage in the
/// background. Returns at once; the UI polls `status` for progress and for the
/// `installing` state that means "staged, ready to hand over".
pub(super) async fn api_update_download(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let key = req
        .get("platform")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| close_core::update::platform_key().to_string());
    if state.update.status().state.is_busy() {
        return error_response(
            StatusCode::CONFLICT,
            "busy",
            "an update is already in progress",
        );
    }
    let svc = state.update.clone();
    let wanted = key.clone();
    // v3.0.6 (I-32): `spawn(...).ok()` threw away a thread-creation failure, so
    // the UI entered "downloading" for a download that never started. Saying so
    // is the only useful answer.
    if let Err(e) = std::thread::Builder::new()
        .name("update-download".into())
        .spawn(move || {
            if let Err(e) = svc.download(&wanted) {
                tracing::warn!(error = %e, "update download failed");
            }
        })
    {
        tracing::error!(error = %e, "could not start the update download thread");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "download_thread_failed",
            "could not start the download",
        );
    }
    Json(serde_json::json!({ "ok": true, "started": true, "platform": key })).into_response()
}

/// v1.3.5: POST /api/update/install — hand the staged package to the detached
/// helper, then exit. The helper waits for this pid, swaps the tree, relaunches
/// and rolls back if the new build does not write its boot marker.
/// POST /api/update/cancel aborts a download in flight (the partial file is
/// deleted by the downloader, not left on the install volume).
pub(super) async fn api_update_cancel(State(state): State<Arc<ServerState>>) -> Response {
    state.update.cancel_download();
    Json(serde_json::json!({ "ok": true, "cancelled": true })).into_response()
}

pub(super) async fn api_update_install(State(state): State<Arc<ServerState>>) -> Response {
    let svc = state.update.clone();
    let prepared = tokio::task::spawn_blocking(move || svc.prepare_install()).await;
    let (plan, script) = match prepared {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            // v3.1.2 (P2-14): planning failed after the state reached Installing;
            // leave the busy state so the next check/retry is not blocked.
            state.update.abort_install(&e.to_string());
            // Everything user-facing carries the manual way out: a failed
            // automatic install must never be a dead end.
            let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
            let mut body = state.update.status().to_json();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("ok".into(), serde_json::Value::Bool(false));
                obj.insert("error".into(), serde_json::Value::String(e.to_string()));
                obj.insert(
                    "manual_url".into(),
                    serde_json::Value::String(cfg.update.manual_url()),
                );
            }
            let status = if matches!(e, close_core::update::UpdateError::NotWritable(_)) {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::CONFLICT
            };
            return (status, Json(body)).into_response();
        }
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "join_failed",
                &e.to_string(),
            )
        }
    };
    if let Err(e) = close_core::update::spawn_helper(&state.update.paths().clone(), &script) {
        tracing::error!(error = %e, "could not spawn the update helper");
        // v3.1.2 (P2-14): do not strand the install lock OR the state machine:
        // the user can retry from the same UI and auto-update checks resume.
        state.update.release_install_lock();
        state.update.abort_install(&e.to_string());
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "helper_failed",
            &e.to_string(),
        );
    }
    // v3.1.2 (P2-14): only now has the helper actually started. We are about
    // to exit; the state machine records Relaunching at the real hand-over.
    state.update.record_helper_started();
    tracing::info!(
        version = %plan.version,
        install = %plan.install_root.display(),
        log = %plan.log.display(),
        "update helper spawned; exiting so it can swap the tree"
    );
    // The helper is waiting for this process to exit. Give the HTTP response a
    // moment to flush, then quit; the NEW build writes the boot marker.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(900));
        std::process::exit(0);
    });
    Json(serde_json::json!({ "ok": true, "version": plan.version, "restarting": true }))
        .into_response()
}

/// GET /api/ollama/models —detect a running Ollama server and return its models
/// (for the "Detect local Ollama" button). Non-fatal if Ollama isn't running.
/// GET /api/hardware — detected RAM / CPU / GPU VRAM, for local-model tuning.
/// Best-effort: never fails; unknown fields are 0/empty.
/// GET /api/vendors — the vendor registry (v1.0.104).
///
/// The GUI used to keep its own hard-coded vendor arrays and its own label +
/// host guesser, which drifted away from the backend's dialect table: the
/// picker could group a profile under a vendor whose thinking wire the backend
/// did not even know. The list, the labels, the detected wire, the flagship
/// context window and the vision flag now all come from one place.
pub(super) async fn api_vendors() -> Json<serde_json::Value> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let mut j = close_core::vendors::catalog_json_with_presets(&cfg.vendors);
    j["ok"] = serde_json::json!(true);
    Json(j)
}

/// Add/update/delete a user vendor preset. Built-ins are immutable. Deleting a
/// preset pins its dialect onto affected profiles that still used the preset,
/// so removal cannot silently change subsequent model requests.
pub(super) async fn api_vendors_post(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("add");
    let incoming = req
        .get("vendor")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let id = incoming
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();

    let mut detached_profiles = 0usize;
    let mut saved_preset = None;
    match action {
        "delete" => {
            let Some(preset) = cfg.vendor_preset(&id).cloned() else {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "vendor_not_found",
                    "custom vendor preset not found",
                );
            };
            cfg.vendors.retain(|preset| !preset.matches_id(&id));
            for profile in &mut cfg.profiles {
                let uses_preset = profile.vendor.eq_ignore_ascii_case(&id)
                    && (profile.thinking_wire.trim().is_empty()
                        || profile.thinking_wire.trim().eq_ignore_ascii_case("auto"));
                if uses_preset {
                    profile.thinking_wire = preset.wire.clone();
                    detached_profiles += 1;
                }
            }
        }
        "add" | "update" => {
            let preset: close_core::vendor_presets::VendorPreset =
                match serde_json::from_value(incoming) {
                    Ok(value) => value,
                    Err(e) => {
                        return error_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_vendor",
                            &format!("invalid vendor preset: {e}"),
                        )
                    }
                };
            let preset = match preset.normalized() {
                Ok(value) => value,
                Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_vendor", &e),
            };
            // v3.0.11 (audit P2-6): stage the replacement BEFORE validating so
            // the catalog check sees the preset being saved (a check of the old
            // list cannot reject a conflict introduced by the new entry). This
            // `cfg` is a local copy written only at the end of the handler, so
            // returning on error persists nothing.
            cfg.vendors
                .retain(|existing| !existing.matches_id(&preset.id));
            cfg.vendors.push(preset.clone());
            if let Err(e) = close_core::vendor_presets::validate_catalog(&cfg.vendors) {
                return error_response(StatusCode::BAD_REQUEST, "invalid_vendor", &e);
            }
            saved_preset = Some(preset);
        }
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_action",
                "action must be add, update or delete",
            )
        }
    }

    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                &format!("cannot create config directory: {e}"),
            );
        }
    }
    if let Err(e) = cfg.save(&path) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            &format!("cannot save vendor presets: {e}"),
        );
    }
    close_core::thinking::invalidate_cache();
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    Json(serde_json::json!({
        "ok": true,
        "vendor": saved_preset,
        "detached_profiles": detached_profiles,
    }))
    .into_response()
}

/// GET /api/setup/local — probe the eight local runtimes (v3.1.1, G04).
///
/// Runs every loopback probe in parallel on the blocking pool. The answer is
/// the registry order, with `online`/`models` per runtime; offline is a normal
/// answer, never an error. No secrets are involved and nothing is written.
pub(super) async fn api_setup_local() -> Response {
    let probe = tokio::task::spawn_blocking(close_core::endpoint::probe_local_runtimes).await;
    match probe {
        Ok(local) => {
            let any_online = local.iter().any(|p| p.online);
            Json(serde_json::json!({
                "ok": true,
                "any_online": any_online,
                "local": local,
            }))
            .into_response()
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "probe_failed",
            &format!("local model detection failed: {e}"),
        ),
    }
}

/// POST /api/setup/test — does this endpoint + key + model work right now?
///
/// Body: { base_url, api_key?, model?, wire_api? }. A blank or masked key
/// reuses the stored key for the SAME base URL, so testing an already-saved
/// endpoint does not require re-typing the key. The test never writes config
/// and never puts the key in a URL or log. It answers `{ ok: true, success,
/// code, status?, message, models, ... }` on a completed test; a missing or
/// malformed base URL is a 400 with a readable code.
pub(super) async fn api_setup_test(Json(req): Json<serde_json::Value>) -> Response {
    let base_url = req
        .get("base_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if base_url.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_base_url",
            "base URL is required",
        );
    }
    let lower = base_url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_base_url",
            "base URL must start with http:// or https://",
        );
    }
    let key_in = req
        .get("api_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let model = req
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let preset = close_core::vendor_presets::preset_for_base_url(&cfg.vendors, &base_url).cloned();
    let explicit_wire = req.get("wire_api").and_then(|v| v.as_str()).unwrap_or("");
    let wire = close_core::providers::ApiWire::from_parts(
        if explicit_wire.trim().is_empty() {
            preset.as_ref().map(|p| p.wire_api.as_str()).unwrap_or("")
        } else {
            explicit_wire
        },
        &base_url,
    );
    let path_prefix = preset
        .as_ref()
        .map(|p| p.path_prefix_for(&base_url).to_string())
        .unwrap_or_default();
    let mut api_key = key_in.clone();
    if api_key.is_empty() || api_key.contains('*') {
        let same = |candidate: &str| {
            candidate
                .trim()
                .trim_end_matches('/')
                .eq_ignore_ascii_case(base_url.trim().trim_end_matches('/'))
        };
        let stored = cfg
            .profiles
            .iter()
            .find(|p| same(&p.base_url) && !p.api_key.is_empty())
            .map(|p| p.api_key.clone())
            .or_else(|| {
                cfg.model
                    .as_ref()
                    .filter(|m| same(&m.base_url) && !m.api_key.is_empty())
                    .map(|m| m.api_key.clone())
            });
        if let Some(k) = stored {
            api_key = k;
        }
    }
    let verdict = tokio::task::spawn_blocking(move || {
        close_core::connect_test::test_connection(wire, &base_url, &api_key, &model, &path_prefix)
    })
    .await;
    match verdict {
        Ok(v) => {
            let mut value = serde_json::to_value(&v).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(obj) = value.as_object_mut() {
                obj.insert("ok".to_string(), serde_json::json!(true));
            }
            Json(value).into_response()
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "test_failed",
            &format!("connection test failed: {e}"),
        ),
    }
}

/// GET /api/setup/folders?path=... — list immediate subfolders for the
/// workspace picker (v3.1.1, G04).
///
/// Defaults to the saved workspace, then the home directory. Hidden entries
/// are skipped (a picker does not need .git/.cache noise and never exposes
/// credential dotfiles by accident), the list is capped, and `usable` mirrors
/// the exact rules settings applies when saving a workspace (not the
/// filesystem root, not a refused path). The walk runs on the blocking pool.
pub(super) async fn api_setup_folders(Query(params): Query<HashMap<String, String>>) -> Response {
    let cfg = close_core::config::Config::load_auto();
    let home = close_core::paths::home_dir();
    let requested = params
        .get("path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let start = requested
        .map(std::path::PathBuf::from)
        .or_else(|| cfg.tools.allowed_dirs.first().cloned())
        .unwrap_or_else(|| home.clone());
    let home_str = home.to_string_lossy().to_string();
    let built = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, Response> {
        let canonical = std::fs::canonicalize(&start)
            .map_err(|_| error_response(StatusCode::NOT_FOUND, "not_found", "folder not found"))?;
        if !canonical.is_dir() {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "not_a_folder",
                "that path is not a folder",
            ));
        }
        let parent = canonical.parent().map(|p| p.to_string_lossy().to_string());
        let usable = parent.is_some() && !close_core::path_policy::is_refused(&canonical);
        let mut entries: Vec<_> = std::fs::read_dir(&canonical)
            .map(|rd| rd.filter_map(|e| e.ok()).collect())
            .unwrap_or_default();
        entries.sort_by_key(|e| e.file_name());
        let mut dirs: Vec<serde_json::Value> = Vec::new();
        let mut truncated = false;
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if dirs.len() >= 500 {
                truncated = true;
                break;
            }
            dirs.push(serde_json::json!({
                "name": name,
                "path": path.to_string_lossy(),
            }));
        }
        Ok(serde_json::json!({
            "ok": true,
            "path": canonical.to_string_lossy(),
            "parent": parent,
            "home": home_str,
            "usable": usable,
            "dirs": dirs,
            "truncated": truncated,
        }))
    })
    .await;
    match built {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(resp)) => resp,
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "read_failed",
            &format!("failed to list the folder: {e}"),
        ),
    }
}

pub(super) async fn api_hardware() -> Json<serde_json::Value> {
    let hw = close_core::hardware::detect();
    Json(serde_json::json!({
        "ok": true,
        "cpu": hw.cpu,
        "cpu_cores": hw.cpu_cores,
        "ram_total_mb": hw.ram_total_mb,
        "ram_avail_mb": hw.ram_avail_mb,
        "gpus": hw.gpus,
        "vram_mb": hw.max_vram_mb(),
        "gpu_summary": hw.gpu_summary(),
        "has_gpu": hw.has_gpu(),
        // v1.1.4 (additive): WHICH probe answered, so the UI can say "no
        // discrete GPU detected (this platform only probes NVIDIA)" instead of
        // implying the machine has none.
        "gpu_probe": hw.gpu_probe,
    }))
}

/// GET /api/platform — what this platform can and cannot do (v1.1.4).
///
/// Additive endpoint. It exists so the UI gates an entry on a capability it was
/// told about, rather than on a platform guess, and so a disabled entry can
/// always show a reason. `markers` is the machine-readable form of the same
/// contract; `capabilities` is what a settings page renders.
pub(super) async fn api_platform() -> Json<serde_json::Value> {
    let caps = close_core::platform::PlatformCaps::current();
    Json(serde_json::json!({
        "ok": true,
        "caps": caps,
        "capabilities": caps.report(),
        "unsupported_code": close_core::platform::UNSUPPORTED_CODE,
        // Compatibility alias: the shell and the existing stylesheet still read
        // the macOS flag, and it must keep meaning exactly what it did.
        "is_macos": caps.os == close_core::platform::Os::Macos,
    }))
}

/// POST /api/models/discover — "paste a key, list the models it can call".
///
/// v1.0.113: the wizard's core. It speaks the selected wire (OpenAI /models,
/// Anthropic /v1/models, Gemini /models) with the same credential the chat
/// request will use. A blank or masked key reuses the stored key for the same
/// base URL, so editing an existing profile does not require re-typing it.
pub(super) async fn api_models_discover(Json(req): Json<serde_json::Value>) -> Response {
    let base_url = req
        .get("base_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let key_in = req
        .get("api_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if base_url.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_base_url",
            "base URL is required",
        );
    }
    // v1.0.125 (P2-2): a matching vendor preset decides the HTTP wire and the
    // path prefix, unless the request pinned the wire explicitly. This is what
    // makes a relay mounted on /api/v1 or /openai/v1 discoverable at all.
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let preset = close_core::vendor_presets::preset_for_base_url(&cfg.vendors, &base_url).cloned();
    let explicit_wire = req.get("wire_api").and_then(|v| v.as_str()).unwrap_or("");
    let wire = close_core::providers::ApiWire::from_parts(
        if explicit_wire.trim().is_empty() {
            preset.as_ref().map(|p| p.wire_api.as_str()).unwrap_or("")
        } else {
            explicit_wire
        },
        &base_url,
    );
    let path_prefix = preset
        .as_ref()
        .map(|p| p.path_prefix_for(&base_url).to_string())
        .unwrap_or_default();
    // Reuse a stored key when the UI sends a mask (or nothing) for an endpoint
    // that already has one. Never cross endpoints: the match is exact.
    let mut api_key = key_in.clone();
    if api_key.is_empty() || api_key.contains('*') {
        let stored = cfg
            .profiles
            .iter()
            .find(|p| p.base_url.trim().eq_ignore_ascii_case(&base_url) && !p.api_key.is_empty())
            .map(|p| p.api_key.clone())
            .or_else(|| {
                cfg.model
                    .as_ref()
                    .filter(|m| {
                        m.base_url.trim().eq_ignore_ascii_case(&base_url) && !m.api_key.is_empty()
                    })
                    .map(|m| m.api_key.clone())
            });
        if let Some(k) = stored {
            api_key = k;
        }
    }
    let base_for_probe = base_url.clone();
    let key_for_probe = api_key.clone();
    let prefix_for_probe = path_prefix.clone();
    let result = tokio::task::spawn_blocking(move || {
        close_core::providers::discovery::discover_with_prefix(
            wire,
            &base_for_probe,
            &key_for_probe,
            &prefix_for_probe,
        )
    })
    .await;
    match result {
        Ok(Ok(d)) => Json(serde_json::json!({
            "ok": true,
            "models": d.models,
            "fallback": d.fallback,
            "message": d.message,
            "wire_api": d.wire_api,
            "base_url": d.base_url,
        }))
        .into_response(),
        Ok(Err(e)) => error_response(StatusCode::BAD_GATEWAY, "discovery_failed", &format!("{e}")),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "discovery_panicked",
            &format!("model discovery failed: {e}"),
        ),
    }
}

/// GET /api/usage?days=30 — token ledger for the dashboard.
pub(super) async fn api_usage(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let days = q
        .get("days")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(30);
    match state.db.usage_summary(days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "usage_failed",
            &format!("could not read usage: {e}"),
        ),
    }
}

/// P16: GET /api/models — enumerate config profiles + active model, probe each
/// base_url for available model ids (OpenAI /models + Ollama /api/tags). Cached
/// session-level in the caller; failures are marked offline (non-fatal).
pub(super) async fn api_models(State(_state): State<Arc<ServerState>>) -> Json<serde_json::Value> {
    let cfg = close_core::config::Config::load_auto();
    let mut sources: Vec<(String, String)> = Vec::new(); // (label, base_url)
    if let Some(m) = &cfg.model {
        if !m.base_url.trim().is_empty() {
            sources.push((format!("{} (current)", m.model_name), m.base_url.clone()));
        }
    }
    for p in &cfg.profiles {
        if !p.base_url.trim().is_empty() {
            sources.push((p.name.clone(), p.base_url.clone()));
        }
    }
    let mut seen = std::collections::HashSet::new();
    sources.retain(|(_, u)| seen.insert(u.clone()));

    // P27 fix: probing does blocking network I/O per source (up to 3s each); run
    // it on the blocking pool so the single-threaded server stays responsive.
    let sources_to_probe: Vec<(String, String)> = sources;
    let active = cfg
        .profiles
        .iter()
        .find(|p| cfg.model.as_ref().and_then(|m| m.active_profile.clone()) == Some(p.name.clone()))
        .map(|p| p.name.clone())
        .or_else(|| cfg.model.as_ref().map(|m| m.model_name.clone()))
        .unwrap_or_default();

    let entries = tokio::task::spawn_blocking(move || {
        sources_to_probe
            .into_iter()
            .map(|(label, url)| {
                let (online, models) = close_core::endpoint::probe_models(&url);
                serde_json::json!({ "name": label, "base_url": url, "online": online, "models": models })
            })
            .collect::<Vec<serde_json::Value>>()
    })
    .await
    .unwrap_or_default();

    Json(serde_json::json!({ "active": active, "sources": entries }))
}

/// POST /api/task/estimate — a cheap heuristic estimate of how long a task will
/// take, so the UI can show a progress countdown. No model call is made.
pub(super) async fn api_task_estimate(BomJson(req): BomJson<serde_json::Value>) -> Response {
    let input = req.get("input").and_then(|v| v.as_str()).unwrap_or("");
    let len = input.chars().count() as u64;
    let mut base = (len * 2).clamp(30, 1800);
    // User-input vocabulary for the cheap duration heuristic: English only.
    let complex = [
        "refactor", "architecture", "full stack", "full-stack", "from scratch", "from zero",
        "complete project", "whole project", "test", "deploy", "CI/CD", "Docker",
        "Kubernetes", "K8s", "microservice", "microservices", "distributed",
        "high concurrency", "performance tuning", "performance optimization",
        "security audit", "code review", "migration",
    ];
    let hard = complex.iter().any(|k| input.contains(k));
    if hard {
        base *= 2;
    }
    let estimated = base.clamp(60, 3600);
    let difficulty = if hard || estimated >= 1200 {
        "hard"
    } else if estimated >= 300 {
        "medium"
    } else {
        "easy"
    };
    Json(serde_json::json!({
        "ok": true,
        "estimated_seconds": estimated,
        "difficulty": difficulty,
    }))
    .into_response()
}

/// `POST /api/client-log` — the page reporting its own failure (v1.0.109-C).
///
/// Best-effort by design: a page that cannot reach this endpoint must not break
/// anything else. Rate-limited by the client (see `softFail`), and the message is
/// clipped so a runaway stack cannot fill the log.
pub(super) async fn api_client_log(Json(body): Json<serde_json::Value>) -> Response {
    let kind = body
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("error")
        .chars()
        .take(40)
        .collect::<String>();
    let where_ = body
        .get("where")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(120)
        .collect::<String>();
    let message = body
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(800)
        .collect::<String>();
    let stack = body
        .get("stack")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(700)
        .collect::<String>();
    tracing::warn!(kind = %kind, source = %where_, message = %message, stack = %stack, "client-side failure");
    Json(serde_json::json!({ "ok": true })).into_response()
}

pub(super) async fn api_chat(
    State(state): State<Arc<ServerState>>,
    BomJson(req): BomJson<ChatRequest>,
) -> Response {
    tracing::info!(input_len = req.input.len(), mode = ?req.mode, "chat request received");
    // v1.0.113 review N4: after deleting the last model, refuse with a real
    // "no model" error instead of silently dialling the default DeepSeek URL
    // with no key and surfacing a confusing 401.
    let force_mock = std::env::var("CLOSE_CODE_FORCE_MOCK")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !force_mock {
        // Only enforce this when a user config actually exists. Integration
        // tests and embedding callers inject providers directly and may have
        // no config.toml at all; `load_auto()` would then fall back to defaults
        // and wrongly reject a perfectly valid injected provider.
        if let Ok(cfg) = close_core::config::Config::load_user_config() {
            if !cfg.has_usable_provider() {
                // v3.0 R14-K: while the keychain is still being read — or after
                // it refused — "no model configured" is a false statement about a
                // machine that HAS a key, and it sent users off to re-enter one.
                match close_core::config::key_state() {
                    close_core::config::KeyState::Deferred => {
                        return error_response(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "keyring_pending",
                            "Reading the keychain... (up to 2 seconds on first launch). The window is ready; the key becomes available automatically as soon as it arrives, with no need to re-enter it.",
                        )
                    }
                    close_core::config::KeyState::Unavailable => {
                        return error_response(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "keyring_unavailable",
                            &close_core::config::key_state_note().unwrap_or_default(),
                        )
                    }
                    close_core::config::KeyState::Ready => {}
                }
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "no_model",
                    "No model is configured. Add one in Settings → Models.",
                );
            }
        }
    }
    if req.input.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "empty_input",
            "input must not be empty",
        );
    }

    let requested_session = req.session_id.as_deref().unwrap_or("").trim();
    if !requested_session.is_empty()
        && !state
            .db
            .list_sessions()
            .unwrap_or_default()
            .iter()
            .any(|s| s.id == requested_session)
    {
        return error_response(
            StatusCode::NOT_FOUND,
            "session_not_found",
            "the requested conversation no longer exists",
        );
    }
    // The send-time owner is authoritative. Falling back to the mutable global
    // slot is kept only for legacy clients that do not send session_id.
    //
    // v3.1.1 (smoke 8 / first-turn rendering): a brand-new app has no active
    // session yet. The response used to return session_id "" while the runtime
    // created the row asynchronously — every live frame then had no session to
    // belong to and the first reply stayed invisible until a reload. Create
    // (and make active) the row here so the id is real in the response and in
    // the broadcast events that follow.
    let session_id = if requested_session.is_empty() {
        let active = state.active_session_id();
        if active.is_empty() {
            let sid = uuid::Uuid::new_v4().to_string();
            let ts = crate::now_iso();
            if let Err(e) = state.db.create_session(&sid, "new", &ts) {
                tracing::error!(error = %e, "chat: create first session failed");
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    "could not create a conversation for this message",
                );
            }
            state.set_active_session(sid.clone());
            sid
        } else {
            active
        }
    } else {
        requested_session.to_string()
    };
    // v4.0.0 QA (B1): honor a client-supplied task id (echoed back so the page
    // can bind SSE frames before the HTTP response arrives). Validate it as a
    // bounded identifier; absent/old clients keep the server UUID.
    let task_id = req
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|t| {
            !t.is_empty()
                && t.len() <= 128
                && t.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        })
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    // v5.3.1 (T09): an `@session:<id>` mention carries a bounded, read-only,
    // untrusted snapshot of that local conversation into the turn. An unknown
    // id is left alone; the typed text is otherwise untouched.
    let mut chat_input = req.input;
    if chat_input.contains(close_core::session_reference::MENTION_PREFIX) {
        let sessions = state.db.list_sessions().unwrap_or_default();
        let db = &state.db;
        let (expanded, refs) = close_core::session_reference::expand_mentions(
            &chat_input,
            &close_core::session_reference::ReferenceOptions::default(),
            |id| {
                let row = sessions.iter().find(|s| s.id == id)?;
                let rows = db.list_messages(id).ok()?;
                let messages: Vec<(String, String)> = rows
                    .into_iter()
                    .filter(|r| r.role == "user" || r.role == "assistant")
                    .map(|r| (r.role, r.content))
                    .collect();
                Some((row.title.clone(), messages))
            },
        );
        if refs > 0 {
            tracing::info!(session_references = refs, "chat: expanded @session references");
            chat_input = expanded;
        }
    }
    // v5.3.1: a real user message starts a new Cruise chain (fresh guard:
    // continuation count, stall count and token budget restart).
    state.cruise_guard_reset(&session_id);
    let cmd = AgentCommand::Chat {
        task_id: task_id.clone(),
        session_id: session_id.clone(),
        input: chat_input,
        mode: req.mode,
        attachments: req.attachments,
        // The turn writes this one: it is the first time it is persisted.
        already_persisted: false,
    };

    // Non-blocking attempt to send; if the worker channel is closed, fail.
    if state.command_tx.send(cmd).is_err() {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "worker_down",
            "runtime worker unavailable",
        );
    }
    // Signal agent_busy asynchronously: the worker decides. To be safe, check
    // the current status quickly; the worker re-checks authority.
    let status = state.snapshot_clone().status;
    if status != "idle" && status != "completed" && status != "failed" && status != "cancelled" {
        // The worker will reject with agent_busy via an Error event; we still
        // acknowledge the request here (the worker is authoritative).
        tracing::warn!(task_id = %task_id, status = %status, "chat accepted while busy (worker will reject)");
    }

    Json(serde_json::json!({
        "ok": true,
        "task_id": task_id,
        "session_id": session_id,
    }))
    .into_response()
}

pub(super) async fn api_cancel(State(state): State<Arc<ServerState>>) -> Response {
    // v3.0.6 (I-09): concurrency is per conversation, so "is anything running?"
    // cannot be read from the single global snapshot. When conversation A
    // finished while B was still streaming, the snapshot said `completed` and
    // Stop answered 409 `no_active_task` for a task that was plainly running.
    if !state.any_turn_running() {
        return error_response(
            StatusCode::CONFLICT,
            "no_active_task",
            "no active task to cancel",
        );
    }
    tracing::info!("cancel requested");
    // v5.3.1: Stop pauses every running conversation's Cruise chain (the
    // mode stays on, the chain is resumable). Paused chains start no
    // automatic round, and a window that is not running a turn still syncs.
    for scope in state.running_scopes() {
        state.cruise_pause_on_stop(&scope);
    }
    // v3.0.6 (I-32): a failed send used to be swallowed, so "stop requested" was
    // reported for a worker that never heard it. The chat route answers 503
    // worker_down in exactly this situation; cancel does the same now.
    if state.command_tx.send(AgentCommand::Cancel).is_err() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "worker_down",
            "the runtime is not running; nothing can be cancelled",
        );
    }
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// POST /api/hanging/kill — kill all hanging (timed-out, unkilled) processes.
pub(super) async fn api_hanging_kill() -> Response {
    close_core::process_registry::kill_all_hanging();
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// v1.0.126: POST /api/approve — resolve the parked tool call.
///
/// Success is `{ok:true}` ONLY after the decision was delivered to the waiting
/// thread. An unknown id, a second click, or a dropped receiver is 409 with
/// `approval_not_found`: the UI must never show "approved" for a decision the
/// model did not receive (I2).
pub(super) async fn api_approve(Json(req): Json<crate::dto::ApprovalDecisionRequest>) -> Response {
    let decision = match req.decision.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" | "yes" => close_core::approval::Decision::Approve,
        "deny" | "denied" | "no" => close_core::approval::Decision::Deny,
        other => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_decision",
                &format!("decision must be \"approve\" or \"deny\", got {other:?}"),
            )
        }
    };
    let remember = req.remember.unwrap_or(false);
    match close_core::approval::resolve_with_remember(&req.approval_id, decision, remember) {
        Ok(()) => Json(crate::dto::ApiOk {
            ok: true,
            task_id: None,
        })
        .into_response(),
        Err(close_core::approval::ResolveError::NotFound)
        | Err(close_core::approval::ResolveError::ReceiverDropped) => error_response(
            StatusCode::CONFLICT,
            "approval_not_found",
            "this approval is no longer waiting: it was already answered, timed out, or the task ended. Do not show it as approved; ask the model to request it again.",
        ),
    }
}

/// P16: POST /api/ask — deliver the user's answer to a pending ask_user.
pub(super) async fn api_ask(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<crate::dto::AskAnswerRequest>,
) -> Response {
    // v3.0.6 (I-02): the map now holds the conversation alongside the sender.
    let parked = state.pending_asks.lock().remove(&req.ask_id);
    let tx = parked.map(|p| p.tx);
    match tx {
        // v1.0.126 (review §13 item 10): a dropped receiver used to be reported
        // as `ok: true` because `let _ = tx.send(...)` discarded SendError. The
        // user saw "sent"; the model got nothing. Fail loudly instead.
        Some(tx) => match tx.send(req.answer) {
            Ok(()) => Json(ApiOk {
                ok: true,
                task_id: None,
            })
            .into_response(),
            Err(_) => error_response(
                StatusCode::GONE,
                "ask_expired",
                "this question is no longer waiting for an answer",
            ),
        },
        None => error_response(
            StatusCode::NOT_FOUND,
            "ask_not_found",
            "ask request not found or expired",
        ),
    }
}

/// POST /api/undo —restore the filesystem state for a completed task
/// (optionally a single file when `path` is provided, P10 task 7).
pub(super) async fn api_undo(Json(req): Json<crate::dto::UndoRequest>) -> Response {
    let task_id = req.task_id.trim();
    if task_id.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_task_id",
            "task_id is required",
        );
    }
    // v3.0.11 (audit B3): task_id is a single path component. It is joined
    // straight into <data>/close_journal/<task_id>, so a value like "../evil"
    // made load_manifest/apply_undo read a manifest OUTSIDE the journal root
    // and restore/delete files from it. Same refusal as /api/preimage.
    if !is_task_id_component(task_id) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_task",
            "task must be a task id",
        );
    }
    // A task with no manifest is a 404; a manifest that exists but cannot be
    // applied (already undone, missing backup, IO error) is a conflict, not
    // "not found" — the menu must not tell the user the task doesn't exist.
    let manifest_path = close_core::journal::journal_dir(task_id).join("manifest.json");
    if !manifest_path.exists() {
        return error_response(
            StatusCode::NOT_FOUND,
            "undo_not_found",
            "no undo record for that task",
        );
    }
    let result = if let Some(p) = req.path {
        let p = p.trim();
        if p.is_empty() {
            close_core::journal::apply_undo(task_id)
        } else {
            close_core::journal::apply_undo_file(task_id, p)
        }
    } else {
        close_core::journal::apply_undo(task_id)
    };
    match result {
        Ok(summary) => {
            tracing::info!(task_id = %task_id, summary = %summary, "undo applied");
            Json(crate::dto::UndoResult { ok: true, summary }).into_response()
        }
        Err(e) => {
            tracing::warn!(task_id = %task_id, error = %e, "undo failed");
            error_response(StatusCode::CONFLICT, "undo_failed", &e.to_string())
        }
    }
}
