use super::*;

/// v1.7.0: GET /api/folders — the chat folders, the built-in one always first,
/// each with the number of ordinary conversations it holds.
pub(super) async fn api_folders_list(State(state): State<Arc<ServerState>>) -> Response {
    match state.db.list_folders() {
        Ok(rows) => {
            let dtos: Vec<crate::dto::FolderDto> = rows
                .into_iter()
                .map(|f| crate::dto::FolderDto {
                    id: f.id,
                    name: f.name,
                    created_at: f.created_at,
                    sort: f.sort,
                    count: f.count,
                })
                .collect();
            Json(serde_json::json!({ "ok": true, "folders": dtos })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "list folders failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to list folders",
            )
        }
    }
}

/// Shared validation for create/rename: trimmed, non-empty, at most 40 chars,
/// and not a duplicate of another folder's name.
pub(super) fn validate_folder_name(name: &str) -> Result<String, Response> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "empty_name",
            "folder name must not be empty",
        ));
    }
    if name.chars().count() > 40 {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "name_too_long",
            "folder name must be at most 40 characters",
        ));
    }
    Ok(name)
}

/// v1.7.0: POST /api/folders — create a folder.
pub(super) async fn api_folders_create(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<crate::dto::FolderNameRequest>,
) -> Response {
    let name = match validate_folder_name(&req.name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    match state.db.folder_name_taken(&name, "") {
        Ok(true) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "duplicate_name",
                "a folder with that name already exists",
            )
        }
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, "folder name check failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to create folder",
            );
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Err(e) = state.db.create_folder(&id, &name, &crate::now_iso()) {
        tracing::error!(error = %e, "create folder failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to create folder",
        );
    }
    tracing::info!(folder_id = %id, name = %name, "folder created");
    Json(serde_json::json!({ "ok": true, "id": id, "name": name })).into_response()
}

/// v1.7.0: PATCH /api/folders/{id} — rename. The built-in folder CAN be renamed
/// (it is still undeletable).
pub(super) async fn api_folder_rename(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<crate::dto::FolderNameRequest>,
) -> Response {
    match state.db.folder_exists(&id) {
        Ok(true) => {}
        Ok(false) => return error_response(StatusCode::NOT_FOUND, "no_folder", "no such folder"),
        Err(e) => {
            tracing::error!(error = %e, "folder lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to rename folder",
            );
        }
    }
    let name = match validate_folder_name(&req.name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    match state.db.folder_name_taken(&name, &id) {
        Ok(true) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "duplicate_name",
                "a folder with that name already exists",
            )
        }
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, "folder name check failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to rename folder",
            );
        }
    }
    if let Err(e) = state.db.rename_folder(&id, &name) {
        tracing::error!(error = %e, "rename folder failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to rename folder",
        );
    }
    Json(serde_json::json!({ "ok": true, "id": id, "name": name })).into_response()
}

/// v1.7.0: DELETE /api/folders/{id} — the built-in folder answers 400; any other
/// folder is removed and its conversations move BACK to the default folder
/// (deleting a folder never deletes a conversation).
pub(super) async fn api_folder_delete(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    if id == crate::db::DEFAULT_FOLDER_ID {
        return error_response(
            StatusCode::BAD_REQUEST,
            "default_folder",
            "the default folder cannot be deleted",
        );
    }
    // v3.0.11 (audit P2-8): db::delete_folder returns Ok(true) after a DELETE
    // that matched no row, so the Ok(false) 404 below was dead code and a ghost
    // folder answered {ok:true}. Ask whether it exists first.
    match state.db.folder_exists(&id) {
        Ok(true) => {}
        Ok(false) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "folder_not_found",
                "that folder does not exist",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "delete folder: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    match state.db.delete_folder(&id) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        // v3.0.6 (I-32): `false` means "no such folder" — the default folder is
        // refused above, by id. Reporting it as "the default folder cannot be
        // deleted" sent the user to check a concept that was not involved.
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "folder_not_found",
            "that folder does not exist",
        ),
        Err(e) => {
            tracing::error!(error = %e, "delete folder failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to delete folder",
            )
        }
    }
}

