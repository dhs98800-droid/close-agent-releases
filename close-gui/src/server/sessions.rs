use super::*;

/// GET /api/history —conversation history for the active session.
/// Supports `?session=<id>` to switch the active session and return its history,
/// plus pagination: `?limit=<n>` (default 60) returns the most recent `n`
/// entries; `?before_id=<seq>` returns the `n` entries strictly older than that
/// seq (for lazy "load earlier" paging). A full fetch is used when no limit is
/// given (backward compatible).
///
/// v3.0.11 (audit P2-7): the query name is `before_id` for compatibility with
/// the sidebar, whose `historyOldestSeq` is `HistoryEntry::seq` (NOT the
/// SQLite row id) — so the value is compared against `e.seq`. A malformed
/// `before_id` is a 400 `bad_before_id`, the same contract `limit` has.
pub(super) async fn api_history(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    // v1.0.104 (audit **C-08 / F-07**): the session id in the REQUEST is the
    // key. 1.0.104 wrote the request's session into a process-GLOBAL slot and
    // then read the transcript back out of that slot, so two browser tabs (or
    // the Tauri shell plus the CLI) fought over one slot and one client could
    // be served the OTHER client's transcript. The global is now only a
    // fallback for legacy clients that omit the parameter.
    let sid = params
        .get("session")
        .cloned()
        .unwrap_or_else(|| state.active_session_id());
    let all = state.history_for(&sid);
    // v3.0.6 (I-39): "not given" and "given but unparseable" are different
    // answers. `limit=-1` or `limit=abc` used to fall through to 0 = EVERYTHING,
    // so a lazy-loading client asking for a page got the whole transcript (a few
    // MB of JSON) and the response still said x-close-truncated: 0.
    let limit: usize = match params.get("limit") {
        None => 0,
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_limit",
                    "limit must be a non-negative integer (0 = the whole transcript)",
                )
            }
        },
    };
    // v3.0.11 (audit P2-7): validate `before_id` even when `limit` is absent,
    // so a typo fails loudly instead of silently returning the whole transcript.
    let before: Option<i64> = match params.get("before_id") {
        None => None,
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(n) if n >= 0 => Some(n),
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_before_id",
                    "before_id must be a non-negative integer (the entry seq to page before)",
                )
            }
        },
    };
    let total = all.len();
    let mut truncated = false;
    let out: Vec<crate::dto::HistoryEntry> = if limit == 0 {
        all
    } else {
        let mut slice: Vec<crate::dto::HistoryEntry> = match before {
            Some(seq) => all.into_iter().filter(|e| e.seq < seq).collect(),
            None => all,
        };
        if slice.len() > limit {
            truncated = true;
            let keep = slice.split_off(slice.len() - limit); // keep the newest `limit`
            keep
        } else {
            slice
        }
    };
    // v1.0.104 (audit **F-13**): say out loud that the window cut the
    // transcript. 1.0.104 silently returned the newest 60 rows, so a
    // tool-heavy run simply lost its older tool cards with only a nearly
    // invisible "load earlier" button as an affordance.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "x-close-truncated",
        axum::http::HeaderValue::from_static(if truncated { "1" } else { "0" }),
    );
    if let Ok(v) = axum::http::HeaderValue::from_str(&total.to_string()) {
        headers.insert("x-close-total", v);
    }
    (headers, Json(out)).into_response()
}

