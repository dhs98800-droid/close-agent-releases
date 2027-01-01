use super::*;

/// GET /api/skills — installed skill packs with their routing metadata, plus
/// the active [skills] routing settings. Optional ?cwd= selects the workspace
/// whose .close/skills project packs are included (default: process cwd).
pub(super) async fn api_skills_list(
    Query(params): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let cwd = params
        .get("cwd")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        });
    let ws = std::path::Path::new(&cwd);
    let idx = close_core::skill_pack::SkillIndex::load(ws);
    let cfg = close_core::config::Config::load_auto().skills;
    let project_root = ws.join(".close").join("skills");
    let skills: Vec<serde_json::Value> = idx
        .packs()
        .iter()
        .map(|p| {
            let source = if p.dir == std::path::Path::new("office") {
                "bundled"
            } else if p.dir.starts_with(&project_root) {
                "project"
            } else {
                "installed"
            };
            serde_json::json!({
                "name": p.name,
                "description": p.description,
                "when_to_use": p.when_to_use,
                "triggers": p.triggers,
                "tags": p.tags,
                "version": p.version,
                "allowed_tools": p.allowed_tools,
                "path": p.dir.display().to_string(),
                "source": source,
            })
        })
        .collect();
    let rejected: Vec<serde_json::Value> = idx
        .rejected
        .iter()
        .map(|(dir, why)| serde_json::json!({ "path": dir.display().to_string(), "reason": why }))
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "skills": skills,
        "count": skills.len(),
        "rejected": rejected,
        "route": {
            "enabled": cfg.enabled,
            "mode": cfg.mode,
            "threshold": cfg.threshold,
            "max_matches": cfg.max_matches,
            "remind_on_skip": cfg.remind_on_skip,
        }
    }))
}

/// GET /api/tools — list persisted tools from the tools dir (P8 task 7).
pub(super) async fn api_tools_list() -> Response {
    let dir = close_core::tools::self_evolve::tools_dir();
    let mut items = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if !(name.ends_with(".json") || name.ends_with(".md")) {
                continue;
            }
            let meta = e.metadata().ok();
            let created = meta
                .as_ref()
                .and_then(|m| m.created().ok())
                .map(format_epoch)
                .unwrap_or_default();
            // P8.5: read the skill's status (trial/active) from the .json metadata.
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
    }
    items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Json(serde_json::json!({ "ok": true, "tools": items, "quota": 125, "count": items.len() }))
        .into_response()
}

/// POST /api/tools — delete a persisted tool (body { path }).
pub(super) async fn api_tools_delete(Json(req): Json<serde_json::Value>) -> Response {
    let path = req.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if path.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing_path", "path is required");
    }
    let p = std::path::PathBuf::from(path);
    // Safety: only allow deleting persisted tool files that live under tools_dir.
    // Without this, the endpoint could delete any file the process can write.
    let root = close_core::tools::self_evolve::tools_dir();
    // v3.0.6 (I-32): "the tools directory does not exist", "that file is already
    // gone" and "that path is outside the tools directory" were one 400
    // `bad_path`. A user deleting a tool that another window already removed was
    // told their path was invalid, which is not a fact about anything.
    let canon_root = match root.canonicalize() {
        Ok(r) => r,
        Err(_) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "no_tools_dir",
                "no persisted tools exist yet",
            )
        }
    };
    let canon_p = match p.canonicalize() {
        Ok(x) => x,
        Err(_) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "tool_not_found",
                "that tool does not exist (it may have been deleted already)",
            )
        }
    };
    if !canon_p.starts_with(&canon_root) {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "path is outside the tools directory",
        );
    }
    if let Err(e) = std::fs::remove_file(&canon_p) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "delete_failed",
            &e.to_string(),
        );
    }
    tracing::info!(path = %path, "persisted tool deleted");
    Json(serde_json::json!({ "ok": true })).into_response()
}

