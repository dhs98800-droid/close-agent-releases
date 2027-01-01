use super::*;

/// v3.0 R20: the sentence a row shows when an action failed.
///
/// The reason code is what the pane branches on; this is the human
/// sentence for the same cause, so a row never shows a bare code.
pub(super) fn key_failure_sentence(kind: close_core::secrets::KeyFailureKind) -> &'static str {
    match kind {
        close_core::secrets::KeyFailureKind::Unauthorized => {
            "The keychain did not respond: it may still be locked, or this build has not been granted access yet. Unlock it and try again."
        }
        close_core::secrets::KeyFailureKind::Missing => {
            "This key is no longer in the keychain (the entry was deleted). Enter the key again and it will work."
        }
        close_core::secrets::KeyFailureKind::Unavailable => {
            "The keychain is temporarily unavailable. Try again in a moment, or enter the key again."
        }
    }
}

/// v4.2.1: the active profile that really serves requests, if it still exists.
fn active_profile_name(cfg: &close_core::config::Config) -> Option<String> {
    cfg.model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|n| cfg.profiles.iter().any(|p| p.name == *n))
}

/// v4.2.1: after a keyring action touched the active pair, keep `[model]`
/// mirrored on the profile's own slot so the two views cannot drift.
fn sync_active_mirror(cfg: &mut close_core::config::Config, written_slot: &str) {
    let Some(active) = active_profile_name(cfg) else {
        return;
    };
    let profile_slot = format!("profile:{active}");
    if written_slot != "model" && written_slot != profile_slot {
        return;
    }
    if let Some(p) = cfg.profiles.iter().find(|p| p.name == active).cloned() {
        if let Some(m) = cfg.model.as_mut() {
            m.mirror_profile(&p);
        }
    }
}

/// v3.0 R20: one slot, retried on its own.
///
/// The old button retried EVERY reference, so one broken entry cost the
/// user the whole list and the pane could only say "still broken". Here
/// one row is retried, and the answer is that row's new state — nothing
/// else on the page moves.
pub(super) async fn api_keyring_retry_slot(state: &Arc<ServerState>, slot: &str) -> Response {
    let cfg = match close_core::config::Config::load_user_config() {
        Ok(c) => c,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "keyring_config_failed",
                &format!("Cannot read the config file: {e}"),
            )
        }
    };
    let Some(reference) = cfg.slot_reference(slot) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_no_slot",
            &format!("No such model ({slot}); it may have been deleted."),
        );
    };
    // The human window, not the 1.5 s boot bound: the OS may be showing
    // an authorization sheet that only a person can answer.
    let read = tokio::task::spawn_blocking(move || {
        close_core::secrets::bounded_resolve(&reference, close_core::secrets::AUTHORIZE_TIMEOUT)
    })
    .await;
    match read {
        Ok(Ok(value)) => {
            // The value goes into the process cache, which is where every
            // reader looks first — so the model works on the next request.
            if let Some(reference) = cfg.slot_reference(slot) {
                close_core::secrets::cache_key(&reference, &value);
            }
            let _ = state.command_tx.send(AgentCommand::ReloadProviders);
            tracing::info!(
                target: "secrets",
                slot = %slot,
                "keychain answered on retry; this slot is usable again"
            );
            Json(serde_json::json!({
                "ok": true,
                "slot": slot,
                "state": "ok",
                "storage": "keychain",
                "reason": "",
                "message": "The keychain returned this key; the model is usable again.",
            }))
            .into_response()
        }
        Ok(Err(e)) => {
            let kind = close_core::secrets::classify_key_failure(&e);
            Json(serde_json::json!({
                "ok": false,
                "slot": slot,
                "state": kind.as_str(),
                "storage": "keychain",
                "reason": kind.as_str(),
                "message": key_failure_sentence(kind),
            }))
            .into_response()
        }
        Err(join) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "keyring_retry_task",
            &format!("The keychain retry thread exited abnormally: {join}"),
        ),
    }
}

/// v3.0 R20-B: write the key back into the keychain.
///
/// This is the second of the three ways out, and it is the one the pane
/// offers under "Enter it again". The user types the key, it goes into the
/// keychain, and the file keeps only the reference — the same promise
/// every other key already makes.
pub(super) async fn api_keyring_put(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<KeyringWrite>,
) -> Response {
    let slot = body.slot.trim().to_string();
    let key = body.key.trim().to_string();
    if slot.is_empty() || key.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_write_invalid",
            "To write a key back to the keychain, name the model and provide the full key.",
        );
    }
    // A masked echo (`sk-****abcd`) is never stored: it would destroy the
    // real key and leave the user with a key that fails auth.
    if key.contains('*') {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_write_masked",
            "This key is masked (it contains *); storing it in the keychain would destroy the real key. Enter the full key.",
        );
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !cfg.key_slot_ids().iter().any(|(id, _)| *id == slot) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_no_slot",
            &format!("No such model ({slot})."),
        );
    }
    // v4.2.1: the runtime dials the active profile, so refilling the legacy
    // "model" row must land on that profile's slot (and `[model]` mirrors it);
    // otherwise the user fixes the row and requests still carry the old key.
    let target_slot = if slot == "model" {
        active_profile_name(&cfg)
            .map(|a| format!("profile:{a}"))
            .unwrap_or_else(|| slot.clone())
    } else {
        slot.clone()
    };
    // 20 s: a human typed the key and is watching the row, and the OS may
    // be asking for permission that only they can give.
    let write = tokio::task::spawn_blocking({
        let (s, k) = (target_slot.clone(), key.clone());
        move || close_core::secrets::put_bounded(&s, &k, close_core::secrets::WRITE_TIMEOUT_HUMAN)
    })
    .await;
    let reference = match write {
        Ok(Ok(reference)) => reference,
        Ok(Err(e)) => {
            // A refusal is an OUTCOME, not a crash: the row says why, and
            // the key the user typed is simply not written anywhere.
            return Json(serde_json::json!({
                "ok": false,
                "slot": slot,
                "state": "unavailable",
                "storage": "keychain",
                "reason": "unavailable",
                "message": format!("The keychain did not accept this key: {e}"),
            }))
            .into_response();
        }
        Err(join) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "keyring_write_task",
                &format!("The keychain write thread exited abnormally: {join}"),
            )
        }
    };
    // The value goes into the process cache, which every reader checks
    // FIRST — so this model works on the very next request even while the
    // process-wide key state still says "unavailable" for the others.
    close_core::secrets::cache_key(&reference, &key);
    // v3.0.7: a write that WORKED leaves a line, so "did the key go in?" is a
    // question the log answers. The reference is logged; the value never is —
    // the same rule every other keychain line here follows.
    tracing::info!(
        target: "secrets",
        slot = %slot,
        reference = %reference,
        "key written back to the keychain; the file keeps only the reference"
    );
    // The file keeps only the reference from now on.
    cfg.set_slot_key(&target_slot, "", Some(reference));
    cfg.set_plaintext_choice(&target_slot, false);
    sync_active_mirror(&mut cfg, &target_slot);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    let warnings = match cfg.save_reporting(&path) {
        Ok(w) => w,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "keyring_write_save_failed",
                &format!("The key is in the keychain, but the config file could not be written: {e}"),
            )
        }
    };
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    Json(serde_json::json!({
        "ok": true,
        "slot": slot,
        "state": "ok",
        "storage": "keychain",
        "reason": "",
        "message": "The key was written back to the keychain; the model is usable again.",
        "warnings": warnings,
    }))
    .into_response()
}

/// v3.0 R20-B: keep the key in config.toml, IN PLAINTEXT, on purpose.
///
/// This is the LAST of the three ways out, and it is deliberately the
/// least convenient one: it needs the key typed again, it writes a secret
/// to the disk, and the pane says so before the click. It is never the
/// default, and the choice is remembered — a later save must not quietly
/// move the key back into the keychain.
pub(super) async fn api_keyring_plaintext(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<KeyringWrite>,
) -> Response {
    let slot = body.slot.trim().to_string();
    let key = body.key.trim().to_string();
    if slot.is_empty() || key.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_plaintext_invalid",
            "To store the key in plaintext, name the model and provide the full key.",
        );
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !cfg.key_slot_ids().iter().any(|(id, _)| *id == slot) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_no_slot",
            &format!("No such model ({slot})."),
        );
    }
    // The in-memory config holds the RESOLVED keys; writing that out would
    // put every key on the disk in plaintext. Start from the file's shape.
    cfg.strip_resolved_keys();
    let target_slot = if slot == "model" {
        active_profile_name(&cfg)
            .map(|a| format!("profile:{a}"))
            .unwrap_or_else(|| slot.clone())
    } else {
        slot.clone()
    };
    cfg.set_slot_key(&target_slot, &key, None);
    cfg.set_plaintext_choice(&target_slot, true);
    sync_active_mirror(&mut cfg, &target_slot);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save_plaintext(&path) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "keyring_plaintext_save_failed",
            &format!("Could not write the key into config.toml: {e}"),
        );
    }
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    Json(serde_json::json!({
        "ok": true,
        "slot": slot,
        "state": "plaintext",
        "storage": "plaintext",
        "reason": "",
        "message": "The key was written in plaintext to config.toml. You can move it back to the keychain at any time.",
    }))
    .into_response()
}