/// POST /api/session/active —switch the active session (body {session_id}).
///
/// v3.0.6 (I-06): the id used to be stored unchecked. A ghost id then made every
/// later `/api/chat` that omits `session_id` fall back to it, so the turn
/// streamed normally, every persist failed, and the whole exchange vanished on
/// refresh while the HTTP surface answered 200 throughout. An id nobody has is
/// now a 404, the same answer `/api/chat` gives.
pub(super) async fn api_session_active(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<crate::dto::ActiveSessionRequest>,
) -> Response {
    match state.db.session_exists(&req.session_id) {
        Ok(true) => {}
        Ok(false) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "that conversation does not exist",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "session/active: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    state.set_active_session(req.session_id);
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// P17 task 4: POST /api/session/truncate — truncate history to before the given
/// message id (for user-message retract-and-edit). Also cancels a running task.
pub(super) async fn api_session_truncate(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let session = req
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let msg_id = req.get("message_id").and_then(|v| v.as_i64()).unwrap_or(0);
    if session.is_empty() || msg_id <= 0 {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "session_id and message_id required",
        );
    }
    // v3.0.11 (audit P2-8): truncating a conversation that does not exist used
    // to delete 0 rows and answer {ok:true}. A write route naming a ghost id
    // must say 404, not tell the UI the retract worked.
    match state.db.session_exists(&session) {
        Ok(true) => {}
        Ok(false) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "that conversation does not exist",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "truncate: session lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to look up the conversation",
            );
        }
    }
    // Cancel any running task so its output doesn't re-populate after truncation.
    // v1.0.103: Cancel is ASYNC — the worker still persists its tail text,
    // reasoning, tool rows and gist AFTER the flag is set. Truncating before it
    // settles let those writes land after the DELETE, reviving the retracted
    // round in the DB (model-visible) while the UI had already reloaded without
    // it. Wait for the worker to reach a terminal status first; every persist
    // happens before that status is published.
    // v3.0.11 (audit B1): the global snapshot and the global Cancel belonged
    // to the single-session era. With two conversations running, (a) Cancel
    // killed BOTH (and the process-wide stop flag), and (b) once the other
    // conversation finished, the snapshot said `completed` — so a still-running
    // target was neither cancelled nor awaited, and its tail landed after the
    // DELETE. Both questions are per-session: cancel only THIS conversation and
    // wait on its own `turn_running` flag (the same contract session delete uses).
    if state.turn_running(&session) {
        let _ = state.command_tx.send(AgentCommand::CancelSession {
            session: session.clone(),
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while state.turn_running(&session) {
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(session_id = %session, "truncate: worker did not settle within 8s; truncating anyway");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    match state.db.truncate_messages_from(&session, msg_id) {
        Ok(n) => {
            // v1.0.103: the gist header must not keep quoting the retracted
            // question back to the model on the next turn.
            if let Err(e) = state.db.refresh_gist_after_truncate(&session) {
                tracing::warn!(error = %e, "truncate: gist refresh failed");
            }
            tracing::info!(session_id = %session, removed = n, "history truncated");
            // Other windows/tabs on this session must reload too.
            state.broadcast(AgentEvent::ResyncNeeded { task_id: None });
            Json(serde_json::json!({ "ok": true, "removed": n })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "truncate failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to truncate history",
            )
        }
    }
}

/// P28: GET /api/reasoning — the session's effective reasoning state for the
/// chat-header indicator: per-session override (null = follow profile) plus the
/// profile-resolved enabled/effort values.
pub(super) async fn api_reasoning_get(
    State(state): State<Arc<ServerState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let sid = params
        .get("session_id")
        .cloned()
        .unwrap_or_else(|| state.active_session_id());
    // P33: persisted override is loaded into memory on startup; fall back to the
    // DB directly in case this server instance started before the toggle.
    let override_val = if sid.is_empty() {
        None
    } else {
        let mem = state.session_reasoning.lock().get(&sid).copied().flatten();
        mem.or_else(|| state.db.session_reasoning(&sid).ok().flatten())
    };
    let cfg = close_core::config::Config::load_auto();
    // v3.0.5 (B-16): the model is GLOBAL, so the header reads the same resolver
    // every other surface reads. The session binding used to win here, which is
    // why the top bar could show one model while the advisor kept another.
    let active_name = global_active_profile(&cfg);
    let profile = cfg
        .profiles
        .iter()
        .find(|p| p.name == active_name)
        .or_else(|| cfg.profiles.first());
    // Resolve the concrete model + endpoint, then let the thinking engine report
    // what this model really supports (native thinking? which intensity tiers?).
    let (model, base_url, reasoning_mode, effort, thinking_wire) = match profile {
        Some(p) => (
            p.model.clone(),
            p.base_url.clone(),
            p.reasoning,
            p.effort.as_str().to_string(),
            p.thinking_wire.clone(),
        ),
        None => {
            let model_name = cfg
                .model
                .as_ref()
                .map(|m| m.model_name.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_default();
            let base_url = cfg
                .model
                .as_ref()
                .map(|m| m.base_url.clone())
                .unwrap_or_default();
            (
                model_name,
                base_url,
                close_core::config::ReasoningMode::Auto,
                "high".to_string(),
                String::new(),
            )
        }
    };
    // User presets participate in the same resolver as explicit profile wires.
    // This value is shared with runtime provider construction, so UI and wire
    // behavior cannot disagree.
    let thinking_wire = profile
        .map(|p| cfg.thinking_wire_for_profile(p))
        .unwrap_or(thinking_wire);
    // v1.0.71: resolve capability through the profile's dialect override so a
    // relay endpoint reports the tiers its UPSTREAM accepts instead of none.
    let native =
        close_core::thinking::is_native_thinking_capable_with(&model, &base_url, &thinking_wire);
    let enabled = match reasoning_mode {
        close_core::config::ReasoningMode::On => true,
        close_core::config::ReasoningMode::Off => false,
        close_core::config::ReasoningMode::Auto => native,
    };
    let mode = format!("{:?}", reasoning_mode).to_lowercase();
    let efforts = profile
        .map(|p| cfg.supported_efforts_for_profile(p))
        .unwrap_or_else(|| {
            close_core::thinking::supported_efforts_with(&model, &base_url, &thinking_wire)
        });
    let can_disable =
        close_core::thinking::can_disable_thinking_with(&model, &base_url, &thinking_wire);
    // Which dialect was actually selected — lets Settings show "auto (detected:
    // anthropic)" rather than making the user guess what the app decided.
    let detected = close_core::thinking::capability_for_with(&model, &base_url, &thinking_wire);
    Json(serde_json::json!({
        "ok": true,
        "session_id": sid,
        "override": override_val,
        "mode": mode,
        "enabled": enabled,
        "effort": effort,
        "native": native,
        "efforts": efforts,
        "can_disable": can_disable,
        "thinking_wire": thinking_wire,
        "detected_wire": detected.wire.as_name(),
        "wire_options": close_core::thinking::wire_names(),
    }))
    .into_response()
}

/// P28: POST /api/reasoning — set/clear the per-session reasoning override.
/// Body: { "session_id": "...", "on": true|false|null }
pub(super) async fn api_reasoning_post(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let session = req
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if session.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "session_id required",
        );
    }
    let on = match req.get("on") {
        Some(serde_json::Value::Bool(b)) => Some(*b),
        _ => None,
    };
    // v3.0.6 (I-30): the map is keyed by a client-supplied string and used to
    // accept any of them, so a loop of POSTs with random ids grew both this map
    // and the sessions table without bound. A toggle belongs to a conversation,
    // so a conversation must exist.
    match state.db.session_exists(&session) {
        Ok(true) => {}
        Ok(false) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "that conversation does not exist",
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "reasoning: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    state.session_reasoning.lock().insert(session.clone(), on);
    // P33: persist so the toggle survives an app restart.
    let _ = state.db.set_session_reasoning(&session, on);
    tracing::info!(session_id = %session, ?on, "session reasoning override set");
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// G3: GET /api/sessions/running —session ids currently running concurrently.
/// Powers the isolation view (running badge + per-session Stop) in the UI.
pub(super) async fn api_sessions_running() -> Json<serde_json::Value> {
    Json(
        serde_json::json!({ "ok": true, "running": close_core::session_kernel::running_snapshot() }),
    )
}

/// POST /api/close/session — reopen the most recent Close conversation, or
/// start a fresh one with `?new=1`.
///
/// v1.6.2: this used to ALWAYS return the existing conversation, so the
/// sidebar's "New task → Close" silently reopened it and the user saw nothing
/// new. Items, the rail and the completion-summary token are already keyed by
/// owner session (items::item_for_session, /api/close/state?session=…), so a
/// second Close conversation is scoped correctly without any protocol change.
pub(super) async fn api_close_session(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<CloseSessionQuery>,
) -> Response {
    let fresh = matches!(q.new.as_deref(), Some("1") | Some("true"));
    if !fresh {
        match state.db.latest_close_session() {
            Ok(Some(id)) => {
                return Json(serde_json::json!({ "ok": true, "session_id": id })).into_response()
            }
            Ok(None) => {}
            Err(e) => {
                tracing::error!(error = %e, "find close session failed");
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    "database error",
                );
            }
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    if let Err(e) = state.db.create_session_kind(&id, "Close", &ts, "close") {
        tracing::error!(error = %e, "create close session failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to create the Close conversation",
        );
    }
    tracing::info!(session = %id, fresh, "close conversation created");
    Json(serde_json::json!({ "ok": true, "session_id": id })).into_response()
}

/// GET /api/close/state?session=… — the rail's read model: the item, its tasks
/// (planned / queued / running / needs_you / done / stopped) and the counters.
pub(super) async fn api_close_state(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<CloseStateQuery>,
) -> Response {
    let sid = q.session.unwrap_or_default();
    if sid.trim().is_empty() {
        return Json(serde_json::json!({ "ok": true, "close": false })).into_response();
    }
    let kind = match state.db.session_kind(&sid) {
        Ok(k) => k,
        Err(e) => {
            // v3.1.2 follow-up: a DB failure is not "this is an ordinary chat".
            // Treating it as one hid the rail and stopped its poller.
            tracing::error!(error = %e, "close state: session kind lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to read the conversation",
            );
        }
    };
    if kind != "close" {
        return Json(serde_json::json!({ "ok": true, "close": false })).into_response();
    }
    match crate::items::item_for_session(&state.db, &sid) {
        Ok(Some(item)) => match crate::items::get_item(&state.db, &item.id) {
            Ok(Some(detail)) => Json(serde_json::json!({
                "ok": true,
                "close": true,
                "item": detail,
            }))
            .into_response(),
            Ok(None) => {
                Json(serde_json::json!({ "ok": true, "close": true, "item": null })).into_response()
            }
            Err(e) => {
                // v3.1.2 follow-up: a DB failure is not "no item yet"; swallowing
                // it hid the rail as if the Close conversation was empty.
                tracing::error!(error = %e, "close state: read item failed");
                error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    "failed to read the item",
                )
            }
        },
        Ok(None) => {
            Json(serde_json::json!({ "ok": true, "close": true, "item": null })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "read close item failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to read the item",
            )
        }
    }
}

/// GET /api/items — every item, newest first, with its task counters.
pub(super) async fn api_items_list(State(state): State<Arc<ServerState>>) -> Response {
    match crate::items::list_items(&state.db) {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "list items failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to list items",
            )
        }
    }
}

/// POST /api/items — create one item (title + goal + optional project dir).
pub(super) async fn api_items_create(
    State(state): State<Arc<ServerState>>,
    BomJson(req): BomJson<ItemCreateBody>,
) -> Response {
    // v3.0.11 (audit P2-9): only VALIDATION is a 400. create_item's only
    // validation is the non-empty title; every later failure is SQLite, which
    // must be a 500 db_error instead of blaming the caller's input.
    let title = req.title.trim();
    if title.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "item_invalid",
            "an item needs a title",
        );
    }
    match crate::items::create_item(&state.db, title, &req.goal, &req.cwd) {
        Ok(item) => Json(serde_json::json!({ "ok": true, "item": item })).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "create item failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to create the item",
            )
        }
    }
}