/// GET /api/subagents?session= — the sub-agents of ONE conversation.
///
/// R23-A: this endpoint used to answer from the process-wide store, so a
/// sub-agent dispatched in conversation A stayed on screen in conversation B.
/// The store is process-wide by construction (a sub-agent runs on its own
/// thread); the CONVERSATION is the missing filter, and it is now required.
///
/// `session` is required. Without it the answer is empty and says why: falling
/// back to the whole process would put every chat's work under whichever chat
/// happened to ask. `running` counts the same conversation's running entries, so
/// the chip and the list can never disagree.
///
/// v3.0.3 R27: `items` holds ONLY records that name this conversation. A record
/// written before the `session` field existed names none, so it is not shown
/// here; `unknown_session_count` tells the UI how many of those exist and
/// `GET /api/subagents/unknown` lists them on demand.
pub(super) async fn api_subagents(Query(params): Query<HashMap<String, String>>) -> Response {
    let cap = close_core::tools::spawn_agent::subagent_cap();
    let unknown = close_core::tools::spawn_agent::unknown_session_count();
    let session = params.get("session").map(|s| s.trim()).unwrap_or("");
    if session.is_empty() {
        return Json(serde_json::json!({
            "ok": true,
            "session": "",
            "running": 0,
            "cap": cap,
            "items": [],
            "unknown_session_count": unknown,
            "note": "session_required: sub-agents belong to a conversation; pass ?session=<id>",
        }))
        .into_response();
    }
    let running = close_core::tools::spawn_agent::running_for_session(session);
    let live = close_core::tools::spawn_agent::live_snapshot_for(session);
    let mut items: Vec<serde_json::Value> = live
        .iter()
        .map(|e| {
            serde_json::json!({
                "task_id": e.task_id,
                "task": e.task,
                "status": e.status,
                "step": e.step,
                "tool_calls": e.tool_calls,
                "log": e.log,
                "elapsed_ms": e.started.elapsed().as_millis(),
                "report_path": e.report_path,
                "session": e.session_id,
            })
        })
        .collect();
    // v3.0 R8-F3: the live store forgets a finished sub-agent after 15 minutes
    // and a restart empties it. "Completed" therefore continues into the recorded
    // history, newest first, without repeating anything still in memory.
    // R23-A: the history is scoped to the same conversation.
    {
        let mut seen: std::collections::HashSet<String> = items
            .iter()
            .filter_map(|v| {
                v.get("task_id")
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
            })
            .collect();
        for record in close_core::tools::spawn_agent::finished_history_for(session) {
            let Some(id) = record.get("task_id").and_then(|t| t.as_str()) else {
                continue;
            };
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            items.push(record);
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "session": session,
        "running": running,
        "cap": cap,
        "items": items,
        "unknown_session_count": unknown,
    }))
    .into_response()
}

/// GET /api/subagents/unknown — the finished records that name NO conversation
/// (written before the `session` field existed).
///
/// v3.0.3 R27: these used to be poured into every conversation's list. They are
/// read here only when the user opens the "Unknown sessions" row, and they are never
/// painted inside a conversation. Newest first, same shape as `items`.
pub(super) async fn api_subagents_unknown() -> Response {
    let items = close_core::tools::spawn_agent::unknown_session_records();
    let count = items.len();
    Json(serde_json::json!({
        "ok": true,
        "items": items,
        "unknown_session_count": count,
    }))
    .into_response()
}

/// POST /api/subagents/unknown/clear — delete ONLY the records that name no
/// conversation, when the user presses Clear.
///
/// v3.0.3 R27: no silent migration. Records that name a conversation and lines
/// that do not parse are kept as they are; `removed` reports what went.
pub(super) async fn api_subagents_unknown_clear() -> Response {
    match close_core::tools::spawn_agent::clear_unknown_session_records() {
        Ok(removed) => Json(serde_json::json!({
            "ok": true,
            "removed": removed,
            "unknown_session_count": close_core::tools::spawn_agent::unknown_session_count(),
        }))
        .into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "clear_failed",
            &e.to_string(),
        ),
    }
}

/// GET /api/jobs?session= — the session's background jobs (metadata only).
///
/// The panel polls this every 2s. Output is deliberately absent: a long build
/// log must never ride the UI polling path, and the model reads it with
/// `bg_read` instead.
pub(super) async fn api_jobs(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let session = params
        .get("session")
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| state.active_session_id());
    Json(crate::jobs::api_jobs(&state, &session)).into_response()
}

