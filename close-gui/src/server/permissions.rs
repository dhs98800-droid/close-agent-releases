use super::*;

pub(super) async fn api_allowlist_get() -> Response {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let rules = cfg.model.map(|m| m.allowlist).unwrap_or_default();
    Json(serde_json::json!({ "ok": true, "rules": rules })).into_response()
}

/// DELETE /api/allowlist —remove a rule id from the persisted allowlist.
/// Body: { "rule": "exfiltration" }
pub(super) async fn api_allowlist_delete(Json(req): Json<serde_json::Value>) -> Response {
    let rule = req.get("rule").and_then(|v| v.as_str()).unwrap_or("");
    if rule.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing_rule", "rule is required");
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let mut changed = false;
    if let Some(m) = cfg.model.as_mut() {
        let before = m.allowlist.len();
        m.allowlist.retain(|r| r != rule);
        changed = m.allowlist.len() != before;
    }
    if changed {
        let path = close_core::config::Config::user_data_dir().join("config.toml");
        if let Err(e) = cfg.save(&path) {
            tracing::warn!(error = %e, "failed to save allowlist");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "failed to save allowlist",
            );
        }
    }
    tracing::info!(rule = %rule, changed = changed, "allowlist entry removed");
    Json(serde_json::json!({ "ok": true, "removed": changed })).into_response()
}

pub(super) fn seeded_permission_lists() -> (Vec<String>, Vec<String>) {
    match SEEDED_PERMISSION_RULES.lock() {
        Ok(guard) => guard.clone().unwrap_or_default(),
        Err(poisoned) => poisoned.into_inner().clone().unwrap_or_default(),
    }
}

pub(super) fn remember_seeded_permission_lists(allow: Option<&[String]>, deny: Option<&[String]>) {
    let mut slot = match SEEDED_PERMISSION_RULES.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let entry = slot.get_or_insert_with(Default::default);
    if let Some(rules) = allow {
        entry.0 = rules.to_vec();
    }
    if let Some(rules) = deny {
        entry.1 = rules.to_vec();
    }
}

/// True when the env list holds a user-exported value, i.e. one that is neither
/// the saved file nor the copy this process seeded from it.
pub(super) fn permission_column_from_env(
    env: &[String],
    file: &[String],
    seeded: &[String],
) -> bool {
    !env.is_empty() && env != file && env != seeded
}

pub(super) fn permission_rules_path() -> std::path::PathBuf {
    close_core::config::Config::user_data_dir().join(close_core::permission_rules::RULES_FILE_NAME)
}

/// Startup bridge: apply the saved table to THIS process.
///
/// close-core reads the rule table from the environment only, and caches it once
/// per process (`Rules::from_env` / `Policy::from_env` are OnceLock-cached).
/// Nothing on the close-core side reads permission-rules.json, so without this
/// the file the PUT route writes would never be consulted and "takes effect
/// after a restart" would be a promise the runtime does not keep.
///
/// Environment-first is preserved: a variable that already carries rules is
/// never touched, so an exported CLOSE_PERMISSION_* still wins over the file.
/// This runs once, before the first decision can be made, because `router()` is
/// built during boot.
pub(super) fn seed_permission_env_from_file(path: &std::path::Path) {
    let (allow, deny) = match read_permission_rules_file(path) {
        Ok(pair) => pair,
        Err(message) => {
            tracing::warn!(%message, "saved permission rules ignored at startup");
            return;
        }
    };
    let mut seeded_allow: Option<Vec<String>> = None;
    let mut seeded_deny: Option<Vec<String>> = None;
    for (key, rules) in [
        (PERMISSION_RULES_ALLOW_ENV, allow),
        (PERMISSION_RULES_DENY_ENV, deny),
    ] {
        if rules.is_empty() || !permission_env_list(key).is_empty() {
            continue;
        }
        std::env::set_var(key, rules.join(";"));
        tracing::info!(
            key,
            count = rules.len(),
            path = %path.display(),
            "permission rules loaded from the saved file"
        );
        if key == PERMISSION_RULES_ALLOW_ENV {
            seeded_allow = Some(rules);
        } else {
            seeded_deny = Some(rules);
        }
    }
    if seeded_allow.is_some() || seeded_deny.is_some() {
        remember_seeded_permission_lists(seeded_allow.as_deref(), seeded_deny.as_deref());
    }
}