/// GET /api/items/:id — the item plus its task rows (each has a session id).
pub(super) async fn api_item_get(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    match crate::items::get_item(&state.db, &id) {
        Ok(Some(detail)) => Json(serde_json::json!({ "ok": true, "item": detail })).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "not_found", "item not found"),
        Err(e) => {
            tracing::error!(error = %e, "get item failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to read item",
            )
        }
    }
}

/// POST /api/items/:id/dispatch — create an independent session for one task
/// and hand it to the runtime. Concurrency is per-session, so two dispatches
/// really do run side by side.
pub(super) async fn api_item_dispatch(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    BomJson(req): BomJson<ItemDispatchBody>,
) -> Response {
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "task_invalid",
            "a task needs a title",
        );
    }
    let detail = match crate::items::get_item(&state.db, &id) {
        Ok(Some(d)) => d,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "not_found", "item not found"),
        Err(e) => {
            tracing::error!(error = %e, "dispatch: read item failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to read item",
            );
        }
    };
    let session_id = uuid::Uuid::new_v4().to_string();
    let task_id = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    let session_title: String = format!("[Close] {title}").chars().take(80).collect();
    if let Err(e) = state
        .db
        .create_session_kind(&session_id, &session_title, &ts, "close_task")
    {
        tracing::error!(error = %e, "dispatch: create session failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to create the task session",
        );
    }
    // The prompt carries the GOAL, not just the task: a worker session has no
    // access to the item, and a goal-less task is how scope drifts.
    let prompt = crate::close_ops::item_task_prompt(
        &detail.item.title,
        &detail.item.goal,
        &title,
        "",
        &req.prompt,
        &detail.item.cwd,
    );
    if let Err(e) = crate::items::dispatch_task(&state.db, &id, &session_id, &title, &prompt) {
        tracing::error!(error = %e, "dispatch: insert task row failed");
        // v3.1.2 follow-up: the session row was created before the task row;
        // if the task could not be recorded, remove the session so a failed
        // dispatch leaves no orphan close_task conversation behind.
        let _ = state.db.delete_session(&session_id);
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to record the task",
        );
    }
    let sent = state.command_tx.send(AgentCommand::Chat {
        task_id: task_id.clone(),
        session_id: session_id.clone(),
        input: prompt,
        mode: crate::dto::AgentMode::Do,
        attachments: Vec::new(),
        already_persisted: false,
    });
    if sent.is_err() {
        let _ = crate::items::settle_task(
            &state.db,
            &session_id,
            "failed",
            "the runtime is not accepting tasks",
        );
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime_down",
            "the agent runtime is not running",
        );
    }
    tracing::info!(item = %id, session = %session_id, "item task dispatched");
    Json(serde_json::json!({
        "ok": true,
        "item_id": id,
        "session_id": session_id,
        "task_id": task_id,
    }))
    .into_response()
}