/// GET /api/plan — the active plan for the current session (P8.5). Returns the
/// raw plan text; the frontend parses it into steps.
pub(super) async fn api_plan_get(State(state): State<Arc<ServerState>>) -> Response {
    let session = state.active_session_id();
    let plan = if session.is_empty() {
        None
    } else {
        state.db.active_plan(&session).ok().flatten()
    };
    Json(serde_json::json!({ "ok": true, "plan": plan })).into_response()
}

/// GET /api/changes?session= — list the session's file changes from the most
/// recent undo manifests (P10 task 7 / task 8 changes drawer).
/// v3.0.6 (I-40): `?session=` is honoured.
///
/// The route is described as "the changes of one conversation" and used to
/// answer "the newest six task manifests, whoever they belong to", so a
/// conversation's changes card could list another conversation's files. With a
/// session it now walks that session's tasks through the ledger (the same
/// source `/api/deliverables` uses); without one it keeps the global view for
/// the legacy caller.
pub(super) async fn api_memory_list(
    State(_state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let store = match close_core::memory_store::shared_store() {
        Ok(s) => s,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "memory_unavailable",
                &format!("memory store unavailable: {e}"),
            )
        }
    };
    let scope = params
        .get("scope")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let query = params
        .get("q")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let entries = match query {
        Some(q) => store.search_in(&q, scope.as_deref(), limit),
        None => store.list_in(scope.as_deref(), limit),
    };
    Json(serde_json::json!({
        "ok": true,
        "entries": entries,
        "scopes": store.scope_keys(),
        "count": entries.len(),
    }))
    .into_response()
}

pub(super) async fn api_memory_add(
    State(state): State<Arc<ServerState>>,
    Json(req): Json<serde_json::Value>,
) -> Response {
    let store = match close_core::memory_store::shared_store() {
        Ok(s) => s,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "memory_unavailable",
                &format!("memory store unavailable: {e}"),
            )
        }
    };
    let Some(text) = req
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "missing_text", "text is required");
    };
    let project = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let session = state.active_session_id();
    let scope = match close_core::memory_tools::resolve_scope(
        req.get("scope").and_then(|v| v.as_str()),
        &session,
        &project,
    ) {
        Ok(s) => s,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, "invalid_scope", &e),
    };
    let id = req
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| close_core::memory_tools::derive_memory_id(&scope, text));
    let tags: Vec<String> = match req.get("tags") {
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    };
    let mut entry = close_core::memory_store::MemoryEntry::new(id.clone(), scope.clone(), text);
    entry.tags = tags;
    match store.add(entry) {
        Ok(report) => Json(serde_json::json!({
            "ok": true,
            "id": id,
            "scope": scope.key(),
            "replaced": report.replaced,
            "evicted": report.evicted,
        }))
        .into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "memory_add_failed",
            &format!("memory add failed: {e}"),
        ),
    }
}

pub(super) async fn api_memory_delete(Json(req): Json<serde_json::Value>) -> Response {
    let store = match close_core::memory_store::shared_store() {
        Ok(s) => s,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "memory_unavailable",
                &format!("memory store unavailable: {e}"),
            )
        }
    };
    let Some(id) = req
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "missing_id", "id is required");
    };
    match store.remove(id) {
        Ok(removed) => {
            Json(serde_json::json!({ "ok": true, "removed": removed, "id": id })).into_response()
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "memory_delete_failed",
            &format!("memory delete failed: {e}"),
        ),
    }
}

pub(super) async fn api_compact(State(state): State<Arc<ServerState>>) -> Response {
    let session_id = state.active_session_id();
    if session_id.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "no_active_session",
            "open a conversation before compacting",
        );
    }
    // v4.0.0 (P1-1): never rewrite the projection under a live turn.
    if state.turn_running(&session_id) {
        return error_response(
            StatusCode::CONFLICT,
            "busy",
            "a turn is running in this conversation; wait for it to finish (or stop it) before compacting",
        );
    }
    // The compaction path builds a blocking provider client and may call the
    // model: both must run off the async runtime thread (reqwest::blocking owns
    // an internal runtime that panics if dropped inside an async context).
    let state2 = state.clone();
    match tokio::task::spawn_blocking(move || compact_session_blocking(&state2, &session_id)).await
    {
        Ok(resp) => resp,
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &e.to_string(),
        ),
    }
}