/// Mirror of the environment parser in close-core/src/permission_rules.rs:
/// split on ';', collapse internal whitespace, drop empties.
///
/// WHY A MIRROR AND NOT A CALL: close-core keeps `Rules { allow, deny }` private
/// with no accessor, `split_list`/`normalise` are private, and
/// `Rules::from_env()` is OnceLock-cached and hands back decisions rather than
/// the lists. Nothing in the public API can list the configured prefixes, and
/// close-core is out of scope for this change — so these four lines repeat the
/// split while the DECISION path still runs on
/// `close_core::permission_rules::Rules::from_env()`. If core exports the lists,
/// delete this and call it.
pub(super) fn split_permission_list(raw: &str) -> Vec<String> {
    close_core::permission_rules::split_env_list(raw)
}

/// The environment list for one column, read per call.
///
/// Deliberately NOT `Rules::from_env()`: that cache freezes whatever the first
/// caller saw, so the settings drawer would show a stale table after an edit
/// and the route could not be exercised by a test that sets the variable.
pub(super) fn permission_env_list(key: &str) -> Vec<String> {
    std::env::var(key)
        .map(|raw| split_permission_list(&raw))
        .unwrap_or_default()
}

/// Read the persisted table. A missing file means "no rules"; a malformed one
/// is an error, never a silent wipe of what the user wrote.
pub(super) fn read_permission_rules_file(
    path: &std::path::Path,
) -> Result<(Vec<String>, Vec<String>), String> {
    close_core::permission_rules::read_rules_file(path)
}

/// Validate one PUT column. Returns the normalised rules, or the reason the
/// whole request is refused (the write is all-or-nothing).
pub(super) fn validate_permission_list(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Vec<String>, String> {
    let items = match value {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => items,
        Some(_) => return Err(format!("{field} must be an array of strings")),
    };
    let raw: Vec<String> = items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("{field} must contain strings only"))
        })
        .collect::<Result<_, _>>()?;
    close_core::permission_rules::validate_rule_list(&raw, field)
}

/// GET /api/permission/rules → { allow, deny, ... } the running gate will use.
///
/// Each column is the environment list when the USER exported rules there,
/// otherwise the saved file. A list the boot bridge seeded from the file counts
/// as the file, not as an override. `allow_from_env` / `deny_from_env` report
/// which happened, so the UI can say "this column is an environment override"
/// instead of pretending a save changed it.
pub(super) async fn api_permission_rules_get() -> Response {
    let path = permission_rules_path();
    let (file_allow, file_deny) = match read_permission_rules_file(&path) {
        Ok(pair) => pair,
        Err(message) => {
            tracing::warn!(%message, "permission rules file is unreadable");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "rules_file_invalid",
                &message,
            );
        }
    };
    let env_allow = permission_env_list(PERMISSION_RULES_ALLOW_ENV);
    let env_deny = permission_env_list(PERMISSION_RULES_DENY_ENV);
    // "From the environment" means the user exported something the file does
    // not carry. A list seeded FROM this file at startup is recorded, so it
    // cannot masquerade as an override the user set.
    let (seeded_allow, seeded_deny) = seeded_permission_lists();
    let allow_from_env = permission_column_from_env(&env_allow, &file_allow, &seeded_allow);
    let deny_from_env = permission_column_from_env(&env_deny, &file_deny, &seeded_deny);
    let allow = if allow_from_env {
        env_allow
    } else {
        file_allow
    };
    let deny = if deny_from_env { env_deny } else { file_deny };
    Json(serde_json::json!({
        "ok": true,
        "allow": allow,
        "deny": deny,
        "allow_from_env": allow_from_env,
        "deny_from_env": deny_from_env,
        "path": path.to_string_lossy(),
        // The gate reads the table once per process, so a save applies to the
        // NEXT launch. The UI states this instead of implying a live effect.
        "restart_required": true,
        "deny_wins": true,
    }))
    .into_response()
}

