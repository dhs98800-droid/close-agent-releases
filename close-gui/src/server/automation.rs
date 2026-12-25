use super::*;

pub(super) fn load_cfg_for_write() -> Result<close_core::config::Config, Response> {
    close_core::config::Config::load_for_write().map_err(|e| {
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "config_parse_failed",
            &format!("refusing to overwrite a config that does not parse: {e}"),
        )
    })
}

// ===========================================================================
// v3.1.2 — automation API handlers
// ===========================================================================

pub(super) fn auto_session(state: &Arc<ServerState>, params: &HashMap<String, String>) -> String {
    params
        .get("session")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let active = state.active_session_id();
            if active.is_empty() {
                "default".to_string()
            } else {
                active
            }
        })
}

pub(super) fn auto_target_from_body(
    state: &Arc<ServerState>,
    body: &serde_json::Value,
) -> Result<close_core::automation::schedule::ScheduleTarget, String> {
    use close_core::automation::schedule::ScheduleTarget;
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    let choice = body
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("this_session");
    let sid = body
        .get("session_id")
        .or_else(|| body.get("sessionId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let a = state.active_session_id();
            if a.is_empty() {
                "default".to_string()
            } else {
                a
            }
        });
    match choice {
        "this_session" | "session" => Ok(ScheduleTarget::Session { session_id: sid }),
        "new_once" => Ok(ScheduleTarget::NewOnce {
            session_id: String::new(),
            cwd,
        }),
        "new" => Ok(ScheduleTarget::New { cwd }),
        other => Err(format!(
            "target must be this_session, new_once or new (got {other:?})"
        )),
    }
}

pub(super) fn schedule_timing_from_body(
    body: &serde_json::Value,
) -> Result<close_core::automation::schedule_time::Timing, String> {
    use close_core::automation::schedule_time::Timing;
    if let Some(rrule) = body.get("rrule").and_then(|v| v.as_str()) {
        return Ok(Timing::Rrule {
            rrule: rrule.to_string(),
        });
    }
    if let Some(t) = body.get("timing") {
        if !t.is_null() {
            return Timing::from_json(t);
        }
    }
    if body.get("kind").is_some() {
        return Timing::from_json(body);
    }
    Err("timing or rrule is required".into())
}