/// v3.0 R20-B: put a plaintext key BACK into the keychain.
///
/// The undo for "temporarily use local plaintext". The key is already on the disk, so this
/// is a MOVE, not a copy: the file ends up with a reference again and the
/// plaintext is gone.
pub(super) async fn api_keyring_reseal(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<KeyringWrite>,
) -> Response {
    let slot = body.slot.trim().to_string();
    if slot.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_reseal_invalid",
            "To move a key back to the keychain, name the model.",
        );
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(r) => return r,
    };
    cfg.strip_resolved_keys();
    // v4.2.1: for the active pair prefer the profile slot holding the plaintext
    // key; fall back to the requested slot when only it has one.
    let target_slot = if slot == "model" {
        if let Some(active) = active_profile_name(&cfg) {
            let profile_slot = format!("profile:{active}");
            if cfg.slot_plaintext(&profile_slot).is_some() {
                profile_slot
            } else {
                slot.clone()
            }
        } else {
            slot.clone()
        }
    } else {
        slot.clone()
    };
    let Some(plain) = cfg.slot_plaintext(&target_slot) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_reseal_nothing",
            &format!("This model ({slot}) has no plaintext key to move back to the keychain."),
        );
    };
    let write = tokio::task::spawn_blocking({
        let (s, k) = (target_slot.clone(), plain.clone());
        move || close_core::secrets::put_bounded(&s, &k, close_core::secrets::WRITE_TIMEOUT_HUMAN)
    })
    .await;
    let reference = match write {
        Ok(Ok(reference)) => reference,
        Ok(Err(e)) => {
            return Json(serde_json::json!({
                "ok": false,
                "slot": slot,
                "state": "unavailable",
                "storage": "plaintext",
                "reason": "unavailable",
                "message": format!("The keychain did not accept this key: {e}"),
            }))
            .into_response();
        }
        Err(join) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "keyring_reseal_task",
                &format!("The keychain write thread exited abnormally: {join}"),
            )
        }
    };
    // The value goes into the process cache, which every reader checks
    // FIRST — otherwise the model stays unusable while its key sits in the
    // keychain, which is the exact confusion this round is about.
    close_core::secrets::cache_key(&reference, &plain);
    cfg.set_slot_key(&target_slot, "", Some(reference));
    cfg.set_plaintext_choice(&target_slot, false);
    sync_active_mirror(&mut cfg, &target_slot);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save_reporting(&path) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "keyring_reseal_save_failed",
            &format!("The key is in the keychain, but the config file could not be written: {e}"),
        );
    }
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    Json(serde_json::json!({
        "ok": true,
        "slot": slot,
        "state": "ok",
        "storage": "keychain",
        "reason": "",
        "message": "The key was moved back to the keychain; config.toml no longer holds plaintext.",
    }))
    .into_response()
}

/// GET /api/settings —current model settings (api_key masked).
/// v3.0 R14-K: where the keychain stands right now, for Settings -> Security.
///
/// "reading" is a real, user-visible state — the window is up and the keys are
/// not back yet. It must never be rendered as "no key", which is what the app
/// did while the read still blocked the whole process.
pub(super) async fn api_keyring_status() -> Json<serde_json::Value> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    Json(serde_json::json!({
        "state": close_core::config::key_state().as_str(),
        "note": close_core::config::key_state_note(),
        "store": close_core::secrets::store_kind(),
        "persistent": close_core::secrets::store_is_persistent(),
        // v5.3.1: probed once per process. false = no keychain on this
        // machine (headless Linux without Secret Service); keys stay in
        // config.toml (mode 0600) and the migrate button is disabled.
        "available": close_core::secrets::store_available(),
        "key_errors": cfg.key_errors,
        // v3.0 R20: the STRUCTURED view of the same facts. The pane
        // renders one row per slot from this, not from the sentences.
        "key_slots": cfg.key_slots,
    }))
}

/// v3.0 R14-K: move the plaintext keys into the keychain — ONLY when the user
/// clicks it.
///
/// spawn_blocking + a 90 s ceiling: the OS shows an authorization prompt that
/// only a human can answer, and the settings pane shows "waiting for system authorization" while
/// this is in flight. A temporary store is refused up front, because moving a
/// key into it would replace a working plaintext key with a reference that dies
/// at exit.
pub(super) async fn api_keyring_migrate(State(state): State<Arc<ServerState>>) -> Response {
    if !close_core::secrets::store_is_persistent() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "keyring_ephemeral",
            "The current key store is temporary (CLOSE_CODE_KEYRING=memory) and nothing survives process exit: migrating would replace the key with a reference that cannot be read back. Refused; config.toml is unchanged and the key is still in plaintext.",
        );
    }
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    let work_path = path.clone();
    let work =
        tokio::task::spawn_blocking(move || close_core::secrets::migrate_config_file(&work_path));
    match tokio::time::timeout(Duration::from_secs(90), work).await {
        Ok(Ok(Ok(report))) => {
            let prewarm = match tokio::task::spawn_blocking(close_core::config::prewarm_key_refs).await {
                Ok(p) => p,
                Err(e) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "keyring_prewarm_task",
                        &format!("Migration was written, but the following keychain prewarm thread exited abnormally: {e}. Restart the app." ),
                    )
                }
            };
            if prewarm.resolved > 0 {
                let _ = state.command_tx.send(AgentCommand::ReloadProviders);
            }
            // v3.0 R20: the migration moved every plaintext key into the
            // keychain, so the "keep it in plaintext" choices are stale
            // now. Leaving them would keep the settings page saying
            // "plaintext storage" for keys that are in the keychain.
            if let Ok(mut cfg) = close_core::config::Config::load_for_write() {
                if !cfg.keyring.plaintext.is_empty() {
                    cfg.keyring.plaintext.clear();
                    // The file keeps the references; only the resolved
                    // values are dropped, so nothing is written in the clear.
                    cfg.strip_resolved_keys();
                    let _ = cfg.save_plaintext(&path);
                }
            }
            Json(serde_json::json!({
                "ok": true,
                "moved": report.moved.iter().map(|m| m.id.clone()).collect::<Vec<String>>(),
                "backup": report.backup.as_ref().map(|p| p.display().to_string()),
                "lines": report.lines,
                "state": prewarm.state.as_str(),
                "failures": prewarm.failures,
            }))
            .into_response()
        }
        Ok(Ok(Err(e))) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "keyring_migrate_failed",
            &format!("Migration failed; config.toml was not changed: {e}"),
        ),
        Ok(Err(join)) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "keyring_migrate_task",
            &format!("The migration thread exited abnormally: {join}"),
        ),
        Err(_) => error_response(
            StatusCode::GATEWAY_TIMEOUT,
            "keyring_migrate_timeout",
            "System authorization did not return within 90 seconds. Stopped waiting; config.toml was not changed. Click Allow in the system dialog and try again.",
        ),
    }
}

/// v3.0 R14-K: the one-click recovery for State M (keys only in the keychain,
/// keychain locked). Same bounded prewarm the boot runs; on success the provider
/// registry is rebuilt so the first request after unlocking succeeds.
pub(super) async fn api_keyring_retry(
    State(state): State<Arc<ServerState>>,
    body: Option<Json<KeyringAction>>,
) -> Response {
    // v3.0 R20: a body that names a slot retries THAT slot and nothing
    // else, so one broken entry does not cost the user the whole list.
    // No body (or an empty slot) keeps the old behaviour: every
    // reference, one shared budget.
    if let Some(Json(action)) = &body {
        let slot = action.slot.trim();
        if !slot.is_empty() {
            return api_keyring_retry_slot(&state, slot).await;
        }
    }
    // v3.0 R17-D: the button gets a HUMAN window (one total budget), not the
    // 1.5 s boot bound. With an ad-hoc signature the Keychain prompts once per
    // item after every rebuild; a 1.5 s deadline answered none of them and threw
    // the grants away, so "Retry keychain" could never succeed on a fresh build.
    let prewarm = match tokio::task::spawn_blocking(|| {
        close_core::config::prewarm_key_refs_with_timeout(close_core::secrets::AUTHORIZE_TIMEOUT)
    })
    .await
    {
        Ok(p) => p,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "keyring_prewarm_task",
                &format!("The keychain prewarm thread exited abnormally: {e}"),
            )
        }
    };
    if prewarm.resolved > 0 {
        let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    }
    // v3.0.7: the button’s own outcome, in the log: how many of how many.
    tracing::info!(
        target: "secrets",
        resolved = prewarm.resolved,
        references = prewarm.references,
        "keychain retry finished"
    );
    Json(serde_json::json!({
        "ok": prewarm.is_ready(),
        "state": prewarm.state.as_str(),
        "note": close_core::config::key_state_note(),
        "references": prewarm.references,
        "resolved": prewarm.resolved,
        "failures": prewarm.failures,
    }))
    .into_response()
}