/// PUT /api/permission/rules — replace the persisted table.
///
/// Body: { "allow": ["cargo test"], "deny": ["rm -rf"] }. An omitted list means
/// "no rules in that column": this is a whole-table write, not a patch.
pub(super) async fn api_permission_rules_put(Json(body): Json<serde_json::Value>) -> Response {
    let object = match body.as_object() {
        Some(object) => object,
        None => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_body",
                "body must be a JSON object with allow / deny arrays",
            )
        }
    };
    if let Some(field) = object.keys().find(|key| *key != "allow" && *key != "deny") {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            &format!("unknown field {field:?}; only allow and deny are accepted"),
        );
    }
    let allow = match validate_permission_list(object.get("allow"), "allow") {
        Ok(rules) => rules,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, "invalid_rule", &message),
    };
    let deny = match validate_permission_list(object.get("deny"), "deny") {
        Ok(rules) => rules,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, "invalid_rule", &message),
    };

    let path = permission_rules_path();
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(error = %e, dir = %dir.display(), "cannot create rules dir");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "could not create the settings directory",
            );
        }
    }
    let payload = serde_json::json!({ "allow": allow, "deny": deny });
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    // Write then rename: a crash mid-write must not leave half-JSON that the
    // next launch refuses to parse.
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, text.as_bytes()) {
        tracing::warn!(error = %e, path = %tmp.display(), "cannot write permission rules");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "could not write the rules file",
        );
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!(error = %e, path = %path.display(), "cannot replace permission rules");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "could not replace the rules file",
        );
    }
    tracing::info!(
        allow = allow.len(),
        deny = deny.len(),
        path = %path.display(),
        "permission rules saved (applies after restart; environment wins)"
    );
    // Same rule as GET: an environment override is a user export, not the copy
    // this process seeded from the previous file.
    let env_allow = permission_env_list(PERMISSION_RULES_ALLOW_ENV);
    let env_deny = permission_env_list(PERMISSION_RULES_DENY_ENV);
    let (seeded_allow, seeded_deny) = seeded_permission_lists();
    let allow_from_env = permission_column_from_env(&env_allow, &allow, &seeded_allow);
    let deny_from_env = permission_column_from_env(&env_deny, &deny, &seeded_deny);
    Json(serde_json::json!({
        "ok": true,
        "allow": allow,
        "deny": deny,
        "path": path.to_string_lossy(),
        // Saved, not live: the environment still wins and the running process
        // keeps the table it started with.
        "restart_required": true,
        "allow_from_env": allow_from_env,
        "deny_from_env": deny_from_env,
    }))
    .into_response()
}

pub(super) fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    let body = ApiError::new(code, message);
    (status, Json(body)).into_response()
}

/// Keep a user-visible message inside plain English ASCII.
///
/// The API answers in English only. A message built from a path or from git's
/// own words can carry anything the user's filesystem holds, so whatever is
/// not ASCII is replaced instead of being passed through.
pub(super) fn ascii_message(message: &str) -> String {
    message
        .chars()
        .map(|c| if c.is_ascii() { c } else { '?' })
        .collect()
}

/// v3.0.6: parse `judge_timeout_ms` from the settings payload.
///
/// Same shape as `parse_max_turn_secs_value`, and the same rule: NOTHING is
/// clamped. `0` means "the documented default" (2000 ms); 1..=60000 is an
/// explicit choice; anything else is a sentence saying what to type instead.
pub(super) fn parse_judge_timeout_value(raw: &serde_json::Value) -> Result<u64, String> {
    const CAP: u64 = 60_000;
    let ms = match raw {
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                u
            } else if n.as_i64().map(|i| i < 0).unwrap_or(false) {
                return Err(format!(
                    "judge_timeout_ms cannot be negative (got {n}). 0 means the default of 2000 ms."
                ));
            } else {
                return Err(format!(
                    "judge_timeout_ms must be a whole number of milliseconds (got {n}). 0 means the default of 2000 ms."
                ));
            }
        }
        serde_json::Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Err(
                    "judge_timeout_ms must be a whole number of milliseconds (got an empty string). 0 means the default of 2000 ms.".into(),
                );
            }
            if t.starts_with('-') {
                return Err(format!(
                    "judge_timeout_ms cannot be negative (got {t}). 0 means the default of 2000 ms."
                ));
            }
            t.parse::<u64>().map_err(|_| {
                format!("judge_timeout_ms must be a whole number of milliseconds (got {t}). 0 means the default of 2000 ms.")
            })?
        }
        other => {
            return Err(format!(
                "judge_timeout_ms must be a whole number of milliseconds (got {other}). 0 means the default of 2000 ms."
            ));
        }
    };
    if ms > CAP {
        return Err(format!(
            "judge_timeout_ms is capped at {CAP} ms (1 minute); got {ms}. When the approval judge times out it already falls back to the deterministic table, so waiting longer buys nothing."
        ));
    }
    Ok(ms)
}