pub(super) fn compact_session_blocking(state: &Arc<ServerState>, session_id: &str) -> Response {
    // v4.0.0 (N2): capture rows + event boundary atomically BEFORE the model
    // call. Messages appended by a new turn while the summarizer is running
    // have a higher event_seq and stay outside the shadow range.
    let (rows, boundary_seq) = match state.db.compaction_snapshot(session_id) {
        Ok(r) => r,
        Err(e) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "history_failed",
                &format!("cannot read history: {e}"),
            )
        }
    };
    // Start from the newest persisted checkpoint so a second /compact does not
    // re-fold history that was already condensed.
    let start = rows
        .iter()
        .rposition(|r| {
            r.role == "system"
                && (close_core::compaction_engine::is_compact_checkpoint_text(&r.content)
                    || r.content.contains("compaction summary"))
        })
        .unwrap_or(0);
    let history: Vec<close_core::provider::ChatMessage> = rows[start..]
        .iter()
        .filter_map(|r| match r.role.as_str() {
            "user" => Some(close_core::provider::ChatMessage::user(r.content.clone())),
            "assistant" => Some(close_core::provider::ChatMessage::assistant(
                r.content.clone(),
            )),
            "system" => Some(close_core::provider::ChatMessage::system(r.content.clone())),
            _ => None,
        })
        .collect();
    use close_core::compaction_engine::{
        CompactionCall, CompactionSession, ProviderSummarizer, ResilientSummarizer,
        SummaryModeState,
    };
    let engine = close_core::config::Config::load_auto().compaction_engine();
    let mut cession = CompactionSession::new();
    cession.sync_from_messages(&history, &[]);
    let cancel = close_core::compaction_engine::CancelToken::new();
    let tools: Vec<close_core::tool::ToolSpec> = Vec::new();
    // v4.0.0 (P1-1): summarize with the session's model provider (reference
    // summarizeWithLlm), falling back to the deterministic summarizer when no
    // model is configured or the call fails — and label which one ran.
    let (providers, default_pid) = crate::runtime::build_providers();
    let profile = state
        .db
        .session_profile(session_id)
        .ok()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    let pid = match profile {
        Some(p) if providers.get(&p).is_some() => p,
        _ => default_pid,
    };
    let mode_state = SummaryModeState::default();
    let provider_summarizer = ProviderSummarizer::new(providers.clone(), pid.clone());
    let forced_mock = std::env::var("CLOSE_CODE_FORCE_MOCK")
        .map(|v| v == "1")
        .unwrap_or(false);
    let summarizer = if (pid == "mock" && !forced_mock) || providers.get(&pid).is_none() {
        ResilientSummarizer::unavailable(
            "no model provider configured for this conversation; used the deterministic summarizer",
            &mode_state,
        )
    } else {
        ResilientSummarizer::model(&provider_summarizer, &mode_state)
    };
    let call = CompactionCall::new(&summarizer, &cancel, &tools);
    let outcome = close_core::compaction_engine::execute_compact_command(
        &engine,
        &mut cession,
        &call,
        "",
        Some("gui-compact".to_string()),
    );
    if let Some(result) = outcome.result.as_ref() {
        let messages = cession.to_messages();
        if let Some(summary) = messages
            .iter()
            .rev()
            .find(|m| close_core::compaction_engine::is_compact_checkpoint_text(&m.content))
            .map(|m| m.content.clone())
        {
            // Persist the checkpoint AND fold the old messages out of the
            // projection (compaction/end shadow range) so later model requests
            // no longer carry the old history.
            if let Err(e) = state.db.add_compaction_replacement_until(
                session_id,
                &summary,
                &crate::now_iso(),
                Some(boundary_seq),
            ) {
                return Json(serde_json::json!({
                    "ok": false,
                    "compacted": true,
                    "error_code": "persistence",
                    "text": format!("Compacted; saving the checkpoint failed: {e}"),
                    "shadowed_items": result.shadowed_seqs.len(),
                    "summarizer": if mode_state.used_model() { "model" } else { "deterministic" },
                    "degraded": !mode_state.used_model(),
                    "degraded_reason": mode_state.fallback_reason(),
                }))
                .into_response();
            }
        }
    }
    let compacted = outcome.result.is_some();
    let degraded = compacted && !mode_state.used_model();
    let text = if degraded {
        format!(
            "{} [deterministic fallback: {}]",
            outcome.text,
            mode_state
                .fallback_reason()
                .unwrap_or_else(|| "no model available".into())
        )
    } else {
        outcome.text.clone()
    };
    Json(serde_json::json!({
        "ok": outcome.ok,
        "text": text,
        "error_code": outcome.error_code.map(|c| c.as_str()),
        "source_event_seq": outcome.source_event_seq,
        "compacted": compacted,
        "shadowed_items": outcome.result.as_ref().map(|r| r.shadowed_seqs.len()).unwrap_or(0),
        "summarizer": if !compacted { "none" } else if mode_state.used_model() { "model" } else { "deterministic" },
        "degraded": degraded,
        "degraded_reason": if degraded { mode_state.fallback_reason() } else { None },
    }))
    .into_response()
}