/// POST /api/items/:id/status — the panel's explicit "mark done / reopen".
pub(super) async fn api_item_status(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    BomJson(req): BomJson<ItemStatusBody>,
) -> Response {
    // v3.0.11 (audit P2-9): validate the status here so 400 means bad input
    // and a SQLite failure is reported as 500 db_error (it used to be 400
    // item_invalid for every error, including a broken database).
    let status = req.status.trim();
    if !matches!(
        status,
        crate::items::ITEM_TODO | crate::items::ITEM_IN_PROGRESS | crate::items::ITEM_DONE
    ) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "item_invalid",
            &format!("unknown item status: {}", req.status),
        );
    }
    match crate::items::set_item_status(&state.db, &id, status) {
        Ok(true) => Json(ApiOk {
            ok: true,
            task_id: None,
        })
        .into_response(),
        // v3.0.6 (I-07): no row moved, so there is no such item. Answering
        // {ok:true} told the user a task was marked done that does not exist.
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "item_not_found",
            "that item does not exist",
        ),
        Err(e) => {
            tracing::error!(error = %e, item = %id, "set item status failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to update the item status",
            )
        }
    }
}

/// POST /api/items/:id/tasks/:sid/cancel — stop ONE dispatched task. It cancels
/// that session only; the user's other conversations are untouched.
/// POST /api/items/{id}/stop-all — v4.3.0 unified pause.
///
/// Stops EVERY dispatched task of the item (queued, running, needs_you) in one
/// consistent transition: rows become stopped, the brief records the pause, the
/// item status is recomputed, and the runtime is told to cancel each worker
/// session (which also drops queued work and resolves parked approvals/asks).
/// Planned rows were never dispatched and are left untouched.
pub(super) async fn api_item_stop_all(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    let detail = match crate::items::get_item(&state.db, &id) {
        Ok(Some(d)) => d,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "not_found", "item not found"),
        Err(e) => {
            tracing::error!(error = %e, item = %id, "stop-all: read item failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to read item",
            );
        }
    };
    let stopped = match crate::items::stop_all_tasks(&state.db, &id) {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!(error = %e, item = %id, "stop-all: update failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to stop the tasks",
            );
        }
    };
    let mut cancelled = 0usize;
    let mut runtime_down = false;
    for task in &stopped {
        match state.command_tx.send(AgentCommand::CancelSession {
            session: task.session_id.clone(),
        }) {
            Ok(()) => cancelled += 1,
            Err(_) => runtime_down = true,
        }
    }
    if let Ok(Some(owner)) = crate::items::owner_for_item(&state.db, &id) {
        state.broadcast(crate::events::AgentEvent::CloseStateChanged { session_id: owner });
    }
    let rows: Vec<serde_json::Value> = stopped
        .iter()
        .map(|t| {
            serde_json::json!({
                "session_id": t.session_id,
                "title": t.title,
                "status": crate::items::TASK_STOPPED,
            })
        })
        .collect();
    tracing::info!(
        item = %id,
        stopped = stopped.len(),
        cancelled,
        runtime_down,
        "close unified pause requested"
    );
    Json(serde_json::json!({
        "ok": true,
        "item_id": id,
        "item_status": detail.item.status,
        "stopped_count": rows.len(),
        "stopped": rows,
        "cancelled": cancelled,
        "runtime_down": runtime_down,
    }))
    .into_response()
}

pub(super) async fn api_item_task_cancel(
    State(state): State<Arc<ServerState>>,
    Path((id, sid)): Path<(String, String)>,
) -> Response {
    let detail = match crate::items::get_item(&state.db, &id) {
        Ok(Some(d)) => d,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "not_found", "item not found"),
        // v3.0.11 (audit P2-9): a DB read failure is 500, not "item not found".
        Err(e) => {
            tracing::error!(error = %e, item = %id, "cancel task: read item failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to read item",
            );
        }
    };
    let Some(task) = detail.tasks.iter().find(|t| t.session_id == sid) else {
        return error_response(StatusCode::NOT_FOUND, "not_found", "task not found");
    };
    // v3.1.2 follow-up: the old handler discarded the transport result and
    // answered {ok:true} for anything that existed. A planned row (pseudo
    // session "plan:…") and an already-finished task could never move, and
    // when the runtime was down nothing heard the cancel — the UI was told
    // "stopped" for work that kept running (or stayed queued forever).
    if task.status == crate::items::TASK_PLANNED {
        return error_response(
            StatusCode::CONFLICT,
            "task_planned",
            "a planned task has not been dispatched yet; re-plan to remove it",
        );
    }
    if matches!(
        task.status.as_str(),
        crate::items::TASK_DONE | crate::items::TASK_STOPPED | crate::items::TASK_REVIEWING
    ) {
        return error_response(
            StatusCode::CONFLICT,
            "task_finished",
            "the task has already finished",
        );
    }
    if state
        .command_tx
        .send(AgentCommand::CancelSession { session: sid })
        .is_err()
    {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime_down",
            "the agent runtime is not running; the task cannot be cancelled",
        );
    }
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// G3: POST /api/sessions/:id/cancel —cancel ONE running session, leaving other
/// concurrently-running sessions untouched.
pub(super) async fn api_session_cancel(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    // v5.3.1: Stop pauses a live Cruise chain (Cruise stays on, resumable).
    // Done here as well as in the runtime arm, so the paused state is
    // recorded even when no worker is attached and every window syncs.
    state.cruise_pause_on_stop(&id);
    // v3.0.6 (I-32): a failed send used to be swallowed, so "stopped" was
    // reported for a worker that never heard it. The chat route already answers
    // 503 worker_down in exactly this situation.
    if state
        .command_tx
        .send(AgentCommand::CancelSession {
            session: id.clone(),
        })
        .is_err()
    {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "worker_down",
            "the runtime is not running; the task cannot be cancelled",
        );
    }
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// v5.3.1: GET /api/sessions/{id}/cruise - the conversation's Cruise Mode
/// state plus the guardrail numbers the UI explains.
pub(super) async fn api_session_cruise_get(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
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
            tracing::error!(error = %e, "cruise get: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    if let Err(e) = state.db.session_cruise(&id) {
        tracing::error!(error = %e, session = %id, "cruise get: read failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "could not read Cruise state",
        );
    }
    // v5.3.1: the full UI view - persisted flag, live chain phase, current
    // round, guard usage and the last outcome (so a refreshed window still
    // shows why the chain paused or finished).
    let st = state.cruise_status(&id);
    Json(cruise_state_json(&id, &st)).into_response()
}