/// v3.0.3 F1: parse the turn ceiling from the settings payload.
///
/// A JSON number and a numeric string are both accepted, because the pane sends
/// minutes converted to seconds while a script may send "0". Everything else
/// is refused with a sentence that says what to do. NOTHING is clamped: a
/// silently shortened turn ceiling is exactly the kind of lie this round
/// exists to remove.
pub(super) fn parse_max_turn_secs_value(raw: &serde_json::Value) -> Result<u64, String> {
    let secs = match raw {
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                u
            } else if n.as_i64().map(|i| i < 0).unwrap_or(false) {
                return Err(format!(
                    "max_turn_secs cannot be negative (got {n}). 0 means no limit."
                ));
            } else {
                return Err(format!(
                    "max_turn_secs must be a whole number of seconds (got {n}). 0 means no limit."
                ));
            }
        }
        serde_json::Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Err("max_turn_secs must be a whole number of seconds (got an empty string). 0 means no limit.".into());
            }
            if t.starts_with("-") {
                return Err(format!(
                    "max_turn_secs cannot be negative (got {t}). 0 means no limit."
                ));
            }
            t.parse::<u64>()
                .map_err(|_| format!("max_turn_secs must be a whole number of seconds (got {t}). 0 means no limit."))?
        }
        other => {
            return Err(format!(
                "max_turn_secs must be a whole number of seconds (got {other}). 0 means no limit."
            ));
        }
    };
    Ok(secs)
}

/// Convenience: CORS not needed (same origin) but harmless to keep header ready.
#[allow(dead_code)]
pub(super) fn json_content_type() -> HeaderValue {
    HeaderValue::from_static("application/json")
}

// ── v3.2: sandbox capability, permissions presets, project trust ────────────

/// The workspace a status snapshot is taken for: the configured allowed dir or
/// the process cwd.
pub(super) fn status_workspace(cfg: &close_core::config::Config) -> std::path::PathBuf {
    cfg.tools.allowed_dirs.first().cloned().unwrap_or_else(|| {
        std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
    })
}

/// GET /api/sandbox/status → honest capability (kernel/policy-only), runner,
/// enforcement (full/partial), project trust and preset matrix.
pub(super) async fn api_sandbox_status() -> Json<close_core::sandbox_status::SandboxStatus> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let ws = status_workspace(&cfg);
    Json(close_core::sandbox_status::status_for(&cfg.tools, &ws))
}

/// GET /api/permissions/presets → the same snapshot (catalog lives in it).
pub(super) async fn api_permissions_presets() -> Json<close_core::sandbox_status::SandboxStatus> {
    api_sandbox_status().await
}

/// POST /api/permissions/preset — switch one live session's preset, or persist
/// the default preset when no session_id is named. Untrusted projects downgrade
/// danger requests with an explicit notice (never silently widened).
pub(super) async fn api_set_permission_preset(Json(body): Json<serde_json::Value>) -> Response {
    use close_core::permissions;
    use close_core::project_trust;
    let Some(preset) = body
        .get("preset")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_preset",
            "preset must be a non-empty preset name from the catalog",
        );
    };
    let session_id = body
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let persist = body
        .get("persist")
        .and_then(|v| v.as_bool())
        .unwrap_or(session_id.is_none());
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let ws = status_workspace(&cfg);
    let trust = project_trust::trust_for(&ws);
    let table = match cfg.tools.preset_table() {
        Ok(t) => t,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_permission_presets", &e),
    };
    if !persist {
        if let Some(session) = session_id {
            return match permissions::set_preset(&session, preset, &table, trust) {
                Ok(resolution) => Json(serde_json::json!({
                    "resolution": resolution,
                    "status": close_core::sandbox_status::status_for(&cfg.tools, &ws),
                }))
                .into_response(),
                Err(e) => error_response(StatusCode::BAD_REQUEST, e.code(), &e.to_string()),
            };
        }
    }
    let resolution = match permissions::resolve_effective(&table, trust, preset) {
        Ok(r) => r,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, e.code(), &e.to_string()),
    };
    cfg.tools.default_preset = Some(resolution.preset.clone());
    cfg.tools.sandbox = resolution.sandbox.as_str().to_string();
    cfg.tools.approval_policy = resolution.approval.as_str().to_string();
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save(&path) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "config_save_failed",
            &e.to_string(),
        );
    }
    cfg.tools.apply_sandbox_runtime();
    Json(serde_json::json!({
        "resolution": resolution,
        "status": close_core::sandbox_status::status_for(&cfg.tools, &ws),
    }))
    .into_response()
}