pub(super) async fn api_settings_get() -> Json<crate::dto::SettingsView> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let m = resolve_model(&cfg);
    let autonomy = m.autonomy_level.as_str().to_string();
    // P34 fix: when the runtime actually uses a named profile (active_profile),
    // echo the PROFILE's base_url/model so the settings page reflects what the
    // agent really dials. Previously the page showed the bare [model] block
    // while the runtime used the profile — editing "current" settings then
    // appeared to have no effect / attributed the wrong vendor.
    let active_profile = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|n| cfg.profiles.iter().any(|p| &p.name == n));
    let (echo_base, echo_model, echo_key) = if let Some(active) = &active_profile {
        if let Some(p) = cfg.profiles.iter().find(|p| &p.name == active) {
            (
                p.base_url.clone(),
                p.model.clone(),
                crate::dto::mask_api_key(&p.api_key),
            )
        } else {
            (
                m.base_url.clone(),
                m.model_name.clone(),
                crate::dto::mask_api_key(&m.api_key),
            )
        }
    } else {
        (
            m.base_url.clone(),
            m.model_name.clone(),
            crate::dto::mask_api_key(&m.api_key),
        )
    };
    // v1.0.60 (Bug-1): echo the EFFECTIVE vision value used by the runtime
    // (`profile.vision || [model].vision_enabled`) and where it came from, so the
    // settings checkbox reflects what actually happens, not the bare [model] bit.
    let active_prof = active_profile
        .as_ref()
        .and_then(|n| cfg.profiles.iter().find(|p| &p.name == n));
    let profile_vision = active_prof.map(|p| p.vision).unwrap_or(false);
    let model_vision = m.vision_enabled;
    let effective_vision = profile_vision || model_vision;
    let vision_source = if profile_vision && model_vision {
        "both"
    } else if profile_vision {
        "profile"
    } else if model_vision {
        "user"
    } else {
        "off"
    };
    // v4.0.2: video/audio capabilities follow the exact same OR + source rule
    // as vision (profile.<flag> || [model].<flag>_enabled).
    let profile_video = active_prof.map(|p| p.video).unwrap_or(false);
    let effective_video = profile_video || m.video_enabled;
    let video_source = if profile_video && m.video_enabled {
        "both"
    } else if profile_video {
        "profile"
    } else if m.video_enabled {
        "user"
    } else {
        "off"
    };
    let profile_audio = active_prof.map(|p| p.audio).unwrap_or(false);
    let effective_audio = profile_audio || m.audio_enabled;
    let audio_source = if profile_audio && m.audio_enabled {
        "both"
    } else if profile_audio {
        "profile"
    } else if m.audio_enabled {
        "user"
    } else {
        "off"
    };
    let effective_wire = active_profile
        .as_ref()
        .and_then(|n| cfg.profiles.iter().find(|p| &p.name == n))
        .map(|p| close_core::providers::ApiWire::normalize(&p.wire_api))
        .unwrap_or_else(|| close_core::providers::ApiWire::normalize(&m.wire_api));
    // v3.0.6: read the trust anchors once — the pane shows a count and a prefix,
    // never the key itself.
    let update_keys = close_core::update::trusted_key_summary();
    // v3.0.6: what the probe measured for the endpoint this settings page is
    // about. No probe is started here — a settings read must stay free; the
    // cached verdict (or "unprobed") is all the pane needs.
    let capability = {
        let (base, model_id) = active_profile
            .as_ref()
            .and_then(|n| cfg.profiles.iter().find(|p| &p.name == n))
            .map(|p| (p.base_url.clone(), p.model.clone()))
            .unwrap_or_else(|| (m.base_url.clone(), m.model_name.clone()));
        crate::dto::CapabilityView::from_caps(
            close_core::capability::cached(&base, &model_id).as_ref(),
        )
    };
    // v3.1.1 (G04): the first-run wizard opens when no provider is usable.
    // Computed BEFORE the view moves `cfg` fields, from the same config the
    // runtime will use.
    let needs_setup = !cfg.has_usable_provider();
    // v3.2: honest sandbox capability/backend/enforcement, project trust and
    // the trust-aware permission preset catalog — the same snapshot the CLI
    // and /api/sandbox/status read.
    let sb_workspace = status_workspace(&cfg);
    let sb_status = close_core::sandbox_status::status_for(&cfg.tools, &sb_workspace);
    Json(crate::dto::SettingsView {
        // v3.0 R13-A/B: the outbound tier, the allow list, the boundary text and
        // any keychain problem, all in the one payload the pane already reads.
        net_mode: cfg.net.mode().as_str().to_string(),
        net_allow: cfg.net.allow.clone(),
        egress_limits: close_core::net::EGRESS_LIMITS.to_string(),
        key_errors: cfg.key_errors.clone(),
        // v3.0 R20: the structured slots the pane renders. The sentences
        // in key_errors stay for the log and for anything else that wants
        // the raw text.
        key_slots: cfg
            .key_slots
            .iter()
            .map(|s| crate::dto::KeySlotView {
                id: s.id.clone(),
                label: s.label.clone(),
                state: s.state.clone(),
                storage: s.storage.clone(),
                reason: s.reason.clone(),
                plaintext_by_choice: s.plaintext_by_choice,
            })
            .collect(),
        keyring_store: close_core::secrets::store_kind().to_string(),
        config_error: close_core::config::Config::last_load_error().unwrap_or_default(),
        base_url: echo_base,
        api_key_masked: echo_key,
        model: echo_model,
        vision_enabled: effective_vision,
        vision_source: vision_source.to_string(),
        video_enabled: effective_video,
        video_source: video_source.to_string(),
        audio_enabled: effective_audio,
        audio_source: audio_source.to_string(),
        autonomy_level: autonomy,
        trust_mode: m.trust_mode,
        theme: m.theme,
        allowlist: m.allowlist,
        cap_cloud: m.cap_cloud,
        cap_local: m.cap_local,
        workspace: cfg
            .tools
            .allowed_dirs
            .first()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        data_dir: close_core::journal::data_root()
            .to_string_lossy()
            .to_string(),
        python_path: m.python_path.clone().unwrap_or_default(),
        max_tokens: m.max_tokens,
        confirm_timeout_secs: m.confirm_timeout_secs,
        // v1.0.61: 0 = unlimited (the UI's blank field). Never echo the legacy
        // 500/10000 pseudo-defaults, which made "unlimited" look finite.
        max_steps: m.max_steps.unwrap_or(0),
        search_endpoint: cfg.tools.search_endpoint.clone().unwrap_or_default(),
        search_provider: cfg.tools.search_provider.clone(),
        search_key: crate::dto::mask_api_key(&cfg.tools.search_key),
        search_url: cfg.tools.search_url.clone(),
        search_endpoints: cfg.tools.search_endpoints.clone(),
        context_window: cfg.context_window(),
        context_window_source: cfg.context_window_with_source().1.as_str().to_string(),
        capability,
        sounds_enabled: cfg.tools.sounds_enabled,
        // v3.0.5 (B-14): the task-list FAB. The panel is resident, so this is
        // the ONLY thing that can hide it.
        todo_fab_enabled: cfg.tools.todo_fab_enabled,
        // v3.0.6: the automatic-update switch, its cadence, its source, and
        // how many trust anchors are in force — everything the pane needs to
        // show the real posture without ever echoing a key.
        update_enabled: cfg.update.enabled,
        update_check_hours: cfg.update.interval_hours(),
        update_source: cfg.update.source_label(),
        update_trusted_keys: update_keys.0,
        update_key_prefix: update_keys.1,
        sandbox: cfg.tools.sandbox.clone(),
        sandbox_capability: sb_status.capability.clone(),
        sandbox_runner: sb_status.runner.clone().unwrap_or_default(),
        sandbox_enforcement: sb_status.enforcement.clone().unwrap_or_default(),
        sandbox_detail: sb_status.detail.clone(),
        sandbox_trust: sb_status.trust.clone(),
        permission_presets: sb_status.catalog.options.clone(),
        default_preset: sb_status.catalog.default_preset.clone(),
        current_preset: sb_status.current_preset.clone(),
        approval_policy: sb_status.approval_policy.clone(),
        sandbox_downgrade: sb_status
            .downgrade
            .as_ref()
            .map(|d| d.message.clone())
            .unwrap_or_default(),
        sandbox_workspace: sb_status.workspace.clone(),
        rust_toolchain: close_core::tools::rust_toolchain_available(),
        wire_api: effective_wire,
        // v1.0.126: the configured tier, the EFFECTIVE tier, and where the
        // effective one came from. `auto` is not a fourth tier: it is the
        // absence of an explicit choice, and the UI must explain the
        // derivation (e.g. "follow sandbox: workspace => effective smart").
        intercept: if cfg.tools.intercept.trim().is_empty() {
            "auto".to_string()
        } else {
            cfg.tools.intercept.trim().to_ascii_lowercase()
        },
        intercept_effective: intercept_effective(&cfg).as_str().to_string(),
        intercept_source: intercept_source(&cfg).to_string(),
        judge_enabled: cfg.tools.judge_enabled,
        risk_classes: close_core::safety::RISK_CLASSES
            .iter()
            .map(|c| crate::dto::RiskClassView {
                id: c.id.to_string(),
                label: c.label.to_string(),
            })
            .collect(),
        approval_timeout_secs: cfg.tools.approval_timeout_secs,
        // v3.0.6: the judge deadline, echoed so the pane shows what is in force.
        judge_timeout_ms: cfg.tools.judge_timeout_ms,
        // v3.0.3 F1: the turn ceiling, echoed so the pane shows what is in force.
        max_turn_secs: cfg.tools.max_turn_secs,
        needs_setup,
    })
}