/// v5.3.1: one conversation's Cruise state as the REST API returns it.
fn cruise_state_json(id: &str, st: &crate::state::CruiseStatus) -> serde_json::Value {
    let last = st.last.as_ref().map(|l| {
        serde_json::json!({
            "code": l.code,
            "message": l.message,
            "round": l.round,
        })
    });
    let limits = crate::state::cruise_limits_now();
    // A resumed "Continue" round starts the guard at zero; it is shown as
    // round 1 for the UI while the first automatic continuation is also
    // round 1 in the guard (the resumed round does not consume a round slot).
    let display_round = if st.phase == "cruising" && st.round == 0 {
        1
    } else {
        st.round
    };
    serde_json::json!({
        "ok": true,
        "session_id": id,
        "enabled": st.enabled,
        "state": st.phase,
        "round": display_round,
        "last_round": st.last_round,
        "stalls": st.stalls,
        "tokens_used": st.tokens_used,
        "elapsed_secs": st.elapsed_secs,
        "last_outcome": last,
        "limits": {
            "max_rounds": limits.max_rounds,
            "max_stalls": limits.max_stalls,
            "token_budget": limits.token_budget,
            "continue_prompt": close_core::cruise::CRUISE_CONTINUE_PROMPT,
            // Alias kept for one release so older pages keep reading a ceiling.
            "max_continuations": limits.max_rounds,
        },
    })
}

/// v5.3.1: POST /api/sessions/{id}/cruise.
///
/// Body is either the legacy `{"enabled": bool}` or an explicit
/// `{"action": "on" | "off" | "pause" | "resume"}`:
///   * on     - switch Cruise on (armed, fresh chain);
///   * off    - switch it off for good (cancels a live round, drops the chain);
///   * pause  - pause a live chain and keep Cruise on so it can be resumed;
///   * resume - start a fresh automatic round (round 1) on a paused/armed
///              conversation.
pub(super) async fn api_session_cruise_post(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<serde_json::Value>,
) -> Response {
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
            tracing::error!(error = %e, "cruise post: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    let action = match req.get("action").and_then(|v| v.as_str()) {
        Some(a) => a.to_string(),
        None => match req.get("enabled") {
            Some(serde_json::Value::Bool(true)) => "on".to_string(),
            Some(serde_json::Value::Bool(false)) => "off".to_string(),
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "body needs action (on|off|pause|resume) or enabled (bool)",
                )
            }
        },
    };
    match action.as_str() {
        "on" => {
            state.cruise_enable(&id);
        }
        "off" => {
            let running = state.turn_running(&id);
            state.cruise_turn_off(&id);
            if running {
                let _ = state.command_tx.send(AgentCommand::CancelSession {
                    session: id.clone(),
                });
            }
        }
        "pause" => {
            let running = state.turn_running(&id);
            state.cruise_pause(
                &id,
                close_core::cruise::CruiseStopReason::Cancelled.as_wire(),
                Some("Cruise paused: you stopped the turn. Send a message or /cruise resume to continue."),
            );
            if running {
                let _ = state.command_tx.send(AgentCommand::CancelSession {
                    session: id.clone(),
                });
            }
        }
        "resume" => {
            if !state.db.session_cruise(&id).unwrap_or(false) {
                return error_response(
                    StatusCode::CONFLICT,
                    "cruise_off",
                    "Cruise Mode is off; switch it on first",
                );
            }
            let mode = match req.get("mode").and_then(|v| v.as_str()) {
                Some("plan") => crate::dto::AgentMode::Plan,
                Some("do") => crate::dto::AgentMode::Do,
                _ => match state.db.session_mode(&id).unwrap_or_default().as_str() {
                    "plan" => crate::dto::AgentMode::Plan,
                    _ => crate::dto::AgentMode::Do,
                },
            };
            match state.cruise_resume(&id) {
                Ok(()) => {}
                Err(e) => {
                    tracing::error!(error = %e, session = %id, "cruise resume: persist failed");
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "db_error",
                        "could not persist the Cruise chain",
                    );
                }
            }
            // A round the user just stopped can still be winding down for a
            // moment (a blocking provider call returns, then the turn ends).
            // Wait briefly for the scope to free so the resumed round is not
            // skipped as "session busy".
            let mut waited_ms = 0u64;
            while state.turn_running(&id) && waited_ms < 20_000 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                waited_ms += 100;
            }
            if state.turn_running(&id) {
                state.cruise_pause(
                    &id,
                    "busy",
                    Some("Cruise paused: the conversation was still busy. Resume again when it stops."),
                );
                let st = state.cruise_status(&id);
                return Json(cruise_state_json(&id, &st)).into_response();
            }
            let new_task = uuid::Uuid::new_v4().to_string();
            state.mark_cruise_pending(&new_task);
            let sent = state.command_tx.send(AgentCommand::Chat {
                task_id: new_task.clone(),
                session_id: id.clone(),
                input: close_core::cruise::CRUISE_CONTINUE_PROMPT.to_string(),
                mode,
                attachments: Vec::new(),
                already_persisted: false,
            });
            if sent.is_err() {
                state.clear_cruise_pending(&new_task);
                state.cruise_pause(
                    &id,
                    "worker_unavailable",
                    Some("Cruise paused: the runtime worker is unavailable."),
                );
                return error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "worker_down",
                    "runtime worker unavailable",
                );
            }
            let limits = crate::state::cruise_limits_now();
            state.broadcast(AgentEvent::CruiseContinued {
                session_id: id.clone(),
                task_id: new_task,
                // The resumed round is shown as round 1 but stays out of the
                // automatic-round quota (the guard starts at zero).
                round: 1,
                max_rounds: limits.max_rounds,
                tokens_used: 0,
                elapsed_secs: 0,
            });
        }
        other => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("unknown Cruise action: {other}"),
            )
        }
    }
    let st = state.cruise_status(&id);
    Json(cruise_state_json(&id, &st)).into_response()
}