/// v1.7.0: POST /api/sessions/{id}/folder — move a conversation into a folder.
/// An empty or unknown id puts it back in the default folder.
pub(super) async fn api_session_folder(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<crate::dto::MoveSessionFolderRequest>,
) -> Response {
    // v3.0.11 (audit P2-8): moving a ghost conversation answered {ok:true}
    // because UPDATE ... WHERE id matched nothing. Unknown FOLDER ids still
    // fall back to the default folder (documented); an unknown SESSION is 404.
    match state.db.session_exists(&id) {
        Ok(true) => {}
        Ok(false) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "that conversation does not exist",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "move session to folder: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    match state.db.set_session_folder(&id, &req.folder_id) {
        Ok(folder_id) => {
            Json(serde_json::json!({ "ok": true, "folder_id": folder_id })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "move session to folder failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to move session",
            )
        }
    }
}

/// Resolve the effective model config, falling back to the first provider's
/// fields (api_key/base_url/model) when no explicit [model] section exists.
pub(super) fn resolve_model(cfg: &close_core::config::Config) -> close_core::config::ModelConfig {
    let mut m = cfg.model.clone().unwrap_or_default();
    // v4.2.1: the active profile is the source of truth. [model] is a mirror,
    // and reading a stale [model] key here let a Settings save copy that old
    // key back into the profile the user had just fixed.
    if let Some(active) = cfg.model.as_ref().and_then(|x| x.active_profile.clone()) {
        if let Some(p) = cfg.profiles.iter().find(|p| p.name == active) {
            if !p.base_url.trim().is_empty() {
                m.base_url = p.base_url.clone();
            }
            if !p.model.trim().is_empty() {
                m.model_name = p.model.clone();
            }
            if !p.wire_api.trim().is_empty() {
                m.wire_api = close_core::providers::ApiWire::normalize(&p.wire_api);
            }
            // Capability flags stay raw [model] bits here; api_settings_get
            // ORs them with the active profile so the source label stays true.
            m.api_key = p.api_key.clone();
            m.api_key_ref = p.api_key_ref.clone();
        }
    }
    if let Some(p) = cfg.providers.first() {
        // v1.0.113 review N6: decide the endpoint FIRST, then only inherit the
        // key when it belongs to that endpoint.
        if m.base_url.is_empty() {
            m.base_url = p.base_url.clone();
        }
        if m.api_key.is_empty()
            && m.api_key_ref.is_none()
            && close_core::config::same_endpoint(&m.base_url, &p.base_url)
        {
            m.api_key = p.api_key.clone().unwrap_or_default();
        }
        if m.model_name.is_empty() {
            m.model_name = p.model.clone();
        }
        if m.provider.is_empty() {
            m.provider = p.id.clone();
        }
    }
    m
}

/// v1.0.126: the tier actually in force. `auto` follows the sandbox tier; an
/// explicit value wins. Uses the CONFIGURED sandbox (not the process global) so
/// the answer matches the file the user is editing.
pub(super) fn intercept_effective(
    cfg: &close_core::config::Config,
) -> close_core::intercept::InterceptMode {
    let raw = cfg.tools.intercept.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        close_core::intercept::InterceptMode::from_sandbox(close_core::sandbox::SandboxMode::parse(
            &cfg.tools.sandbox,
        ))
    } else {
        close_core::intercept::InterceptMode::parse(raw)
    }
}

pub(super) fn intercept_source(cfg: &close_core::config::Config) -> &'static str {
    let raw = cfg.tools.intercept.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        "sandbox"
    } else {
        "explicit"
    }
}

/// GET /api/net/egress — the last outbound decisions, newest last.
///
/// Lines only: the ring holds what the log file holds. A query string never
/// appears in one (see `net::path_of`), so this is safe to render.
pub(super) async fn api_net_egress() -> Json<serde_json::Value> {
    let lines = close_core::net::egress_log();
    let start = lines.len().saturating_sub(50);
    Json(serde_json::json!({
        "mode": close_core::net::policy().mode.as_str(),
        "limits": close_core::net::EGRESS_LIMITS,
        "lines": &lines[start..],
    }))
}