/// POST /api/permissions/approval — { approval_policy: "ask"|"never",
/// session_id?: string }. Without a session the deployment default is persisted
/// in config.toml and applied immediately; with a session the live override
/// (approval/policy audit event) is written instead.
pub(super) async fn api_set_approval_policy(Json(body): Json<serde_json::Value>) -> Response {
    use close_core::permissions::ApprovalPolicy;
    let Some(policy) = body
        .get("approval_policy")
        .and_then(|v| v.as_str())
        .and_then(ApprovalPolicy::parse)
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_approval_policy",
            "approval_policy must be \"ask\" or \"never\"",
        );
    };
    let session_id = body
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(session) = session_id {
        let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
        close_core::permissions::set_approval_policy(&session, policy);
        let ws = status_workspace(&cfg);
        return Json(serde_json::json!({
            "approval_policy": policy.as_str(),
            "session_id": session,
            "status": close_core::sandbox_status::status_for(&cfg.tools, &ws),
        }))
        .into_response();
    }
    let mut cfg = match load_cfg_for_write() {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    cfg.tools.approval_policy = policy.as_str().to_string();
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Err(e) = cfg.save(&path) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "config_save_failed",
            &e.to_string(),
        );
    }
    cfg.tools.apply_sandbox_runtime();
    let ws = status_workspace(&cfg);
    Json(serde_json::json!({
        "approval_policy": policy.as_str(),
        "status": close_core::sandbox_status::status_for(&cfg.tools, &ws),
    }))
    .into_response()
}

/// GET /api/project/trust — current workspace trust + every recorded project.
pub(super) async fn api_project_trust_get() -> Json<serde_json::Value> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let ws = status_workspace(&cfg);
    let trust = close_core::project_trust::trust_for(&ws);
    let records: Vec<serde_json::Value> = close_core::project_trust::list_trust()
        .into_iter()
        .map(|(path, rec)| {
            serde_json::json!({
                "path": path,
                "trust": rec.trust.as_str(),
                "updated_at": rec.updated_at,
            })
        })
        .collect();
    Json(serde_json::json!({
        "workspace": std::fs::canonicalize(&ws).unwrap_or(ws).to_string_lossy(),
        "trust": trust.as_str(),
        "records": records,
        "store": close_core::project_trust::store_path().to_string_lossy(),
    }))
}

/// POST /api/project/trust — { path?: string, trust: "trusted"|"untrusted" }.
pub(super) async fn api_project_trust_post(Json(body): Json<serde_json::Value>) -> Response {
    use close_core::project_trust::{self, ProjectTrust};
    let Some(level) = body
        .get("trust")
        .and_then(|v| v.as_str())
        .and_then(ProjectTrust::parse)
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_trust",
            "trust must be \"trusted\" or \"untrusted\"",
        );
    };
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let path = body
        .get("path")
        .and_then(|v| v.as_str())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| status_workspace(&cfg));
    if !path.is_dir() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "trust_path_missing",
            &format!("not a directory: {}", path.display()),
        );
    }
    if let Err(e) = project_trust::set_trust(&path, level) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "trust_store_failed", &e);
    }
    let ws = status_workspace(&cfg);
    Json(serde_json::json!({
        "trust": level.as_str(),
        "status": close_core::sandbox_status::status_for(&cfg.tools, &ws),
    }))
    .into_response()
}