/// v1.2.0: GET /api/advisor — everything the settings pane needs to render the
/// advisor switcher: the current choice, the profiles it may point at, and the
/// two facts that make a choice invalid (same model as the worker, or a profile
/// that does not exist).
pub(super) async fn api_advisor_get() -> Json<serde_json::Value> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let a = &cfg.advisor;
    let worker = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|n| cfg.profiles.iter().any(|p| &p.name == n))
        .or_else(|| cfg.profiles.first().map(|p| p.name.clone()))
        .unwrap_or_default();
    let worker_model_id = cfg
        .profiles
        .iter()
        .find(|p| p.name == worker)
        .map(|p| p.model.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| cfg.model.as_ref().map(|m| m.model_name.clone()))
        .unwrap_or_default();
    let profiles: Vec<serde_json::Value> = cfg
        .profiles
        .iter()
        .map(|p| {
            serde_json::json!({
                "name": p.name,
                "model": p.model,
                "vendor": p.vendor,
                "base_url": p.base_url,
                "is_worker": p.name == worker,
                // v3.0.5 (B-16): a different profile that carries the worker's
                // MODEL is the same self-review. The pane greys it out too.
                "is_worker_model": !p.model.trim().is_empty()
                    && !worker_model_id.trim().is_empty()
                    && p.model.trim().eq_ignore_ascii_case(worker_model_id.trim()),
            })
        })
        .collect();
    let chosen = cfg.profiles.iter().find(|p| p.name == a.profile);
    // v3.0.5 (B-16): the worker and the advisor have the SAME scope now, so
    // the two facts that make a choice invalid are checked against the real
    // models: the same PROFILE, or a different profile that carries the same
    // MODEL id (a self-review under another name).
    let worker_model = cfg
        .profiles
        .iter()
        .find(|p| p.name == worker)
        .map(|p| p.model.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| cfg.model.as_ref().map(|m| m.model_name.clone()))
        .unwrap_or_default();
    let same_model = chosen
        .map(|p| {
            !p.model.trim().is_empty()
                && !worker_model.trim().is_empty()
                && p.model.trim().eq_ignore_ascii_case(worker_model.trim())
        })
        .unwrap_or(false);
    let warning = if !a.profile.trim().is_empty() && chosen.is_none() {
        "profile_missing"
    } else if !worker.is_empty() && a.profile == worker {
        "same_as_worker"
    } else if same_model {
        "same_model_as_worker"
    } else {
        ""
    };
    Json(serde_json::json!({
        "enabled": a.enabled,
        "profile": a.profile,
        "mode": a.mode.as_str(),
        "max_per_turn": a.budget(),
        "every_steps": a.interval(),
        "worker_profile": worker,
        "worker_model": worker_model,
        "profiles": profiles,
        "chosen_model": chosen.map(|p| p.model.clone()).unwrap_or_default(),
        "usable": a.is_usable() && warning.is_empty(),
        "warning": warning,
    }))
}