/// v1.3.0: fork a conversation at a message boundary.
///
/// A fork copies the prefix and leaves the source untouched — the non-destructive
/// alternative to truncate. Body: {"from": <message id>} (omit = fork everything).
pub(super) async fn api_session_fork(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let from = req.get("from").and_then(|v| v.as_i64());
    // v3.0.11 (audit P2-8/P2-9): fork_session bails with its own anyhow error
    // both for "no such conversation" and for a SQLite failure, and the handler
    // mapped BOTH to 400 fork_failed. Ask existence first (404 / 500 on lookup
    // failure); then any fork error is a database failure -> 500 db_error.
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
            tracing::error!(error = %e, "fork session: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    let new_id = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    match state.db.fork_session(&id, from, &new_id, &ts) {
        Ok(n) => {
            Json(serde_json::json!({ "ok": true, "id": new_id, "messages": n })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, session = %id, "fork session failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to fork the conversation",
            )
        }
    }
}

/// v3.2: GET /api/sessions/:id/events — the append-only session event log.
/// Query: type=<event type>, after_seq=<n>, limit=<n>.
pub(super) async fn api_session_events(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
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
            tracing::error!(error = %e, "session events: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    let type_filter = params
        .get("type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let after_seq: Option<i64> = match params.get("after_seq") {
        None => None,
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(n) if n >= 0 => Some(n),
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_after_seq",
                    "after_seq must be a non-negative integer",
                )
            }
        },
    };
    let limit: Option<usize> = match params.get("limit") {
        None => None,
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(n) if (1..=5000).contains(&n) => Some(n),
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_limit",
                    "limit must be an integer between 1 and 5000",
                )
            }
        },
    };
    let all = match state.db.session_events(&id, None, None, None) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "session events: read failed");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "read failed");
        }
    };
    let total_all = all.len();
    let mut events = match state
        .db
        .session_events(&id, type_filter.as_deref(), after_seq, limit)
    {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "session events: filtered read failed");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "read failed");
        }
    };
    if type_filter.is_none() && after_seq.is_none() && limit.is_none() {
        events = all;
    }
    let header = state.db.session_header(&id).ok().flatten();
    let format_version = state.db.session_format_version(&id).unwrap_or(0);
    Json(serde_json::json!({
        "ok": true,
        "session_id": id,
        "format_version": format_version,
        "header": header,
        "total": total_all,
        "returned": events.len(),
        "events": events,
    }))
    .into_response()
}

/// v3.2: GET /api/sessions/:id/telemetry — stats folded from the event log.
pub(super) async fn api_session_telemetry(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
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
            tracing::error!(error = %e, "session telemetry: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    match state.db.session_telemetry(&id) {
        Ok(t) => {
            let header = state.db.session_header(&id).ok().flatten();
            Json(serde_json::json!({ "ok": true, "header": header, "telemetry": t }))
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "session telemetry failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "telemetry failed",
            )
        }
    }
}

/// The attachment filename for a validated session id. Only ASCII letters, digits,
/// '-' and '_' survive, so the id can never inject a quote, slash or newline
/// into Content-Disposition; the validated id is still the only input.
pub(super) fn export_attachment_filename(session: &str, ext: &str) -> String {
    let mut safe: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if safe.is_empty() {
        safe.push_str("session");
    }
    format!("close-session-{safe}.{ext}")
}

/// GET /api/sessions/:id/export?format=json|md — the structured, offline-
/// replayable session export, byte-for-byte the payload `close export` prints.
/// The id is checked as one safe path component before it reaches the exporter
/// (which also refuses traversal); the body is UTF-8 with an attachment
/// filename that only carries [A-Za-z0-9_-].
pub(super) async fn api_session_export(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Query(q): Query<SessionExportQuery>,
) -> Response {
    let format = q
        .format
        .as_deref()
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase();
    if format != "json" && format != "md" {
        return error_response(
            StatusCode::BAD_REQUEST,
            "unsupported_format",
            "format must be json or md",
        );
    }
    if !crate::export::is_safe_session_component(&id) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_session_id",
            "session id must be one safe path component",
        );
    }
    let bundle = match crate::export::export_session(&state.db, &id) {
        Ok(b) => b,
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("not found") {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "session_not_found",
                    "that conversation does not exist",
                );
            }
            tracing::error!(error = %e, "session export failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "export_failed",
                "export failed",
            );
        }
    };
    let body = match crate::export::render(&bundle, &format) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "session export render failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "export_failed",
                "export failed",
            );
        }
    };
    let (mime, ext) = if format == "md" {
        ("text/markdown; charset=utf-8", "md")
    } else {
        ("application/json; charset=utf-8", "json")
    };
    let filename = export_attachment_filename(&id, ext);
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(mime) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (StatusCode::OK, headers, body).into_response()
}

/// v3.2: POST /api/sessions/:id/replay — re-derive the projection from the
/// event log, reconcile the messages table and rebuild the FTS index.
pub(super) async fn api_session_replay(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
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
            tracing::error!(error = %e, "session replay: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    match state.db.replay_session(&id) {
        Ok(report) => {
            let mut body = serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(obj) = body.as_object_mut() {
                obj.insert("ok".into(), serde_json::Value::Bool(true));
            }
            Json(body).into_response()
        }
        Err(e) => {
            tracing::error!(session = %id, error = %e, "session replay failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "replay_failed",
                "failed to replay the session log",
            )
        }
    }
}