pub(super) async fn api_schedule_list(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let _ = state;
    let active = params.get("active").and_then(|v| match v.as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    });
    let limit = params.get("limit").and_then(|v| v.parse::<usize>().ok());
    let offset = params.get("offset").and_then(|v| v.parse::<usize>().ok());
    let filter = close_core::automation::schedule::ScheduleListFilter {
        active,
        limit,
        offset,
    };
    match close_core::automation::schedule::list(&filter) {
        Ok(page) => Json(serde_json::json!({
            "ok": true,
            "items": page.items.iter().map(close_core::automation::schedule::model_task).collect::<Vec<_>>(),
            "shown": page.shown,
            "total": page.total,
            "limit": page.limit,
            "offset": page.offset,
        }))
        .into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_schedule_create(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let title = body
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let prompt = body
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let timing = match schedule_timing_from_body(&body) {
        Ok(t) => t,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_rule", &e),
    };
    let target = match auto_target_from_body(&state, &body) {
        Ok(t) => t,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_selector", &e),
    };
    match close_core::automation::schedule::create(
        close_core::automation::schedule::ScheduleCreateRequest {
            title,
            prompt,
            timing,
            target,
        },
    ) {
        Ok(rec) => Json(serde_json::json!({
            "ok": true,
            "task": close_core::automation::schedule::model_task(&rec),
            "record": rec,
        }))
        .into_response(),
        Err(e) => {
            let status = match e.code.as_str() {
                "schedule_not_found" => StatusCode::NOT_FOUND,
                "schedule_conflict" => StatusCode::CONFLICT,
                "internal_error" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_schedule_view(
    State(_state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    match close_core::automation::schedule::view(&id) {
        Ok(Some(rec)) => Json(serde_json::json!({
            "ok": true,
            "task": close_core::automation::schedule::model_task(&rec),
            "record": rec,
        }))
        .into_response(),
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            "schedule_not_found",
            "no scheduled task with that id",
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_schedule_patch(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    use close_core::automation::schedule::{ScheduleEditOutcome, SchedulePatch};
    let mut patch = SchedulePatch::default();
    let mut any = false;
    if let Some(t) = body.get("title").and_then(|v| v.as_str()) {
        patch.title = Some(t.to_string());
        any = true;
    }
    if let Some(p) = body.get("prompt").and_then(|v| v.as_str()) {
        patch.prompt = Some(p.to_string());
        any = true;
    }
    if body.get("timing").is_some() || body.get("rrule").is_some() {
        match schedule_timing_from_body(&body) {
            Ok(t) => {
                patch.timing = Some(t);
                any = true;
            }
            Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_rule", &e),
        }
    }
    if body.get("target").is_some() {
        match auto_target_from_body(&state, &body) {
            Ok(t) => {
                patch.target = Some(t);
                any = true;
            }
            Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_selector", &e),
        }
    }
    if let Some(a) = body.get("active").and_then(|v| v.as_bool()) {
        patch.active = Some(a);
        any = true;
    }
    if !any {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_selector",
            "update requires at least one of title, prompt, timing/rrule, target, or active",
        );
    }
    let expected = body.get("expectedUpdatedAt").and_then(|v| v.as_str());
    match close_core::automation::schedule::edit_at(
        &id,
        Some(&patch),
        false,
        expected,
        None,
        close_core::automation::now_ms(),
    ) {
        Ok(ScheduleEditOutcome::Updated(rec)) => Json(serde_json::json!({
            "ok": true,
            "task": close_core::automation::schedule::model_task(&rec),
            "record": rec,
        }))
        .into_response(),
        Ok(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "unexpected edit outcome",
        ),
        Err(e) => {
            let status = match e.code.as_str() {
                "schedule_not_found" => StatusCode::NOT_FOUND,
                "schedule_conflict" => StatusCode::CONFLICT,
                "internal_error" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_schedule_delete(
    State(_state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let expected = params.get("expectedUpdatedAt").map(String::as_str);
    match close_core::automation::schedule::delete(&id, expected, close_core::automation::now_ms())
    {
        Ok(close_core::automation::schedule::ScheduleEditOutcome::Deleted { id }) => {
            Json(serde_json::json!({"ok": true, "id": id, "deleted": true})).into_response()
        }
        Ok(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "unexpected delete outcome",
        ),
        Err(e) => {
            let status = match e.code.as_str() {
                "schedule_not_found" => StatusCode::NOT_FOUND,
                "schedule_conflict" => StatusCode::CONFLICT,
                _ => StatusCode::BAD_REQUEST,
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_schedule_run(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    let state2 = state.clone();
    let result =
        tokio::task::spawn_blocking(move || crate::automation::run_schedule_task_now(&state2, &id))
            .await;
    match result {
        Ok(Ok(rec)) => Json(serde_json::json!({
            "ok": true,
            "task": close_core::automation::schedule::model_task(&rec),
            "record": rec,
        }))
        .into_response(),
        Ok(Err(e)) => {
            let status = if e.code == "schedule_not_found" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, &e.code, &e.message)
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn api_schedule_tick(State(state): State<Arc<ServerState>>) -> Response {
    let state2 = state.clone();
    match tokio::task::spawn_blocking(move || crate::automation::run_schedule_tick(&state2)).await {
        Ok(receipts) => {
            Json(serde_json::json!({"ok": true, "delivered": receipts.len(), "receipts": receipts}))
                .into_response()
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn api_schedule_history(
    State(_state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(id) = params.get("id").filter(|s| !s.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "missing_id", "id is required");
    };
    match close_core::automation::schedule::history_for(id) {
        Ok(Some(list)) => {
            let rows: Vec<serde_json::Value> = list
                .into_iter()
                .map(|r| {
                    serde_json::json!({
                        "scheduledAt": close_core::automation::iso_utc(r.scheduled_at_ms),
                        "deliveredAt": close_core::automation::iso_utc(r.delivered_at_ms),
                        "targetSessionId": r.target_session_id,
                        "newSession": r.new_session,
                        "deliveryTaskId": r.delivery_task_id,
                        "note": r.note,
                    })
                })
                .collect();
            Json(serde_json::json!({"ok": true, "id": id, "deliveries": rows})).into_response()
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            "schedule_not_found",
            "no scheduled task with that id",
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_goal_get(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let session = auto_session(&state, &params);
    match close_core::automation::goal::get(&session) {
        Ok(Some(g)) => {
            Json(serde_json::json!({"ok": true, "session": session, "goal": g.view_value()}))
                .into_response()
        }
        Ok(None) => {
            Json(serde_json::json!({"ok": true, "session": session, "goal": null})).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_goal_create(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let session = body
        .get("session_id")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    let objective = body.get("objective").and_then(|v| v.as_str()).unwrap_or("");
    let cap = body
        .get("max_goal_rounds")
        .or_else(|| body.get("maxGoalRounds"))
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32);
    match close_core::automation::goal::create(&session, objective, cap) {
        Ok(g) => Json(serde_json::json!({"ok": true, "session": session, "goal": g.view_value()}))
            .into_response(),
        Err(e) => {
            let status = if e.code == "GOAL_ALREADY_EXISTS" {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_goal_command(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let session = body
        .get("session_id")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    let command = body.get("command").and_then(|v| v.as_str()).unwrap_or("");
    match close_core::automation::goal::run_command(&session, command) {
        Ok(mut v) => {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("ok".into(), true.into());
                obj.insert("session".into(), session.into());
            }
            Json(v).into_response()
        }
        Err(e) => {
            let status = match e.code.as_str() {
                "GOAL_NOT_FOUND" => StatusCode::NOT_FOUND,
                "GOAL_CONFLICT" => StatusCode::CONFLICT,
                "GOAL_ALREADY_EXISTS" => StatusCode::CONFLICT,
                "GOAL_INTERNAL" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_team_list(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let root = params
        .get("root")
        .or_else(|| params.get("session"))
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| auto_session(&state, &params));
    let filter = close_core::automation::team::TeamListFilter {
        status: params.get("status").cloned(),
        owner: params.get("owner").cloned(),
        unowned: params.get("unowned").and_then(|v| match v.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }),
        ready: params.get("ready").and_then(|v| match v.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }),
        cursor: params.get("cursor").and_then(|v| v.parse::<usize>().ok()),
        limit: params.get("limit").and_then(|v| v.parse::<usize>().ok()),
    };
    match close_core::automation::team::list(&root, &filter) {
        Ok(mut v) => {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("ok".into(), true.into());
                obj.insert("root".into(), root.into());
            }
            Json(v).into_response()
        }
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
    }
}

pub(super) async fn api_team_create(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let root = body
        .get("root")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    let subject = body.get("subject").and_then(|v| v.as_str()).unwrap_or("");
    let description = body
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let blocked_by: Vec<String> = body
        .get("blocked_by")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let scopes: Vec<String> = body
        .get("write_scopes")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    match close_core::automation::team::create(&root, subject, description, &blocked_by, &scopes) {
        Ok(task) => {
            Json(serde_json::json!({"ok": true, "root": root, "task": task})).into_response()
        }
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
    }
}

pub(super) async fn api_team_get(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let root = params
        .get("root")
        .or_else(|| params.get("session"))
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| auto_session(&state, &params));
    match close_core::automation::team::get(&root, &id) {
        Ok(task) => {
            Json(serde_json::json!({"ok": true, "root": root, "task": task})).into_response()
        }
        Err(e) => {
            let status = if e.code == "TEAM_TASK_NOT_FOUND" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_team_update(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let root = body
        .get("root")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    let caller = body
        .get("caller")
        .and_then(|v| v.as_str())
        .unwrap_or("root")
        .to_string();
    let action = body
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let expected_revision = body
        .get("expected_revision")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "expected_revision is required".to_string());
    let expected_revision = match expected_revision {
        Ok(v) => v,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, "TEAM_INVALID_ARGUMENT", &e),
    };
    let blocked_by = match body.get("blocked_by") {
        Some(serde_json::Value::Array(a)) => Some(
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    };
    let write_scopes = match body.get("write_scopes") {
        Some(serde_json::Value::Array(a)) => Some(
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    };
    let owner = if action == "reassign" {
        Some(
            body.get("owner")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        )
    } else {
        None
    };
    let req = close_core::automation::team::TeamUpdateRequest {
        task_id: id,
        expected_revision,
        action,
        subject: body
            .get("subject")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        description: body
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        blocked_by,
        write_scopes,
        owner,
    };
    match close_core::automation::team::update(&root, &caller, &req) {
        Ok(task) => {
            Json(serde_json::json!({"ok": true, "root": root, "task": task})).into_response()
        }
        Err(e) => {
            let status = match e.code.as_str() {
                "TEAM_TASK_NOT_FOUND" => StatusCode::NOT_FOUND,
                "TEAM_TASK_STALE_REVISION" => StatusCode::CONFLICT,
                "TEAM_INTERNAL" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_team_mode(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let root = body
        .get("root")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    match close_core::automation::team::set_enabled(&root, enabled) {
        Ok(()) => {
            Json(serde_json::json!({"ok": true, "root": root, "enabled": enabled})).into_response()
        }
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
    }
}

pub(super) async fn api_workflows_list(State(_state): State<Arc<ServerState>>) -> Response {
    match (
        close_core::automation::workflow::list_definitions(),
        close_core::automation::workflow::list_runs(50),
    ) {
        (Ok(definitions), Ok(runs)) => Json(serde_json::json!({
            "ok": true,
            "definitions": definitions,
            "runs": runs,
        }))
        .into_response(),
        (Err(e), _) | (_, Err(e)) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_workflows_save(
    State(_state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let def: close_core::automation::workflow::WorkflowDefinition =
        match serde_json::from_value(body) {
            Ok(d) => d,
            Err(e) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "WORKFLOW_INVALID",
                    &format!("invalid workflow definition: {e}"),
                )
            }
        };
    match close_core::automation::workflow::save_definition(def) {
        Ok(saved) => Json(serde_json::json!({"ok": true, "definition": saved})).into_response(),
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
    }
}

pub(super) async fn api_workflows_delete(
    State(_state): State<Arc<ServerState>>,
    Path(name): Path<String>,
) -> Response {
    match close_core::automation::workflow::delete_definition(&name) {
        Ok(true) => Json(serde_json::json!({"ok": true, "deleted": name})).into_response(),
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "WORKFLOW_NOT_FOUND",
            "no workflow definition with that name",
        ),
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
    }
}

pub(super) async fn api_workflow_runs(
    State(_state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50);
    match close_core::automation::workflow::list_runs(limit) {
        Ok(runs) => Json(serde_json::json!({"ok": true, "runs": runs})).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_workflow_run_get(
    State(_state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    match close_core::automation::workflow::get_run(&id) {
        Ok(Some(run)) => Json(serde_json::json!({"ok": true, "run": run})).into_response(),
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            "WORKFLOW_NOT_FOUND",
            "no workflow run with that id",
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_workflow_run(
    State(state): State<Arc<ServerState>>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let def = match close_core::automation::workflow::get_definition(&name) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "WORKFLOW_NOT_FOUND",
                "no workflow definition with that name",
            )
        }
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    };
    let host = match close_core::automation::workflow::global_host() {
        Some(h) => h,
        None => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "WORKFLOW_NO_HOST",
                "workflow runner is not installed",
            )
        }
    };
    let args = body.get("args").cloned().unwrap_or(serde_json::Value::Null);
    let session = body
        .get("session_id")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    // v4.0.0 (P1-5): run in the session/configured workspace, never the
    // GUI process current_dir (which is "/" for a Finder launch).
    let cwd = crate::automation::session_workspace(&state, Some(&session));
    let opts = close_core::automation::workflow::RunOptions {
        session_id: session,
        cwd,
        max_agents: None,
        background: false,
        cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let def2 = def.clone();
    let joined = tokio::task::spawn_blocking(move || {
        close_core::automation::workflow::execute_definition(&def2, &args, &opts, host.as_ref())
    })
    .await;
    match joined {
        Ok(Ok(run)) => Json(serde_json::json!({
            "ok": run.status == close_core::automation::workflow::RunStatus::Completed,
            "run": run,
        }))
        .into_response(),
        Ok(Err(e)) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn api_ralph_run(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let objective = body
        .get("objective")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let max_rounds = body
        .get("max_rounds")
        .or_else(|| body.get("maxRounds"))
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);
    let session = body
        .get("session_id")
        .or_else(|| body.get("session"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| auto_session(&state, &HashMap::new()));
    let host = match close_core::automation::workflow::global_host() {
        Some(h) => h,
        None => {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "RALPH_PROVIDER_UNAVAILABLE",
                "no fresh-agent runner is installed",
            )
        }
    };
    // v4.0.0 (P1-5): the ralph loop works in the session/configured workspace.
    let cwd = crate::automation::session_workspace(&state, Some(&session));
    let joined = tokio::task::spawn_blocking(move || {
        let settings = close_core::automation::ralph::RalphSettings::default();
        let mut runner =
            |round: &close_core::automation::ralph::RalphRound| -> Result<String, String> {
                let call = close_core::automation::workflow::AgentCall {
                    prompt: round.prompt.clone(),
                    step_id: format!("ralph-round-{}", round.round),
                    phase: Some("Fresh-agent rounds".into()),
                    item: None,
                    cwd: cwd.clone(),
                    session_id: session.clone(),
                };
                host.run_agent(&call)
            };
        close_core::automation::ralph::run_ralph(
            &objective,
            max_rounds,
            &settings,
            &session,
            &mut runner,
            &|| false,
        )
    })
    .await;
    match joined {
        Ok(Ok(result)) => Json(serde_json::json!({"ok": true, "result": result})).into_response(),
        Ok(Err(e)) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn api_webhooks_list(
    State(_state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let unread_only = params
        .get("unread")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    match (
        close_core::automation::webhook::list_rules(),
        close_core::automation::webhook::list_notifications(unread_only, 100),
    ) {
        (Ok(rules), Ok(notifications)) => Json(serde_json::json!({
            "ok": true,
            "rules": rules.iter().map(|r| r.public_value()).collect::<Vec<_>>(),
            "notifications": notifications,
            "unread": notifications.iter().filter(|n| !n.read).count(),
        }))
        .into_response(),
        (Err(e), _) | (_, Err(e)) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_webhooks_create(
    State(_state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let secret = body
        .get("secret")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let event_filter = body
        .get("event_filter")
        .or_else(|| body.get("eventFilter"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let action_json = body
        .get("action")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let action = match crate::automation::action_from_json(&action_json) {
        Ok(a) => a,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_action", &e),
    };
    match close_core::automation::webhook::create_rule(name, secret, event_filter, action) {
        Ok(rule) => {
            Json(serde_json::json!({"ok": true, "rule": rule.public_value()})).into_response()
        }
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.code, &e.message),
    }
}

pub(super) async fn api_webhook_get(
    State(_state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    match close_core::automation::webhook::get_rule(&id) {
        Ok(Some(rule)) => {
            Json(serde_json::json!({"ok": true, "rule": rule.public_value()})).into_response()
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "no webhook rule with that id",
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_webhook_patch(
    State(_state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    use close_core::automation::webhook::RulePatch;
    let mut patch = RulePatch::default();
    if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
        patch.name = Some(name.to_string());
    }
    if let Some(secret) = body.get("secret") {
        patch.secret = Some(secret.as_str().map(str::to_string));
    }
    if let Some(ef) = body.get("event_filter").or_else(|| body.get("eventFilter")) {
        patch.event_filter = Some(ef.as_str().map(str::to_string));
    }
    if let Some(action) = body.get("action") {
        match crate::automation::action_from_json(action) {
            Ok(a) => patch.action = Some(a),
            Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_action", &e),
        }
    }
    if let Some(enabled) = body.get("enabled").and_then(|v| v.as_bool()) {
        patch.enabled = Some(enabled);
    }
    match close_core::automation::webhook::update_rule(&id, &patch) {
        Ok(rule) => {
            Json(serde_json::json!({"ok": true, "rule": rule.public_value()})).into_response()
        }
        Err(e) => {
            let status = if e.code == "not_found" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, &e.code, &e.message)
        }
    }
}

pub(super) async fn api_webhook_delete(
    State(_state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    match close_core::automation::webhook::delete_rule(&id) {
        Ok(true) => {
            Json(serde_json::json!({"ok": true, "id": id, "deleted": true})).into_response()
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "no webhook rule with that id",
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_webhook_test(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    let state2 = state.clone();
    let joined =
        tokio::task::spawn_blocking(move || crate::automation::test_webhook_rule(&state2, &id))
            .await;
    match joined {
        Ok(Ok(dispatch)) => {
            Json(serde_json::json!({"ok": true, "dispatch": dispatch})).into_response()
        }
        Ok(Err(e)) => {
            let status = if e.code == "not_found" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, &e.code, &e.message)
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}

pub(super) async fn api_webhook_notifications(
    State(_state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let unread_only = params
        .get("unread")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100);
    match close_core::automation::webhook::list_notifications(unread_only, limit) {
        Ok(n) => Json(serde_json::json!({
            "ok": true,
            "notifications": n,
            "unread": close_core::automation::webhook::unread_count().unwrap_or(0),
        }))
        .into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_webhook_notifications_read(
    State(_state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if body.get("all").and_then(|v| v.as_bool()).unwrap_or(false) {
        return match close_core::automation::webhook::mark_all_notifications_read() {
            Ok(n) => Json(serde_json::json!({"ok": true, "read": n})).into_response(),
            Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
        };
    }
    let Some(id) = body.get("id").and_then(|v| v.as_str()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_id",
            "id or all:true is required",
        );
    };
    match close_core::automation::webhook::mark_notification_read(id) {
        Ok(changed) => Json(serde_json::json!({"ok": true, "changed": changed})).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.code, &e.message),
    }
}

pub(super) async fn api_webhook_trigger(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let event = headers
        .get("x-close-event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let signature = headers
        .get("x-close-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let raw = body.to_vec();
    let state2 = state.clone();
    let id2 = id.clone();
    let joined = tokio::task::spawn_blocking(move || {
        crate::automation::dispatch_webhook_http(&state2, &id2, &event, &raw, &signature)
    })
    .await;
    match joined {
        Ok(Ok(dispatch)) => {
            Json(serde_json::json!({"ok": true, "dispatch": dispatch})).into_response()
        }
        Ok(Err(e)) => {
            let status = match e.code.as_str() {
                "not_found" => StatusCode::NOT_FOUND,
                "missing_secret" | "missing_signature" | "bad_signature" => {
                    StatusCode::UNAUTHORIZED
                }
                "disabled" | "event_mismatch" => StatusCode::CONFLICT,
                "action_failed" => StatusCode::BAD_GATEWAY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            error_response(status, &e.code, &e.message)
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}