/// v1.2.0: POST /api/advisor — switch the advisor from the GUI. This is the
/// write path the settings pane uses; it never touches [model], so picking an
/// advisor cannot move the worker onto another model.
pub(super) async fn api_advisor_post(Json(req): Json<serde_json::Value>) -> Response {
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if let Some(v) = req.get("enabled").and_then(|v| v.as_bool()) {
        cfg.advisor.enabled = v;
    }
    if let Some(p) = req.get("profile").and_then(|v| v.as_str()) {
        cfg.advisor.profile = p.trim().to_string();
        // Turning a profile on implies enabling; clearing it implies off. A
        // pane that leaves the toggle untouched must still do what the user
        // meant by picking a model.
        if !cfg.advisor.profile.is_empty() && req.get("enabled").is_none() {
            cfg.advisor.enabled = true;
        }
    }
    if let Some(m) = req.get("mode").and_then(|v| v.as_str()) {
        cfg.advisor.mode = close_core::advisor::AdvisorMode::parse(m);
    }
    if let Some(n) = req.get("max_per_turn").and_then(|v| v.as_u64()) {
        cfg.advisor.max_per_turn = (n as usize).min(12);
    }
    if let Some(n) = req.get("every_steps").and_then(|v| v.as_u64()) {
        cfg.advisor.every_steps = (n as usize).max(2);
    }
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save(&path) {
        tracing::error!(error = %e, "failed to save advisor settings");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "failed to save advisor settings",
        );
    }
    tracing::info!(profile = %cfg.advisor.profile, enabled = cfg.advisor.enabled, "advisor updated");
    Json(crate::dto::ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// POST /api/settings —update model settings and persist to config.toml.
/// Empty api_key means "keep the current key".
pub(super) async fn api_settings_post(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<crate::dto::SettingsUpdate>,
) -> Response {
    // v3.0.11 (audit P2-10): the Settings pane shows the key as `sk-****abcd`.
    // A legacy client echoing that placeholder back used to store the MASKED
    // string as the real key (destroying auth) while the keyring/profile paths
    // already refused it. Refuse it here with a readable 400 and write nothing.
    if req.api_key.contains('*') {
        return error_response(
            StatusCode::BAD_REQUEST,
            "api_key_masked",
            "the API key looks masked (contains *); send the full key, or leave it blank to keep the current one",
        );
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    // Keep the current effective key as the base so an empty POST field doesn't
    // wipe it.
    let current = resolve_model(&cfg);
    let mut model = current.clone();
    let active_profile = cfg.model.as_ref().and_then(|m| m.active_profile.clone());

    if !req.base_url.trim().is_empty() {
        model.base_url = req.base_url.trim().to_string();
    }
    if !req.api_key.trim().is_empty() {
        model.api_key = req.api_key.trim().to_string();
        // v4.2.1: an explicit new key must replace the old reference too, or
        // the next seal writes the new key into the old slot while the file
        // still names a different one.
        model.api_key_ref = None;
    }
    if !req.model.trim().is_empty() {
        model.model_name = req.model.trim().to_string();
    }
    if let Some(v) = req.vision_enabled {
        model.vision_enabled = v;
    }
    if let Some(v) = req.video_enabled {
        model.video_enabled = v;
    }
    if let Some(v) = req.audio_enabled {
        model.audio_enabled = v;
    }
    if let Some(lvl) = req.autonomy_level {
        let parsed = match lvl.as_str() {
            "cautious" => close_core::config::AutonomyLevel::Cautious,
            "full" => close_core::config::AutonomyLevel::Full,
            _ => close_core::config::AutonomyLevel::Balanced,
        };
        model.autonomy_level = parsed;
    }
    if let Some(t) = req.trust_mode {
        model.trust_mode = t;
    }
    if let Some(theme) = req.theme {
        // v1.0.113: the GUI now ships a real dark appearance ("auto" follows
        // the macOS system setting). "glass"/legacy values normalise to light.
        if matches!(theme.as_str(), "light" | "cli" | "dark" | "auto") {
            model.theme = theme;
        }
    }
    if let Some(w) = req.wire_api.as_deref() {
        model.wire_api = close_core::providers::ApiWire::normalize(w);
    }
    // v1.0.57: 0 = unlimited (stored as Some(0)); the UI sends it when the field
    // is left blank. A positive value is the explicit cap. `null`/absent leaves
    // the current setting unchanged.
    if let Some(t) = req.max_tokens {
        // v1.0.110: user-facing output budget. Clamped, because below ~1k the
        // model cannot both think and answer, and above 128k is a cost trap.
        model.max_tokens = t.clamp(1_024, 131_072);
    }
    if let Some(c) = req.cap_cloud {
        model.cap_cloud = Some(c);
    }
    if let Some(c) = req.cap_local {
        model.cap_local = Some(c);
    }
    if let Some(w) = req.workspace {
        if w.trim().is_empty() {
            // Empty workspace clears the setting (revert to process default).
            cfg.tools.allowed_dirs = Vec::new();
        } else {
            let dir = std::path::PathBuf::from(w.trim());
            // Convert to absolute path for consistency
            let abs_dir = if dir.is_relative() {
                std::env::current_dir().unwrap_or_default().join(dir)
            } else {
                dir
            };
            // v3.0.6 (I-41): the workspace becomes the agent's cwd AND its
            // allowed-dir list, i.e. the whole sandbox story hangs off it. It is
            // now validated instead of stored: "/" (or a home directory) turned
            // the sandbox into "the entire disk", and a path that does not exist
            // was accepted silently, so the next turn worked nowhere.
            let resolved = close_core::path_policy::resolve_real(&abs_dir);
            if !resolved.is_dir() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_workspace",
                    "the workspace must be an existing directory",
                );
            }
            if resolved.parent().is_none() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_workspace",
                    "the filesystem root cannot be the workspace",
                );
            }
            if close_core::path_policy::is_refused(&resolved) {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_workspace",
                    "that path is not allowed as a workspace",
                );
            }
            cfg.tools.allowed_dirs = vec![resolved];
        }
    }
    if let Some(py) = req.python_path {
        model.python_path = if py.trim().is_empty() {
            None
        } else {
            Some(py.trim().to_string())
        };
    }
    if let Some(t) = req.confirm_timeout_secs {
        model.confirm_timeout_secs = t;
    }
    if let Some(s) = req.max_steps {
        model.max_steps = if s == 0 { None } else { Some(s) };
    }
    if let Some(ep) = req.search_endpoint {
        cfg.tools.search_endpoint = if ep.trim().is_empty() {
            None
        } else {
            Some(ep.trim().to_string())
        };
    }
    if let Some(sp) = req.search_provider {
        cfg.tools.search_provider = sp.trim().to_string();
    }
    if let Some(sk) = req.search_key {
        if !sk.trim().is_empty() {
            cfg.tools.search_key = sk.trim().to_string();
        }
    }
    if let Some(su) = req.search_url {
        cfg.tools.search_url = su.trim().to_string();
    }
    if let Some(list) = req.search_endpoints {
        cfg.tools.search_endpoints = list
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(snd) = req.sounds_enabled {
        cfg.tools.sounds_enabled = snd;
    }
    // v3.0.5 (B-14): the task-list FAB switch. Off means the panel never
    // appears again; on (the default) it is resident and a finished turn
    // does not take it away.
    if let Some(fab) = req.todo_fab_enabled {
        cfg.tools.todo_fab_enabled = fab;
    }
    // v3.0.6: automatic updates. The same validator the CLI uses, so a value
    // `close settings set` refuses is refused here too, as a readable 400 that
    // names the field — never a silent clamp and never a half-written file.
    if let Some(on) = req.update_enabled {
        cfg.update.enabled = on;
    }
    if let Some(raw) = req.update_check_hours.as_ref() {
        let text = match raw {
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null => String::new(),
            other => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_update_check_hours",
                    &format!("update-check-hours needs whole hours (got {other}); 0 = the default"),
                )
            }
        };
        if let Err(message) =
            close_core::update::apply_setting(&mut cfg.update, "update-check-hours", &text)
        {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_update_check_hours",
                &message,
            );
        }
    }
    if let Some(src) = req.update_source.as_deref() {
        if let Err(message) =
            close_core::update::apply_setting(&mut cfg.update, "update-source", src)
        {
            return error_response(StatusCode::BAD_REQUEST, "invalid_update_source", &message);
        }
    }
    // An empty field means "keep the current trust anchors": the pane shows a
    // count, never the key, so it cannot echo a value back on save.
    if let Some(pk) = req.update_pubkey.as_deref() {
        if !pk.trim().is_empty() {
            if let Err(message) =
                close_core::update::apply_setting(&mut cfg.update, "update-pubkey", pk)
            {
                return error_response(StatusCode::BAD_REQUEST, "invalid_update_pubkey", &message);
            }
        }
    }
    if let Some(v) = req.intercept.as_deref() {
        // v1.0.126: only the four documented values. An unknown value is
        // normalised to `smart` BEFORE it is stored — never to `off` — so a
        // typo cannot disable the gate, and the file never records a value the
        // tier parser would silently reinterpret.
        let v = v.trim().to_ascii_lowercase();
        cfg.tools.intercept = match v.as_str() {
            "" | "auto" => "auto".to_string(),
            "smart" => "smart".to_string(),
            "block" => "block".to_string(),
            "off" => "off".to_string(),
            _ => "smart".to_string(),
        };
    }
    if let Some(v) = req.judge_enabled {
        cfg.tools.judge_enabled = v;
    }
    if let Some(v) = req.approval_timeout_secs {
        cfg.tools.approval_timeout_secs = v;
    }
    // v3.0.6: the judge deadline. Validated, never clamped: 0 means "the
    // documented default", 1..=60000 is an explicit choice, anything else is a
    // readable 400 and the file is not touched.
    if let Some(raw) = req.judge_timeout_ms.as_ref() {
        match parse_judge_timeout_value(raw) {
            Ok(ms) => cfg.tools.judge_timeout_ms = ms,
            Err(message) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_judge_timeout_ms",
                    &message,
                )
            }
        }
    }
    // v3.0.3 F1: the per-turn wall clock. Validated here, never clamped: a
    // negative and a word are a readable 400, and the file is not touched (the
    // save happens at the end of this handler). v5.3.1: the old 24-hour cap is
    // gone, so any whole number of seconds is accepted.
    if let Some(raw) = req.max_turn_secs.as_ref() {
        match parse_max_turn_secs_value(raw) {
            Ok(secs) => cfg.tools.max_turn_secs = secs,
            Err(message) => {
                return error_response(StatusCode::BAD_REQUEST, "invalid_max_turn_secs", &message)
            }
        }
    }
    if let Some(sb) = req.sandbox.as_deref() {
        // Only the three documented tiers; `parse` maps anything else to
        // `workspace`, so a typo can never disable the sandbox.
        cfg.tools.sandbox = close_core::sandbox::SandboxMode::parse(sb)
            .as_str()
            .to_string();
        // Apply immediately: the next tool call must already be confined by the
        // tier the user just picked (the provider reload also does this, but a
        // save without a provider change must not leave the old tier running).
        cfg.tools.apply_sandbox_runtime();
    }
    if let Some(ap) = req.approval_policy.as_deref() {
        // v3.2: unknown values fall back to "ask" — a typo must never disable
        // approval prompts.
        let parsed = close_core::permissions::ApprovalPolicy::parse(ap)
            .unwrap_or(close_core::permissions::ApprovalPolicy::Ask);
        cfg.tools.approval_policy = parsed.as_str().to_string();
        cfg.tools.apply_sandbox_runtime();
    }

    // P34 fix: keep the active profile in sync with the settings page. The
    // settings form edits the model the user is CURRENTLY using; if that is a
    // named profile (active_profile), update that profile's base_url/model/api_key too.
    // Otherwise the UI shows DeepSeek (settings) but the runtime still dials
    // the old profile's vendor — the "DeepSeek categorized under GLM" symptom.
    if let Some(active) = active_profile {
        if let Some(prof) = cfg.profiles.iter_mut().find(|p| p.name == active) {
            if !req.base_url.trim().is_empty() {
                prof.base_url = req.base_url.trim().to_string();
            }
            if !req.model.trim().is_empty() {
                prof.model = req.model.trim().to_string();
            }
            // v4.2.1: ONLY an explicit key in this request may change the
            // active profile's credential. The old check used `model.api_key`,
            // which is the [model] copy — so a plain Settings save re-sealed the
            // stale `keyring:model` value into the profile the user had just
            // given a new key. Empty means "keep this profile's slot".
            let explicit_key = req.api_key.trim();
            if !explicit_key.is_empty()
                && close_core::config::same_endpoint(&prof.base_url, &model.base_url)
            {
                prof.api_key = explicit_key.to_string();
                prof.api_key_ref = None;
            }
            // v1.0.60 (Bug-1): sync the vision toggle into the active profile too.
            // The runtime computes `profile.vision || [model].vision_enabled`, so
            // writing only [model] left a profile's `vision=true` un-turn-off-able.
            // Saving both keeps the OR value == the checkbox, and unchecking now
            // really disables image sending for the active profile.
            if let Some(v) = req.vision_enabled {
                prof.vision = v;
            }
            if let Some(v) = req.video_enabled {
                prof.video = v;
            }
            if let Some(v) = req.audio_enabled {
                prof.audio = v;
            }
            if let Some(w) = req.wire_api.as_deref() {
                prof.wire_api = close_core::providers::ApiWire::normalize(w);
            }
        }
        // v4.2.1: [model] mirrors the active profile (single credential source)
        // after all updates, so the two sections cannot disagree on disk.
        if let Some(p) = cfg.profiles.iter().find(|p| p.name == active).cloned() {
            model.mirror_profile(&p);
        }
    }
    cfg.model = Some(model.clone());
    // v3.0 R13-A: the outbound tier. Saved like every other safety setting, and
    // installed into the running process immediately — a user who switches to
    // strict to see what happens must not have to restart to find out.
    if let Some(mode) = req.net_mode.as_deref() {
        let parsed = close_core::net::NetMode::parse(mode);
        cfg.net.mode = parsed.as_str().to_string();
    }
    if let Some(allow) = req.net_allow.as_ref() {
        cfg.net.allow = allow
            .iter()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .collect();
    }
    cfg.install_net_policy();
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    // v3.0 R17-B: bounded seal. A keychain timeout keeps the plaintext and the
    // save still succeeds; the warning is returned so the pane can show it.
    let warnings = match cfg.save_reporting(&path) {
        Ok(w) => w,
        Err(e) => {
            tracing::error!(error = %e, "failed to save settings");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "failed to save settings",
            );
        }
    };
    tracing::info!(
        model = %model.model_name,
        vision = model.vision_enabled,
        autonomy = %model.autonomy_level.as_str(),
        "settings updated"
    );
    // P27: hot-reload the provider registry so the new model/base_url takes
    // effect on the very next turn without restarting the app.
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    Json(serde_json::json!({ "ok": true, "warnings": warnings })).into_response()
}