pub(super) async fn api_changes(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let _ = &state;
    let session = params
        .get("session")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut items = Vec::new();
    let manifests: Vec<close_core::journal::UndoManifest> = match &session {
        Some(sid) => {
            let ledger = close_core::task_ledger::TaskLedger::default_ledger();
            let mut rows: Vec<_> = ledger
                .list(10_000)
                .into_iter()
                .filter(|r| r.session_id == *sid)
                .collect();
            rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            rows.iter()
                .filter_map(|r| close_core::journal::load_manifest(&r.id).ok())
                .take(6)
                .collect()
        }
        None => close_core::journal::list_recent_manifests(6),
    };
    for m in manifests {
        for c in m.changes {
            let size = std::fs::metadata(&c.path).map(|md| md.len()).unwrap_or(0);
            items.push(serde_json::json!({
                "task_id": m.task_id,
                "path": c.path.to_string_lossy(),
                "kind": c.kind,
                "size": size,
                "backup_path": c.backup_path.as_ref().map(|b| b.to_string_lossy().to_string()),
            }));
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "session_id": session,
        "changes": items,
    }))
    .into_response()
}

pub(super) fn workbench_path() -> std::path::PathBuf {
    // The DATA root (journal, trash, tasks), not the config directory: it is the
    // one the app already scopes with CLOSE_CODE_DATA_DIR, so a QA run with a
    // throwaway directory never writes its tab layout into the real install.
    close_core::paths::data_root().join(WORKBENCH_FILE)
}

/// GET /api/workbench — the saved tab set, or `null` when nothing was saved.
///
/// A corrupt file is NOT an error for the caller: the UI then starts from its
/// empty state, which is a state a user can act on. Reporting 500 here would
/// leave the panel blank and silent.
pub(super) async fn api_workbench_get() -> Response {
    let path = workbench_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return Json(serde_json::json!({ "ok": true, "state": serde_json::Value::Null }))
            .into_response();
    };
    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(v) => Json(serde_json::json!({ "ok": true, "state": v })).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "workbench state is unreadable; starting empty");
            Json(serde_json::json!({ "ok": true, "state": serde_json::Value::Null }))
                .into_response()
        }
    }
}

/// PUT /api/workbench — replace the tab set.
///
/// Written through a temporary file + rename so a crash mid-write cannot leave
/// half a JSON document behind (the next start would read it as corrupt and
/// silently drop the user's tabs).
pub(super) async fn api_workbench_put(Json(req): Json<serde_json::Value>) -> Response {
    let tabs_ok = req.get("tabs").map(|t| t.is_array()).unwrap_or(false);
    let active_ok = req.get("active").map(|a| a.is_string()).unwrap_or(false);
    if !tabs_ok || !active_ok {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_workbench",
            "tabs must be an array and active must be a string",
        );
    }
    let raw = match serde_json::to_vec_pretty(&req) {
        Ok(v) => v,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "bad_workbench",
                "unserialisable state",
            )
        }
    };
    if raw.len() > WORKBENCH_MAX_BYTES {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "workbench state is too large",
        );
    }
    let path = workbench_path();
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::error!(error = %e, "cannot create the data directory");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "cannot write workbench state",
            );
        }
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, &raw) {
        tracing::error!(error = %e, "cannot write workbench state");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "cannot write workbench state",
        );
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        tracing::error!(error = %e, "cannot commit workbench state");
        let _ = std::fs::remove_file(&tmp);
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "cannot commit workbench state",
        );
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}