/// v3.2: POST /api/sessions/:id/recover — close an interrupted tail turn
/// (idempotent; unknown tool outcomes are recorded, never replayed).
pub(super) async fn api_session_recover(
    State(state): State<Arc<ServerState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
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
            tracing::error!(error = %e, "session recover: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    match state.db.recover_session(&id) {
        Ok(appended) => Json(serde_json::json!({
            "ok": true,
            "session_id": id,
            "recovered": !appended.is_empty(),
            "synthetic_events": appended.len(),
            "events": appended,
        }))
        .into_response(),
        Err(e) => {
            tracing::error!(session = %id, error = %e, "session recover failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "recover_failed",
                "failed to recover the session tail",
            )
        }
    }
}

/// v1.3.0: archive / unarchive a conversation.
pub(super) async fn api_session_archive(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    // v3.0.11 (audit P2-8): a ghost id used to UPDATE 0 rows and answer
    // {ok:true}; refuse it with 404 and keep DB failures as 500.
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
            tracing::error!(error = %e, "archive session: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    if let Err(e) = state.db.set_session_archived(&id, true) {
        tracing::error!(error = %e, "archive session failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to archive session",
        );
    }
    // The active conversation must not stay active once it is archived.
    if state.active_session_id() == id {
        if let Some(next) = state
            .db
            .list_sessions()
            .ok()
            .and_then(|v| v.into_iter().next())
        {
            let _ = state.set_active_session(next.id.clone());
        }
    }
    Json(crate::dto::ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

pub(super) async fn api_session_unarchive(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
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
            tracing::error!(error = %e, "unarchive session: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    if let Err(e) = state.db.set_session_archived(&id, false) {
        tracing::error!(error = %e, "unarchive session failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to unarchive session",
        );
    }
    Json(crate::dto::ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// v3.1.2 (G08): unified full-text search over conversation titles and
/// message content. Query parameters:
///   q      the text (empty = the old list-conversations answer)
///   scope  all (default) | title | content
///   archived  1|true|all = include archived, only = archived only
///   since / until  inclusive ISO-8601 date or timestamp bounds
///   limit / offset  pagination over message hits (limit defaults to 20, max 100)
/// The response keeps the legacy `sessions` array and adds `title_matches`,
/// `content_groups` (with snippet + UTF-16 highlight ranges + message_id/seq),
/// totals, pagination flags and `index_status`. Every input error is a 400 with
/// a human-readable message; FTS syntax characters are data, never a 500.
pub(super) async fn api_sessions_search(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let q = params.get("q").cloned().unwrap_or_default();
    let scope_raw = params.get("scope").map(|s| s.as_str()).unwrap_or("all");
    let Some(scope) = crate::db::SearchScope::parse(scope_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_scope",
            "scope must be one of all, title, content",
        );
    };
    let archived_raw = params
        .get("archived")
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let only_archived = archived_raw == "only";
    let include_archived = matches!(archived_raw.as_str(), "1" | "true" | "all") || only_archived;
    let since_raw = params.get("since").cloned();
    let until_raw = params.get("until").cloned();
    let (since, until) =
        match crate::db::normalize_search_time_range(since_raw.as_deref(), until_raw.as_deref()) {
            Ok(pair) => pair,
            Err(msg) => return error_response(StatusCode::BAD_REQUEST, "bad_time_range", &msg),
        };
    let limit = match params.get("limit") {
        None => crate::db::DEFAULT_SEARCH_LIMIT,
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(0) => crate::db::DEFAULT_SEARCH_LIMIT,
            Ok(n) => n.min(crate::db::MAX_SEARCH_LIMIT),
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_limit",
                    "limit must be a positive integer (max 100)",
                )
            }
        },
    };
    let offset = match params.get("offset") {
        None => 0usize,
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_offset",
                    "offset must be a non-negative integer",
                )
            }
        },
    };
    let opts = crate::db::SearchOpts {
        query: q,
        scope,
        include_archived,
        only_archived,
        since,
        until,
        limit,
        offset,
    };
    match state.db.search_all(&opts) {
        Ok(resp) => Json(resp.to_envelope()).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "session search failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "session search failed",
            )
        }
    }
}

/// Map session rows to the sidebar DTO. Shared by the legacy and the paged list
/// paths so the two can never return different fields.
pub(super) fn session_dtos(
    state: &Arc<ServerState>,
    rows: Vec<crate::db::SessionRow>,
) -> Vec<crate::dto::SessionDto> {
    rows.into_iter()
        .map(|r| crate::dto::SessionDto {
            mode: state
                .db
                .session_mode(&r.id)
                .unwrap_or_else(|_| "do".to_string()),
            category: r.category,
            pinned: r.pinned,
            id: r.id,
            title: r.title,
            created_at: r.created_at,
            updated_at: r.updated_at,
            kind: r.kind,
            folder_id: r.folder_id,
        })
        .collect()
}

/// GET /api/sessions — list sessions, most recently updated first.
///
/// v2.2.0: paging, filtering and sorting are pushed into SQLite so the sidebar
/// no longer loads the whole table. Called with NONE of the paging parameters
/// (?page, ?page_size, ?search, ?sort, ?kind, ?folder_id, ?archived) this keeps
/// the pre-2.2.0 contract exactly: a bare JSON array of every non-archived
/// session, pinned first, most recently updated next.
///
/// Any one of them switches to the paged envelope
/// { ok, sessions, total, page, page_size }, where total is a real COUNT(*)
/// over the same filter — never the length of the page.
///
/// archived=1|true|all includes archived conversations, archived=only returns
/// the archive view; an unknown ?sort= falls back to the default.
pub(super) async fn api_sessions_list(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    const PAGING_KEYS: [&str; 7] = [
        "page",
        "page_size",
        "search",
        "sort",
        "kind",
        "folder_id",
        "archived",
    ];
    let paged = PAGING_KEYS.iter().any(|k| params.contains_key(*k));

    if !paged {
        return match state.db.list_sessions() {
            Ok(rows) => Json(session_dtos(&state, rows)).into_response(),
            Err(e) => {
                tracing::error!(error = %e, "list sessions failed");
                error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    "failed to list sessions",
                )
            }
        };
    }

    // The response echoes the EFFECTIVE size, so a caller that asked for 5000
    // can tell what it actually got.
    let page_size = match params.get("page_size").and_then(|v| v.parse::<u32>().ok()) {
        Some(0) | None => crate::db::DEFAULT_SESSION_PAGE_SIZE,
        Some(n) => n.min(crate::db::MAX_SESSION_PAGE_SIZE),
    };
    let page = params
        .get("page")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let sort = params
        .get("sort")
        .and_then(|v| crate::db::SessionSort::parse(v))
        .unwrap_or_default();
    let archived_raw = params
        .get("archived")
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let opts = crate::db::SessionListOpts {
        kind: params
            .get("kind")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        include_archived: matches!(archived_raw.as_str(), "1" | "true" | "all"),
        only_archived: archived_raw == "only",
        folder_id: params
            .get("folder_id")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        search: params.get("search").cloned(),
        sort,
        page,
        page_size,
    };
    match state.db.list_sessions_page(&opts) {
        Ok((rows, total)) => Json(serde_json::json!({
            "ok": true,
            "sessions": session_dtos(&state, rows),
            "total": total,
            "page": page,
            "page_size": page_size,
        }))
        .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "list sessions page failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to list sessions",
            )
        }
    }
}