/// The ONE model every conversation runs (v3.0.5 B-16).
///
/// Both /api/profiles handlers and the reasoning header read this, so the top
/// bar cannot show one model while the runtime dials another. It reads the
/// GLOBAL active profile and nothing else: a session binding is a leftover from
/// an older version and no longer decides anything (it is cleared on the next
/// model switch).
pub(super) fn global_active_profile(cfg: &close_core::config::Config) -> String {
    let exists = |n: &str| cfg.profiles.iter().any(|p| p.name == n);
    cfg.model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|p| exists(p))
        .unwrap_or_default()
}

/// The model ID behind [`global_active_profile`], or the legacy [model] name.
///
/// P31: the top-bar / composer chip shows a concrete model ("deepseek-chat")
/// rather than a bare "default model". Same precedence as the resolver above:
/// the active profile first, then the legacy [model].model_name section.
pub(super) fn global_active_model(
    cfg: &close_core::config::Config,
    profiles: &[close_core::config::ModelProfile],
    active: &str,
) -> String {
    if !active.is_empty() {
        if let Some(model) = profiles
            .iter()
            .find(|p| p.name == active)
            .map(|p| p.model.clone())
            .filter(|m| !m.is_empty())
        {
            return model;
        }
    }
    cfg.model
        .as_ref()
        .map(|m| m.model_name.clone())
        .unwrap_or_default()
}

/// P13 task 7: GET /api/profiles — list model profiles + the active one.
pub(super) async fn api_profiles_get(State(_state): State<Arc<ServerState>>) -> Response {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let mut profiles = cfg.profiles.clone();
    // P27: never hand the full API key to the frontend (mirror /api/settings).
    for p in &mut profiles {
        p.api_key = crate::dto::mask_api_key(&p.api_key);
    }
    // v3.0.5 (B-16): the active model is GLOBAL. The session-bound profile
    // used to be reported here, so switching conversations changed the model
    // in the top bar while the advisor (global) stayed where it was.
    let active = global_active_profile(&cfg);
    let active_model = global_active_model(&cfg, &profiles, &active);
    Json(serde_json::json!({
        "ok": true, "profiles": profiles, "active": active, "active_model": active_model
    }))
    .into_response()
}