pub(super) fn pane_state_path(file: &str) -> std::path::PathBuf {
    close_core::paths::data_root().join(file)
}

pub(super) async fn read_pane_state(file: &str) -> Response {
    let path = pane_state_path(file);
    let Ok(bytes) = std::fs::read(&path) else {
        return Json(serde_json::json!({ "ok": true, "state": serde_json::Value::Null }))
            .into_response();
    };
    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(v) => Json(serde_json::json!({ "ok": true, "state": v })).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, file = file, "pane state is unreadable; starting empty");
            Json(serde_json::json!({ "ok": true, "state": serde_json::Value::Null }))
                .into_response()
        }
    }
}

pub(super) async fn write_pane_state(
    file: &str,
    req: &serde_json::Value,
    bad_code: &'static str,
) -> Response {
    let raw = match serde_json::to_vec_pretty(req) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, bad_code, "unserialisable state"),
    };
    if raw.len() > PANE_STATE_MAX_BYTES {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "pane state is too large",
        );
    }
    let path = pane_state_path(file);
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::error!(error = %e, "cannot create the data directory");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "cannot write pane state",
            );
        }
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, &raw) {
        tracing::error!(error = %e, file = file, "cannot write pane state");
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "cannot write pane state",
        );
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        tracing::error!(error = %e, file = file, "cannot commit pane state");
        let _ = std::fs::remove_file(&tmp);
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "cannot commit pane state",
        );
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}

/// GET /api/canvas — the placed file cards, or null when nothing was placed.
pub(super) async fn api_canvas_get() -> Response {
    read_pane_state(CANVAS_FILE).await
}

/// PUT /api/canvas — replace the grid.
pub(super) async fn api_canvas_put(Json(req): Json<serde_json::Value>) -> Response {
    if !req.get("cards").map(|c| c.is_array()).unwrap_or(false) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_canvas",
            "cards must be an array",
        );
    }
    write_pane_state(CANVAS_FILE, &req, "bad_canvas").await
}

/// GET /api/sidechat — the side conversation's session id.
pub(super) async fn api_sidechat_get() -> Response {
    read_pane_state(SIDECHAT_FILE).await
}

/// PUT /api/sidechat — remember which conversation the side pane is in.
pub(super) async fn api_sidechat_put(Json(req): Json<serde_json::Value>) -> Response {
    if !req
        .get("session_id")
        .map(|s| s.is_string())
        .unwrap_or(false)
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bad_sidechat",
            "session_id must be a string",
        );
    }
    write_pane_state(SIDECHAT_FILE, &req, "bad_sidechat").await
}