/// POST /api/sessions —create a new session and make it active.
pub(super) async fn api_sessions_create(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    // v3.0 R8-F2: ?detached=1 creates the conversation WITHOUT taking over the
    // active slot. The side pane needs a session id of its own; if creating it
    // moved the main conversation's "active" marker, opening the side chat
    // would silently redirect the next legacy send.
    let detached = params.get("detached").map(|v| v == "1").unwrap_or(false);
    let id = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    // v5.3.1: ?worktree=<name> starts the new conversation inside a
    // user-visible git worktree (created in the Close pool, or reused when it
    // exists). The worktree is entered BEFORE the session row is created so a
    // failure leaves no session behind, and the worktree path is recorded as
    // the session's cwd - the conversation's durable workspace. Nothing is
    // ever merged automatically.
    let worktree_session = match params
        .get("worktree")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        Some(name) => {
            let base = crate::automation::session_workspace(&state, None);
            match close_core::session_worktree::enter(&id, std::path::Path::new(&base), &name, "", "")
            {
                Ok(wt) => Some(wt),
                Err(e) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "worktree_error",
                        &format!("could not enter worktree '{name}': {e}"),
                    );
                }
            }
        }
        None => None,
    };
    if let Err(e) = state.db.create_session(&id, "New chat", &ts) {
        tracing::error!(error = %e, "create session failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to create session",
        );
    }
    if let Some(wt) = &worktree_session {
        if let Err(e) = state.db.set_session_cwd(&id, &wt.path.to_string_lossy()) {
            // The session stays usable: the process-wide worktree pointer
            // still routes this conversation's tools into the worktree. The
            // recorded cwd only makes the binding survive a restart.
            tracing::warn!(error = %e, session_id = %id, "recording the worktree cwd failed");
        }
    }
    if !detached {
        state.set_active_session(id.clone());
    }
    tracing::info!(session_id = %id, detached = detached, "session created");
    Json(ApiOk {
        ok: true,
        task_id: Some(id),
    })
    .into_response()
}

/// DELETE /api/sessions/:id —delete session + messages.
///
/// v3.0.6 (I-08): deleting a conversation that is mid-turn used to delete the
/// rows and return `ok` while the worker kept persisting the rest of that turn —
/// so the tail of the exchange came back as orphan rows and the user saw a
/// "deleted" conversation that was still writing. Truncate has always cancelled
/// and waited first; delete now does the same, then refuses an id that is not
/// there instead of reporting success.
pub(super) async fn api_session_delete(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    let exists = match state.db.session_exists(&id) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "delete session: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    };
    if !exists {
        return error_response(
            StatusCode::NOT_FOUND,
            "session_not_found",
            "that conversation does not exist",
        );
    }
    if state.turn_running(&id) {
        let _ = state.command_tx.send(AgentCommand::CancelSession {
            session: id.clone(),
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while state.turn_running(&id) {
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(session_id = %id, "delete: turn did not settle within 8s; deleting anyway");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    if let Err(e) = state.db.delete_session(&id) {
        tracing::error!(error = %e, "delete session failed");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "failed to delete session",
        );
    }
    // v3.1.1: release the deleted conversation's in-memory state too. A steer
    // queued while its turn was busy would otherwise be auto-run by the next
    // task end in ANY conversation, re-activating the deleted id.
    state.forget_session(&id);
    // If the deleted session was active, switch to the most recent remaining one.
    if state.active_session_id() == id {
        let next = state
            .db
            .list_sessions()
            .ok()
            .and_then(|v| v.into_iter().next())
            .map(|s| s.id)
            .unwrap_or_default();
        state.set_active_session(next);
    }
    tracing::info!(session_id = %id, "session deleted");
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}

/// PATCH /api/sessions/:id —rename a session.
pub(super) async fn api_session_rename(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<crate::dto::RenameSessionRequest>,
) -> Response {
    // v1.0.96: one PATCH handles both rename and pin, so the sidebar's hover
    // buttons can send only the field they change.
    // v3.0.11 (audit P2-8): both UPDATEs below match 0 rows for a ghost id.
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
            tracing::error!(error = %e, "rename session: lookup failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "lookup failed",
            );
        }
    }
    let mut did = false;
    if let Some(t) = req.title.as_ref() {
        let title = t.trim().to_string();
        if title.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                "empty_title",
                "title must not be empty",
            );
        }
        let ts = crate::now_iso();
        if let Err(e) = state.db.rename_session(&id, &title, &ts) {
            tracing::error!(error = %e, "rename session failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to rename session",
            );
        }
        did = true;
    }
    if let Some(pinned) = req.pinned {
        if let Err(e) = state.db.set_session_pinned(&id, pinned) {
            tracing::error!(error = %e, "pin session failed");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "failed to pin session",
            );
        }
        did = true;
    }
    if !did {
        return error_response(
            StatusCode::BAD_REQUEST,
            "nothing_to_do",
            "send 'title' to rename or 'pinned' to pin/unpin",
        );
    }
    Json(ApiOk {
        ok: true,
        task_id: None,
    })
    .into_response()
}