/// P13 task 7: POST /api/profiles — add/update/delete a profile.
/// Body: { "action": "add"|"delete", "profile": {name, base_url, api_key, model, vision, reasoning} }
pub(super) async fn api_profiles_post(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let name = req
        .get("profile")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .unwrap_or("");

    match action {
        "delete" => {
            // v3.0 R17-B: read the references BEFORE the profile leaves the
            // vector. The loop below used to run after `retain`, so it iterated
            // the surviving profiles and never found the one being deleted —
            // the keychain entry was silently orphaned every time.
            let gone_refs: Vec<String> = cfg
                .profiles
                .iter()
                .filter(|p| p.name == name)
                .filter_map(|p| p.api_key_ref.clone())
                .collect();
            cfg.profiles.retain(|p| p.name != name);
            // v1.0.113 P1: clear EVERY session binding too. A dangling
            // `sessions.profile` made `/api/profiles` report the deleted name
            // forever and kept the runtime one lookup away from a profile that
            // no longer exists. Both endpoints must agree on "no active model".
            if let Err(e) = state.db.clear_profile_bindings(name) {
                tracing::warn!(error = %e, profile = %name, "failed to clear session profile bindings");
            }
            // P34 fix: deleting the active profile must clear the dangling
            // active_profile pointer so the runtime no longer resolves the
            // session against a profile that no longer exists (this previously
            // caused new models to be attributed to the deleted profile's
            // vendor — e.g. DeepSeek showing under the old GLM profile).
            // v1.0.113: also clear the legacy [model] endpoint + credential.
            // Leaving them behind meant the next request still dialled the
            // deleted provider with the deleted key.
            if let Some(m) = cfg.model.as_mut() {
                if m.active_profile.as_deref() == Some(name) {
                    m.active_profile = None;
                    m.base_url.clear();
                    m.model_name.clear();
                    m.api_key.clear();
                    // v3.0 R13-B: and the REFERENCE, or the next load resolves
                    // the deleted profile's key straight back into [model] — the
                    // delete would look like it worked while the credential came
                    // back (caught by
                    // web_gui::deleting_the_active_profile_clears_sessions_and_the_legacy_model).
                    m.api_key_ref = None;
                    m.wire_api.clear();
                }
            }
            // v3.0 R13-B: a deleted profile's keychain entry goes with it. A
            // secret nobody references is only a liability.
            //
            // v3.0 R17-B: bounded. A locked keychain used to park this handler
            // on the OS call with the HTTP request open; the profile is already
            // gone from config.toml by now, so a timeout is a warning about an
            // unused entry, not a failed delete.
            for gone in &gone_refs {
                if let Some(id) = gone.strip_prefix(close_core::secrets::REF_PREFIX) {
                    if let Err(e) =
                        close_core::secrets::delete_bounded(id, close_core::secrets::DELETE_TIMEOUT)
                    {
                        tracing::warn!(entry = %gone, error = %e, "could not delete the keychain entry of a removed profile (the reference is already gone from config.toml, so the entry is unused)");
                    }
                }
            }
        }
        _ => {
            let p = req.get("profile").cloned().unwrap_or(serde_json::json!({}));
            let name = name.trim();
            // v5.2.1: renaming an existing profile. The edit sheet submits the
            // new display name plus `rename_from`; the entry is replaced in place
            // so list order, the active pointer and session bindings follow it.
            let rename_from = p
                .get("rename_from")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            if name.is_empty() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "missing_name",
                    "profile name is required",
                );
            }
            if name.chars().count() > 120 {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_name",
                    "profile name is too long (max 120 characters)",
                );
            }
            if name.chars().any(|c| c.is_control()) {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_name",
                    "profile name contains characters that are not allowed",
                );
            }
            if let Some(old) = rename_from.as_deref() {
                if !cfg.profiles.iter().any(|x| x.name == old) {
                    return error_response(
                        StatusCode::NOT_FOUND,
                        "unknown_profile",
                        &format!("no model named '{old}'"),
                    );
                }
                if name != old && cfg.profiles.iter().any(|x| x.name == name) {
                    return error_response(
                        StatusCode::CONFLICT,
                        "name_conflict",
                        &format!("a model named '{name}' already exists"),
                    );
                }
            }
            let lookup = rename_from.as_deref().unwrap_or(name);
            let existing = cfg.profiles.iter().find(|x| x.name == lookup).cloned();
            let incoming_key = p
                .get("api_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let incoming_base = p
                .get("base_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let incoming_model = p
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let base_url = if incoming_base.is_empty() {
                existing
                    .as_ref()
                    .map(|e| e.base_url.clone())
                    .unwrap_or_default()
            } else {
                incoming_base
            };
            // v1.0.113 P1: an omitted/masked key may only be inherited from the
            // SAME endpoint. The old code fell back to `[model].api_key`
            // unconditionally, so creating a profile for provider B with a blank
            // key silently sent provider A's credential to B.
            let same_endpoint = |candidate: &str| {
                !base_url.trim().is_empty()
                    && candidate
                        .trim()
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(base_url.trim().trim_end_matches('/'))
            };
            // A brand-new profile may reuse a credential already stored for the
            // SAME endpoint under a different profile name. Never cross hosts,
            // and never fall back to the legacy [model] slot: that is where a
            // stale key from another provider lived.
            let shared_endpoint_key = cfg
                .profiles
                .iter()
                .find(|x| x.name != name && !x.api_key.is_empty() && same_endpoint(&x.base_url))
                .map(|x| x.api_key.clone());
            let keep_stored = incoming_key.is_empty() || incoming_key.contains('*');
            // v4.2.1: editing an existing profile with a blank/masked key keeps
            // THAT profile's own slot and nothing else. If its key is keyring-
            // backed we keep only the reference and leave the value untouched,
            // so a keychain read miss can never be "repaired" with another
            // slot's stale key — and a Settings save cannot overwrite a fresh
            // key with an old one.
            let (api_key, api_key_ref) = if keep_stored {
                match existing.as_ref() {
                    Some(e) => match e.api_key_ref.clone() {
                        Some(reference) => (String::new(), Some(reference)),
                        None => (e.api_key.clone(), None),
                    },
                    None => (shared_endpoint_key.unwrap_or_default(), None),
                }
            } else {
                (incoming_key.trim().to_string(), None)
            };
            let model = if incoming_model.is_empty() {
                existing
                    .as_ref()
                    .map(|e| e.model.clone())
                    .unwrap_or_default()
            } else {
                incoming_model
            };
            let vendor = p
                .get("vendor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .or_else(|| existing.as_ref().map(|e| e.vendor.clone()))
                // v1.0.121 (review P2): a profile saved without a vendor fell to
                // "custom" even for a recognised endpoint, which dropped the
                // Ollama thinking dialect. The registry knows the hosts.
                .or_else(|| close_core::vendors::by_base_url(&base_url).map(|v| v.id.to_string()))
                .unwrap_or_else(|| "custom".to_string());
            let preset_defaults = cfg.vendor_preset(&vendor).cloned().or_else(|| {
                if vendor.eq_ignore_ascii_case("custom") {
                    cfg.vendor_preset_for_url(&base_url).cloned()
                } else {
                    None
                }
            });
            // Key-memory fix: partial updates (e.g. effort-only or reasoning-only
            // POSTs from the GUI chips) must NOT reset the fields they omit.
            // Every optional field falls back to the existing profile's value
            // when the incoming JSON doesn't carry it.
            let vision = p
                .get("vision")
                .and_then(|v| v.as_bool())
                .or_else(|| existing.as_ref().map(|e| e.vision))
                .or_else(|| preset_defaults.as_ref().map(|preset| preset.vision))
                .unwrap_or(false);
            // v4.0.2: video/audio input declarations persist per profile.
            // Partial updates preserve the existing profile's values.
            let video = p
                .get("video")
                .and_then(|v| v.as_bool())
                .or_else(|| existing.as_ref().map(|e| e.video))
                .unwrap_or(false);
            let audio = p
                .get("audio")
                .and_then(|v| v.as_bool())
                .or_else(|| existing.as_ref().map(|e| e.audio))
                .unwrap_or(false);
            let reasoning = match p.get("reasoning").and_then(|v| v.as_str()) {
                Some("on") => close_core::config::ReasoningMode::On,
                Some("off") => close_core::config::ReasoningMode::Off,
                Some("auto") => close_core::config::ReasoningMode::Auto,
                _ => existing.as_ref().map(|e| e.reasoning).unwrap_or_default(),
            };
            let effort = match p.get("effort").and_then(|v| v.as_str()) {
                Some("low") => close_core::config::ReasoningEffort::Low,
                Some("medium") => close_core::config::ReasoningEffort::Medium,
                Some("high") => close_core::config::ReasoningEffort::High,
                Some("max") => close_core::config::ReasoningEffort::Max,
                _ => existing
                    .as_ref()
                    .map(|e| e.effort)
                    .or_else(|| {
                        preset_defaults.as_ref().and_then(|preset| {
                            match preset.default_effort.as_str() {
                                "low" => Some(close_core::config::ReasoningEffort::Low),
                                "medium" => Some(close_core::config::ReasoningEffort::Medium),
                                "high" => Some(close_core::config::ReasoningEffort::High),
                                "max" => Some(close_core::config::ReasoningEffort::Max),
                                _ => None,
                            }
                        })
                    })
                    .unwrap_or_default(),
            };
            let context_window = p
                .get("context_window")
                .and_then(|v| v.as_u64())
                .or_else(|| existing.as_ref().map(|e| e.context_window))
                .or_else(|| preset_defaults.as_ref().map(|preset| preset.context_window))
                .unwrap_or(128_000);
            // v1.0.71: thinking dialect override. An empty string is a real
            // value ("auto"), so an explicit "" clears a previous override.
            let thinking_wire = p
                .get("thinking_wire")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| existing.as_ref().map(|e| e.thinking_wire.clone()))
                .unwrap_or_default();
            // v1.0.113: the HTTP API shape and local residency are part of the
            // profile. Partial updates (chips, local modal) must preserve them,
            // so an absent field falls back to the existing profile.
            let wire_api = p
                .get("wire_api")
                .and_then(|v| v.as_str())
                .map(|s| close_core::providers::ApiWire::normalize(s))
                .or_else(|| {
                    existing
                        .as_ref()
                        .map(|e| close_core::providers::ApiWire::normalize(&e.wire_api))
                })
                .unwrap_or_else(|| "openai".to_string());
            // v3.1.2: generic provider fields (credential reference name and
            // extra request headers). Absent fields preserve the existing
            // profile.
            let api_key_env = p
                .get("api_key_env")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| existing.as_ref().and_then(|e| e.api_key_env.clone()));
            let headers: std::collections::BTreeMap<String, String> = p
                .get("headers")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .or_else(|| existing.as_ref().map(|e| e.headers.clone()))
                .unwrap_or_default();
            let profile = close_core::config::ModelProfile {
                name: name.to_string(),
                vendor,
                base_url,
                api_key_env,
                headers,
                // v4.2.1: computed above — the existing profile keeps its own
                // reference without rewriting the value; an explicit new key
                // clears the old reference so the save seals the new value.
                api_key_ref,
                api_key,
                model,
                vision,
                video,
                audio,
                reasoning,
                effort,
                context_window,
                thinking_wire,
                wire_api,
                ..Default::default()
            };
            if preset_defaults.is_some() && p.get("effort").is_some() {
                let supported = cfg.supported_efforts_for_profile(&profile);
                if !supported.is_empty()
                    && !supported.contains(&profile.effort.as_str().to_string())
                {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "invalid_effort",
                        &format!(
                            "effort '{}' is outside the vendor preset's allowed tier list",
                            profile.effort.as_str()
                        ),
                    );
                }
            }
            // v1.0.71: capability answers are cached per (model, url, dialect).
            // Editing a profile can change any of the three, so drop the cache
            // instead of serving tiers for the OLD endpoint until restart.
            close_core::thinking::invalidate_cache();
            let new_name = profile.name.clone();
            if let Some(old) = rename_from.as_deref() {
                if let Some(idx) = cfg.profiles.iter().position(|x| x.name == old) {
                    cfg.profiles[idx] = profile;
                } else {
                    cfg.profiles.retain(|x| x.name != new_name);
                    cfg.profiles.push(profile);
                }
                if let Some(m) = cfg.model.as_mut() {
                    if m.active_profile.as_deref() == Some(old) {
                        m.active_profile = Some(new_name.clone());
                    }
                }
                if cfg.advisor.profile == old {
                    cfg.advisor.profile = new_name.clone();
                }
                if let Err(e) = state.db.rename_profile_bindings(old, &new_name) {
                    tracing::warn!(error = %e, from = %old, to = %new_name, "failed to re-point session profile bindings");
                }
            } else {
                cfg.profiles.retain(|x| x.name != new_name);
                cfg.profiles.push(profile);
            }
            // Saving/editing a model profile makes it the ACTIVE model. We used
            // to only activate when the previous active was invalid, so editing
            // the model after first-run silently kept using the OLD profile —
            // the user configured a new API but every request still went to the
            // old endpoint/key (the "any API is unusable" bug). Also keep the
            // legacy [model] section in lockstep.
            let mirrored = cfg
                .profiles
                .iter()
                .find(|p| p.name == new_name)
                .cloned();
            if let (Some(m), Some(p)) = (cfg.model.as_mut(), mirrored.as_ref()) {
                // v4.2.1: the profile is the source of truth for BOTH credential
                // fields. The old mirror copied api_key but left [model].api_key_ref
                // as the stale keyring:model reference; the next load then pulled
                // the old value straight back into the active model.
                m.mirror_profile(p);
            }
        }
    }

    let path = close_core::config::Config::user_data_dir().join("config.toml");
    // v3.0 R17-B: the seal is bounded; a keychain that does not answer leaves
    // the key in plaintext and says so. The sentences ride the response so the
    // pane can show them instead of reporting a clean save.
    let warnings = match cfg.save_reporting(&path) {
        Ok(w) => w,
        Err(e) => {
            tracing::error!(error = %e, "failed to save profiles");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "failed to save profiles",
            );
        }
    };
    // v3.0.6: an edited profile is a NEW question for the capability probe. The
    // old verdict was measured against the old base_url/model, so it is dropped
    // and the endpoint is measured again — this is the "config changed" half of
    // "probe on first use or on change" (the week-long cache is the other half).
    if action != "delete" {
        let target = cfg
            .profiles
            .iter()
            .find(|p| p.name == name)
            .cloned()
            .or_else(|| {
                cfg.model
                    .as_ref()
                    .and_then(|m| m.active_profile.clone())
                    .and_then(|n| cfg.profiles.iter().find(|p| p.name == n).cloned())
            });
        if let Some(p) = target {
            close_core::capability::forget(&p.base_url, &p.model);
            close_core::capability::probe_async(
                p.base_url.clone(),
                p.api_key.clone(),
                p.model.clone(),
            );
        }
    }
    // P27: hot-reload providers (new/edited profiles take effect next turn).
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    // v1.0.113: return the post-write list in the SAME response. The GUI used to
    // fire a second GET immediately after POST; when the cached config was
    // still warm that GET could race the write and repaint the OLD list — the
    // "I added a model but it never appears" report. The response is now
    // authoritative and needs no second read.
    let mut fresh = cfg.profiles.clone();
    for p in &mut fresh {
        p.api_key = crate::dto::mask_api_key(&p.api_key);
    }
    // Must match GET /api/profiles exactly — and it does, because both call the
    // SAME resolver. v3.0.5 (B-16): this used to read the session binding first,
    // so with a leftover binding the panel (which trusts this response) showed a
    // model the runtime was not using. The active model is global; there is no
    // second source to drift from.
    let active = global_active_profile(&cfg);
    Json(serde_json::json!({
        "ok": true,
        "profiles": fresh,
        "active": active,
        "warnings": warnings,
    }))
    .into_response()
}