/// GET /api/deliverables?session=… - the deliverables index for ONE
/// conversation.
///
/// The old `/api/changes` answered "the last six task manifests, whoever they
/// belonged to": a global list that could not tell you what this conversation
/// produced. This walks the task ledger by session, loads each task's journal
/// manifest, and folds them into one per-session index: created / modified /
/// trashed, with the task that produced each entry.
///
/// A path touched twice is reported once, attributed to the latest task - the
/// user asks "what did this conversation deliver", not "how many writes".
pub(super) async fn api_deliverables(
    State(state): State<Arc<ServerState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let session = q.get("session").cloned().unwrap_or_default();
    if session.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing_session",
            "session is required",
        );
    }
    // v3.0.6 (I-33): the old read took the newest 1000 ledger rows for the WHOLE
    // process and only then filtered by conversation, so the 1001st task pushed
    // an old conversation's deliverables out of existence — silently, inside an
    // answer that still looked complete. The ledger is one JSON line per task;
    // reading more of it costs little, and the response now says when the read
    // hit its ceiling.
    const LEDGER_READ_LIMIT: usize = 10_000;
    let ledger = close_core::task_ledger::TaskLedger::default_ledger();
    let raw = ledger.list(LEDGER_READ_LIMIT);
    let ledger_truncated = raw.len() >= LEDGER_READ_LIMIT;
    let mut tasks: Vec<close_core::task_ledger::TaskRecord> = raw
        .into_iter()
        .filter(|r| r.session_id == session)
        .collect();
    // Newest first, so the first time a path is seen is its latest state.
    tasks.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut items: Vec<serde_json::Value> = Vec::new();
    let (mut created, mut modified, mut trashed) = (0usize, 0usize, 0usize);
    // v3.0.6 (I-33): a manifest that cannot be read used to be skipped in
    // silence, so the answer looked complete while files were missing from it.
    let mut skipped: Vec<String> = Vec::new();
    for t in &tasks {
        let Ok(m) = close_core::journal::load_manifest(&t.id) else {
            skipped.push(t.id.clone());
            continue;
        };
        for c in &m.changes {
            let path = c.path.to_string_lossy().to_string();
            if !seen.insert(path.clone()) {
                continue;
            }
            let size = std::fs::metadata(&c.path).map(|md| md.len()).unwrap_or(0);
            match c.kind.as_str() {
                "created" => created += 1,
                "modified" => modified += 1,
                _ => {}
            }
            items.push(serde_json::json!({
                "path": path,
                "kind": c.kind,
                "size": size,
                "task_id": t.id,
                "task_title": t.title,
                // v3.0.6 (I-55): when the task that produced this file last ran.
                // The pane read `it.time` and the server never sent it, so the
                // "say which turn produced it" line only ever showed the title.
                "time": t.updated_at,
                // v3.0 R8-F3: the pre-image this change was recorded against.
                // Without it Review diffed a modified file against NOTHING and
                // reported every line as added — numbers that looked real.
                "backup_path": c
                    .backup_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default(),
            }));
        }
        for p in &m.trashed {
            let path = p.original_path.to_string_lossy().to_string();
            if !seen.insert(path.clone()) {
                continue;
            }
            trashed += 1;
            items.push(serde_json::json!({
                "path": path,
                "kind": "trashed",
                "size": 0,
                "task_id": t.id,
                "task_title": t.title,
            }));
        }
    }
    // Stable order: created first (what you got), then modified, then trashed;
    // path breaks ties so two runs render the same list.
    let rank = |k: &str| match k {
        "created" => 0,
        "modified" => 1,
        "trashed" => 2,
        _ => 3,
    };
    items.sort_by(|a, b| {
        let ka = rank(a["kind"].as_str().unwrap_or(""));
        let kb = rank(b["kind"].as_str().unwrap_or(""));
        ka.cmp(&kb).then_with(|| {
            a["path"]
                .as_str()
                .unwrap_or("")
                .cmp(b["path"].as_str().unwrap_or(""))
        })
    });
    // v3.2: files the model explicitly declared with the present tool (durable
    // rows written by the deliverables listener). Kept separate from the
    // journal-derived items so existing consumers keep their exact shape.
    let presented = state
        .db
        .list_presented_deliverables(&session)
        .unwrap_or_default();
    Json(serde_json::json!({
        "ok": true,
        "session_id": session,
        "count": items.len(),
        "presented_count": presented.len(),
        "presented": presented,
        "created": created,
        "modified": modified,
        "trashed": trashed,
        "tasks": tasks.len(),
        // v3.0.6 (I-33): what this answer could NOT read. Empty in the normal
        // case; the pane can then say "N tasks could not be read" instead of
        // presenting a short list as the whole truth.
        "skipped_tasks": skipped,
        "ledger_truncated": ledger_truncated,
        "items": items,
    }))
    .into_response()
}

/// Format a SystemTime as a short ISO-ish string.
pub(super) fn format_epoch(t: std::time::SystemTime) -> String {
    use std::time::UNIX_EPOCH;
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => {
            let secs = d.as_secs();
            format!("{}", secs)
        }
        Err(_) => String::new(),
    }
}