/// POST /api/model — set the active model for the current provider.
/// Body: { name, base_url? } (base_url optional; empty keeps the current one)
pub(super) async fn api_model_set(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let name = req
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let base_url = req
        .get("base_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if name.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_name",
            "model name is required",
        );
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let mut m = cfg.model.clone().unwrap_or_default();
    m.model_name = name.clone();
    if !base_url.is_empty() {
        m.base_url = base_url.clone();
    }
    // Key-memory fix: when switching via the model-detection popover, prefer
    // activating a saved profile that owns this model id — its stored API key
    // is then used verbatim instead of leaving the [model] section with a
    // stale/foreign key (the "switch back needs full reconfiguration" bug).
    // v3.0.11 (audit B2): this used to only SET active_profile when a keyed
    // profile matched, and leave the old pointer untouched otherwise. The
    // runtime resolves active_profile FIRST, so switching to a model with no
    // matching keyed profile wrote `[model].model_name` but kept dialling the
    // old profile/endpoint while answering {ok:true}. The pointer must track
    // the decision: Some(matching) only when that profile really serves this
    // model (and the endpoint the caller asked for, when one was given), else
    // None so the freshly-written [model] section is what runs.
    let matching_profile = cfg
        .profiles
        .iter()
        .find(|p| {
            p.model == name
                && !p.api_key.is_empty()
                && (base_url.is_empty() || p.base_url == base_url)
        })
        .cloned();
    if let Some(p) = matching_profile.as_ref() {
        // v4.2.1: activating a saved profile mirrors its credential slot too.
        m.mirror_profile(p);
    } else {
        m.active_profile = None;
    }
    cfg.model = Some(m);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save(&path) {
        tracing::error!(error = %e, "failed to save model");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "failed to save config",
        );
    }
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);
    Json(crate::dto::ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// P13 task 7: POST /api/profile/active — switch the current session's profile.
/// v1.0.10 fix: with no active session this used to 409, which made the
/// settings "save as model" flow fail right after adding the profile. Now the
/// global active_profile is always persisted; the per-session binding is only
/// applied when a session exists.
pub(super) async fn api_profile_active(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let name = req
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // v1.0.121: a write path must not silently skip (and then lose) the update
    // when the file does not parse — see `load_cfg_for_write`.
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let path = close_core::config::Config::user_data_dir().join("config.toml");

    // Clearing the active profile is not a switch to an endpoint: the legacy
    // [model] section stays, so there is nothing to dial and nothing to verify.
    if name.trim().is_empty() {
        if let Some(m) = cfg.model.as_mut() {
            m.active_profile = None;
        }
        if let Err(e) = cfg.save(&path) {
            tracing::error!(error = %e, "failed to persist the cleared active profile");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "could not persist the active profile",
            );
        }
        let _ = state.command_tx.send(AgentCommand::ReloadProviders);
        return Json(crate::dto::ApiOk {
            ok: true,
            task_id: None,
        })
        .into_response();
    }

    // v3.0.6: PLAN first. A switch to a profile that does not exist writes
    // nothing at all — the old code happily persisted a dangling name and left
    // every later turn dialling the previous endpoint while the top bar showed
    // the new model.
    let plan = match close_core::capability::plan_switch(&cfg, &name) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(profile = %name, error = %e, "profile switch refused before any write");
            return error_response(StatusCode::NOT_FOUND, "unknown_profile", &e.to_string());
        }
    };
    let target = plan.name.clone();
    let target_base = plan.base_url.clone();
    let target_key = plan.api_key.clone();
    let target_model = plan.model.clone();

    // v3.0.6: APPLY, VERIFY, and ROLL BACK on refusal — one call, tested in
    // close-core (capability::apply_and_verify). The verification is a free
    // GET /models bounded at 8 s, so it runs on the blocking pool.
    let joined = tokio::task::spawn_blocking(move || {
        let verifier = close_core::capability::HttpVerifier::new();
        let mut cfg = cfg;
        let outcome = close_core::capability::apply_and_verify(&mut cfg, &plan, &verifier);
        (cfg, outcome)
    })
    .await;
    let (cfg, outcome) = match joined {
        Ok(v) => v,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "switch_panicked",
                &format!("model switch failed: {e}"),
            )
        }
    };

    // Persist whatever state we are in — switched, or rolled back. BOTH must
    // reach the file: leaving a failed switch on disk is the silent fallback
    // this release exists to remove.
    if let Err(e) = cfg.save(&path) {
        tracing::error!(error = %e, "failed to persist the active profile");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "could not persist the active profile",
        );
    }
    // v1.0.121 (review): switching a profile rewrote the config but never told
    // the runtime, so the NEXT turn still dialled the previous endpoint until
    // something else reloaded providers. `api_profiles_post` already did this.
    let _ = state.command_tx.send(AgentCommand::ReloadProviders);

    let mut warning = String::new();
    match outcome {
        Err(reason) => {
            tracing::warn!(profile = %target, reason = %reason, "profile switch rolled back");
            return error_response(
                StatusCode::CONFLICT,
                "switch_failed",
                &format!("Failed to switch to \"{}\": {}", target, reason),
            );
        }
        Ok(close_core::capability::SwitchOutcome::Committed) => {}
        Ok(close_core::capability::SwitchOutcome::CommittedUnverified(why)) => {
            // Committed, but the endpoint did not answer. The pane must say so:
            // a switch that "worked" and cannot reach anything is not silent.
            tracing::warn!(profile = %target, reason = %why, "profile switched without verification");
            warning = why;
        }
    }

    // v1.0.69: switching to a profile is an explicit "try this model" action.
    // Drop any cached "this endpoint rejects tool specs" verdict so the new
    // model gets a fresh probe instead of silently inheriting a plain-chat
    // degradation from a previous model.
    close_core::openai_provider::clear_tools_unsupported(&target_base, &target_model);
    // v3.0.6: measure the endpoint we just committed to, in the background. The
    // week-long cache makes this a no-op on the second switch.
    close_core::capability::probe_async(target_base, target_key, target_model);

    // v3.0.5 (B-16): switching the model is a GLOBAL act. The old code
    // also bound the profile to the visible conversation, so the next
    // conversation ran a DIFFERENT model while the advisor kept the global
    // one - and in the worst case the advisor became the worker. The stale
    // bindings from earlier versions are cleared here so nothing is left
    // pointing at an old model.
    if let Err(e) = state.db.clear_all_profile_bindings() {
        tracing::error!(error = %e, "failed to clear the session profile bindings");
    }
    tracing::info!(profile = %target, "profile switched");
    if warning.is_empty() {
        Json(crate::dto::ApiOk {
            ok: true,
            task_id: None,
        })
        .into_response()
    } else {
        Json(serde_json::json!({ "ok": true, "task_id": null, "warning": warning })).into_response()
    }
}
