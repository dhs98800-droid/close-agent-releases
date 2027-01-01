use super::*;

pub(super) fn embedded_asset(path: &str) -> Option<&'static EmbeddedAsset> {
    EMBEDDED_ASSETS.iter().find(|asset| asset.path == path)
}

pub fn router(state: Arc<ServerState>) -> Router {
    // v2.1.1: before any route exists, fold the saved permission table into the
    // environment the gate reads. See seed_permission_env_from_file.
    seed_permission_env_from_file(&permission_rules_path());
    use tower_http::cors::{Any, CorsLayer};
    let cors = CorsLayer::new()
        .allow_origin([
            "tauri://localhost".parse::<HeaderValue>().unwrap(),
            "http://tauri.localhost".parse::<HeaderValue>().unwrap(),
            "https://tauri.localhost".parse::<HeaderValue>().unwrap(),
            "http://127.0.0.1".parse::<HeaderValue>().unwrap(),
        ])
        .allow_methods([
            axum::http::Method::GET,
            // v3.0 R7-B: PUT carries the workbench tab set. The Tauri shell is a
            // different origin from 127.0.0.1, so without this the layout could
            // never be saved — it would fail preflight only in the shipped app.
            axum::http::Method::PUT,
            axum::http::Method::POST,
            axum::http::Method::PATCH,
            axum::http::Method::DELETE,
        ])
        .allow_headers(Any);

    // v2.2.1: the app-server protocol stream. One bridge per router (never a
    // process global, so tests and two shells in one process never share a
    // ring), handed to the handler through an extension layer.
    let protocol_bridge = spawn_protocol_bridge(&state);
    let protocol_events: Router<Arc<ServerState>> = Router::new()
        .route("/api/events", get(api_events))
        .layer(Extension(protocol_bridge));

    Router::new()
        .route("/", get(index))
        // v3.2: public health probes for close web (no token, no secrets).
        .route("/healthz", get(api_healthz))
        .route("/readyz", get(api_readyz))
        .route("/api/web/info", get(api_web_info))
        // v5.3.1: the user-replaceable language dictionary (schema v1). The
        // built-in language is English; these routes let a user export the
        // English catalogue, import a dictionary of their own language, enable
        // it, and go back to English. See docs/i18n.md.
        .route("/api/i18n/status", get(api_i18n_status))
        .route("/api/i18n/bootstrap", get(api_i18n_bootstrap))
        .route("/api/i18n/export", get(api_i18n_export))
        .route("/api/i18n/import", post(api_i18n_import))
        .route("/api/i18n/activate", post(api_i18n_activate))
        .route("/api/i18n/reset", post(api_i18n_reset))
        // One dynamic route serves the registry above; static API routes still
        // take precedence. Unknown names remain protected by `api_auth`.
        .route("/{asset}", get(serve_embedded_asset))
        // v1.0.73: local images (screenshots, generated figures) are served
        // through the app so markdown `![alt](path)` renders in place.
        .route("/api/asset", get(api_asset))
        .route("/api/asset/token", get(api_asset_token))
        .route("/events", get(events))
        .route("/api/state", get(api_state))
        // v3.2 service tree + profile composition + config HMR status.
        .route("/api/services", get(api_services))
        .route(
            "/api/services/plugin/toggle",
            post(api_services_toggle_plugin),
        )
        .route("/api/profile/reload", post(api_profile_reload))
        .route("/api/usage", get(api_usage))
        // v1.0.97: what the token counter is actually using. The UI shows this
        // so a user can see whether reported numbers are exact or estimated
        // rather than trusting a number that quietly changed meaning.
        .route("/api/tokenizer", get(api_tokenizer))
        .route("/api/history", get(api_history))
        .route(
            "/api/sessions",
            get(api_sessions_list).post(api_sessions_create),
        )
        .route("/api/sessions/running", get(api_sessions_running))
        // v1.7.0: chat folders. The built-in `default` folder always exists and
        // cannot be deleted; a deleted folder hands its conversations back to it.
        .route(
            "/api/folders",
            get(api_folders_list).post(api_folders_create),
        )
        .route(
            "/api/folders/{id}",
            axum::routing::patch(api_folder_rename).delete(api_folder_delete),
        )
        .route("/api/sessions/{id}/folder", post(api_session_folder))
        .route(
            "/api/sessions/{id}",
            axum::routing::delete(api_session_delete).patch(api_session_rename),
        )
        .route("/api/sessions/{id}/cancel", post(api_session_cancel))
        // v5.3.1: per-session Cruise Mode state + toggle.
        .route(
            "/api/sessions/{id}/cruise",
            get(api_session_cruise_get).post(api_session_cruise_post),
        )
        // v1.3.0: archive (soft delete) + title search.
        .route("/api/sessions/{id}/fork", post(api_session_fork))
        // v3.2: session event log, telemetry, replay and recovery endpoints.
        .route("/api/sessions/{id}/events", get(api_session_events))
        .route("/api/sessions/{id}/telemetry", get(api_session_telemetry))
        // v4.0.0 QA (F5): the GUI twin of `close export`.
        .route("/api/sessions/{id}/export", get(api_session_export))
        .route("/api/sessions/{id}/replay", post(api_session_replay))
        .route("/api/sessions/{id}/recover", post(api_session_recover))
        .route("/api/sessions/{id}/archive", post(api_session_archive))
        .route("/api/sessions/{id}/unarchive", post(api_session_unarchive))
        .route("/api/sessions/search", get(api_sessions_search))
        // v5.1.0 Atelier: the mission view reads the ledger under the data root.
        // v5.3.0 adds one-click mission control (stop / pause / resume); every
        // route sits behind the same /api/* bearer-token gate.
        .route("/api/atelier/missions", get(api_atelier_missions))
        .route("/api/atelier/mission", get(api_atelier_mission))
        .route("/api/atelier/mission/stop", post(api_atelier_mission_stop))
        .route("/api/atelier/mission/pause", post(api_atelier_mission_pause))
        .route("/api/atelier/mission/resume", post(api_atelier_mission_resume))
        // v1.4.0 Close (Beta): durable items + the sessions dispatched from
        // them. Local-first: SQLite only, no cloud, no external scheduler.
        // v1.5.0 Close is a CONVERSATION with an orchestrator; these two routes
        // open/create it and feed the read-only rail beside it.
        .route("/api/close/session", post(api_close_session))
        .route("/api/close/state", get(api_close_state))
        .route("/api/items", get(api_items_list).post(api_items_create))
        .route("/api/items/{id}", get(api_item_get))
        .route("/api/items/{id}/dispatch", post(api_item_dispatch))
        .route("/api/items/{id}/status", post(api_item_status))
        .route(
            "/api/items/{id}/tasks/{sid}/cancel",
            post(api_item_task_cancel),
        )
        // v4.3.0: unified pause — stop every dispatched task of an item.
        .route("/api/items/{id}/stop-all", post(api_item_stop_all))
        .route("/api/session/active", post(api_session_active))
        .route("/api/session/truncate", post(api_session_truncate))
        .route(
            "/api/reasoning",
            get(api_reasoning_get).post(api_reasoning_post),
        )
        .route(
            "/api/settings",
            get(api_settings_get).post(api_settings_post),
        )
        // v3.0 R14-K: the keychain, as an explicit user action. Migration used to
        // be a startup side effect — the thing that hung a re-signed build — so it
        // now lives behind these three routes and nowhere else.
        .route("/api/settings/keyring", get(api_keyring_status))
        .route("/api/settings/keyring/migrate", post(api_keyring_migrate))
        .route("/api/settings/keyring/retry", post(api_keyring_retry))
        // v3.0 R20-B: the three ways out of a broken key, per slot.
        //   retry     — free, and what the user usually wants;
        //   put       — the key typed again, written into the keychain;
        //   plaintext — the key typed again, kept in config.toml ON PURPOSE.
        .route("/api/settings/keyring/put", post(api_keyring_put))
        .route(
            "/api/settings/keyring/plaintext",
            post(api_keyring_plaintext),
        )
        .route("/api/settings/keyring/reseal", post(api_keyring_reseal))
        // v3.0 R13-A: the recent egress lines, so "log mode records every
        // request" is something a user can look at instead of trusting.
        .route("/api/net/egress", get(api_net_egress))
        // v1.2.0: the advisor switcher the settings pane drives.
        .route("/api/advisor", get(api_advisor_get).post(api_advisor_post))
        // v1.3.5: self-update. All network I/O happens here in Rust (the webview
        // CSP forbids github.com); the UI only reads status and asks for actions.
        .route("/api/update/status", get(api_update_status))
        .route("/api/update/check", post(api_update_check))
        .route("/api/update/download", post(api_update_download))
        .route("/api/update/cancel", post(api_update_cancel))
        .route("/api/update/install", post(api_update_install))
        .route(
            "/api/profiles",
            get(api_profiles_get).post(api_profiles_post),
        )
        .route("/api/profile/active", post(api_profile_active))
        .route(
            "/api/allowlist",
            get(api_allowlist_get).delete(api_allowlist_delete),
        )
        // v2.1.1: the command rule table (CLOSE_PERMISSION_ALLOW / DENY) had no
        // surface at all. GET reports what the running process will use; PUT
        // writes the file the NEXT launch reads.
        .route(
            "/api/permission/rules",
            get(api_permission_rules_get).put(api_permission_rules_put),
        )
        // v3.2: sandbox capability/backend/enforcement + trust-aware preset
        // catalog (same snapshot as `close sandbox show --json`).
        .route("/api/sandbox/status", get(api_sandbox_status))
        .route("/api/permissions/presets", get(api_permissions_presets))
        .route("/api/permissions/preset", post(api_set_permission_preset))
        .route("/api/permissions/approval", post(api_set_approval_policy))
        .route(
            "/api/project/trust",
            get(api_project_trust_get).post(api_project_trust_post),
        )
        .route("/api/files", get(api_files_tree))
        .route("/api/files/content", get(api_files_content))
        // v3.0.6 (I-01): the review diff's "before" side, resolved through the
        // task manifest instead of an arbitrary path.
        .route("/api/preimage", get(api_preimage))
        .route("/api/tools", get(api_tools_list).post(api_tools_delete))
        // v4.1.0: installed skill packs + routing metadata (skills panel / API).
        .route("/api/skills", get(api_skills_list))
        .route("/api/subagents", get(api_subagents))
        // v5.3.1: the session worktree and the sub-agent handles of THIS
        // process. A session may enter a worktree of its own workspace and
        // leave it again; nothing here ever merges anything.
        .route("/api/worktree", get(api_worktree_get))
        .route("/api/worktree/enter", post(api_worktree_enter))
        .route("/api/worktree/exit", post(api_worktree_exit))
        // v5.3.1: the children this process is running, and the three things
        // a user can do with them: steer, wait, stop.
        .route("/api/agents", get(api_agents_list))
        .route("/api/agents/send", post(api_agents_send))
        .route("/api/agents/wait", post(api_agents_wait))
        .route("/api/agents/interrupt", post(api_agents_interrupt))
        // v3.0.3 R27: the records that name no conversation get their own
        // surface; asking for them is explicit, and clearing is a user action.
        .route("/api/subagents/unknown", get(api_subagents_unknown))
        .route(
            "/api/subagents/unknown/clear",
            post(api_subagents_unknown_clear),
        )
        // v1.0.123: background jobs panel (metadata only; output stays in bg_read).
        .route("/api/jobs", get(api_jobs))
        .route("/api/plan", get(api_plan_get))
        // v3.1.2: long-term memory panel API (shares the memory_* tool store).
        .route("/api/memory", get(api_memory_list).post(api_memory_add))
        .route("/api/memory/delete", post(api_memory_delete))
        // v3.1.2: manual /compact over the shared CompactionEngine seam.
        .route("/api/compact", post(api_compact))
        .route("/api/changes", get(api_changes))
        // v3.0 P5: the deliverables index - what THIS conversation changed and
        // produced, aggregated across its turns.
        .route("/api/deliverables", get(api_deliverables))
        // v3.0 R7-B: the workbench's tab set. Persisted app-side, not in
        // localStorage: the GUI is served from 127.0.0.1 on whichever port is
        // free, and a localStorage key is per-origin INCLUDING the port — the
        // tabs would vanish on every restart that picked a different port.
        .route(
            "/api/workbench",
            get(api_workbench_get).put(api_workbench_put),
        )
        // v3.0 R8-F1/F2: the canvas grid and the side conversation's own state.
        // Same reason as the tab set above: app-side, not localStorage.
        .route("/api/canvas", get(api_canvas_get).put(api_canvas_put))
        .route("/api/sidechat", get(api_sidechat_get).put(api_sidechat_put))
        // v3.0 R2-E: image generation is its own endpoint + its own settings.
        .route("/api/image", get(api_image_get).put(api_image_put))
        .route("/api/image/test", post(api_image_test))
        .route("/api/hardware", get(api_hardware))
        // v1.1.4: the runtime capability contract. Additive; existing clients
        // are unaffected, and the shell injects the same data as __CAPS__.
        .route("/api/platform", get(api_platform))
        .route("/api/vendors", get(api_vendors).post(api_vendors_post))
        .route("/api/models", get(api_models))
        .route("/api/models/discover", post(api_models_discover))
        // v3.1.1 (G04): first-run wizard. Local discovery, connection test and
        // the workspace folder picker. All three are authenticated like every
        // other /api route (the middleware covers them).
        .route("/api/setup/local", get(api_setup_local))
        .route("/api/setup/test", post(api_setup_test))
        .route("/api/setup/folders", get(api_setup_folders))
        .route("/api/model", post(api_model_set))
        // v1.0.109-C: client-side failures travel to the server log. The desktop
        // shell disables devtools, so a page-side exception was previously
        // invisible — which is how "the panel never polls" stayed unexplained.
        .route("/api/client-log", post(api_client_log))
        .route("/api/chat", post(api_chat))
        .route("/api/task/estimate", post(api_task_estimate))
        .route("/api/cancel", post(api_cancel))
        .route("/api/hanging/kill", post(api_hanging_kill))
        .route("/api/ask", post(api_ask))
        // v1.0.126: the click on an in-place approval card. The old
        // /api/confirm and /api/override stay 404 forever (asserted in tests).
        .route("/api/approve", post(api_approve))
        .route("/api/undo", post(api_undo))
        .route(
            "/api/upload",
            post(api_upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/sound/{name}", get(api_sound))
        .route("/api/cli/open", post(api_cli_open))
        // v3.1.2: durable automation surfaces (schedule, goal, team DAG,
        // workflow + ralph, webhook rules and notifications). All /api routes
        // are covered by api_auth; /hooks/{id} is the signed public trigger.
        .route(
            "/api/schedule",
            get(api_schedule_list).post(api_schedule_create),
        )
        .route("/api/schedule/history", get(api_schedule_history))
        .route("/api/schedule/tick", post(api_schedule_tick))
        .route(
            "/api/schedule/{id}",
            get(api_schedule_view)
                .patch(api_schedule_patch)
                .delete(api_schedule_delete),
        )
        .route("/api/schedule/{id}/run", post(api_schedule_run))
        .route("/api/goal", get(api_goal_get).post(api_goal_create))
        .route("/api/goal/command", post(api_goal_command))
        .route("/api/team/tasks", get(api_team_list).post(api_team_create))
        .route("/api/team/tasks/{id}", get(api_team_get))
        .route("/api/team/tasks/{id}/update", post(api_team_update))
        .route("/api/team/mode", post(api_team_mode))
        .route(
            "/api/workflows",
            get(api_workflows_list).post(api_workflows_save),
        )
        .route("/api/workflows/runs", get(api_workflow_runs))
        .route("/api/workflows/runs/{id}", get(api_workflow_run_get))
        .route("/api/workflows/ralph", post(api_ralph_run))
        .route("/api/workflows/{name}", delete(api_workflows_delete))
        .route("/api/workflows/{name}/run", post(api_workflow_run))
        .route(
            "/api/webhooks",
            get(api_webhooks_list).post(api_webhooks_create),
        )
        .route(
            "/api/webhooks/notifications",
            get(api_webhook_notifications),
        )
        .route(
            "/api/webhooks/notifications/read",
            post(api_webhook_notifications_read),
        )
        .route(
            "/api/webhooks/{id}",
            get(api_webhook_get)
                .patch(api_webhook_patch)
                .delete(api_webhook_delete),
        )
        .route("/api/webhooks/{id}/test", post(api_webhook_test))
        .route("/hooks/{id}", post(api_webhook_trigger))
        // v2.2.1: the protocol event stream (its own extension layer).
        .merge(protocol_events)
        // v1.0.107: embedded workspace (files, terminal stream, tool results).
        .merge(crate::workspace::api_routes())
        .merge(crate::eco_api::api_routes())
        .with_state(state.clone())
        .layer(axum::middleware::from_fn_with_state(state, api_auth))
        .layer(cors)
}

/// H1: per-process API token gate.
///
/// Static assets (`/`, `/style.css`, `/app.js`, ...) are served WITHOUT auth —
/// the WebView loads them via `<link>`/`<script>` which cannot attach headers.
/// Every `/api/*` route requires `Authorization: Bearer <token>`, and the SSE
/// streams (`/events` and the protocol stream `/api/events`) require
/// `?token=<token>` (EventSource cannot set headers).
/// The token is random per process and injected into the WebView by the Tauri
/// shell (`window.__API_TOKEN__`), so external local processes / malicious web
/// pages cannot drive the agent API.
/// Constant-time string comparison for bearer/asset tokens (P2-3).
pub(super) fn constant_time_eq_str(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Extract one named query parameter without decoding (token values are hex).
pub(super) fn query_param<'a>(query: Option<&'a str>, name: &str) -> Option<&'a str> {
    query?.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        if k == name {
            Some(v)
        } else {
            None
        }
    })
}

pub(super) async fn api_auth(
    State(state): State<Arc<ServerState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    // Static assets need no auth because <script>/<link> cannot attach headers.
    // Only registered embedded assets are public; arbitrary paths are not.
    // v4.0.0 QA (B3): the three synthesized notification WAVs are fixed local
    // static assets with no sensitive data. <audio> cannot attach an
    // Authorization header, so they are public like the embedded assets — still
    // behind the Host fence below (host_guarded includes /api/).
    let is_public_sound =
        path == "/api/sound/ask" || path == "/api/sound/done" || path == "/api/sound/error";
    let is_static = path == "/"
        || path == "/favicon.ico"
        || path == "/healthz"
        || path == "/readyz"
        || is_public_sound
        || embedded_asset(&path).is_some();
    let is_hook = path.starts_with("/hooks/") || path.starts_with("/webhooks/generic/");
    let host_guarded = path == "/events"
        || path == "/api/events"
        || path.starts_with("/api/")
        || path == "/api"
        || is_hook;
    // v3.2: browser host fence. Loopback authorities are always trusted;
    // reverse-proxy / custom hostnames must be passed as --trusted-host.
    //
    // P2-2: the fence now runs BEFORE the /hooks/*, /webhooks/generic/* and
    // static fast paths, and requires a present, non-empty Host for every
    // guarded surface. Only test-oriented state carries allow_missing_host.
    if host_guarded {
        let host_ok = host_allowed(
            &state,
            req.headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok()),
        );
        if !host_ok {
            tracing::warn!(path = %path, host = ?req.headers().get(header::HOST), "rejected an API request from an untrusted Host");
            return error_response(
                StatusCode::FORBIDDEN,
                "host_not_allowed",
                "a Host header is required and its authority must be allowed; start close web with --trusted-host <authority>",
            );
        }
    }
    // Static assets and webhook triggers authenticate by other means.
    if is_static || is_hook {
        return next.run(req).await;
    }
    // Everything else is API-ish.
    let bearer_ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| constant_time_eq_str(t, &state.api_token))
        .unwrap_or(false);
    let token_ok = if path == "/events" || path == "/api/events" {
        // EventSource cannot set headers: the SSE stream still takes the
        // master token from the query string (no file-serving surface there).
        query_param(query.as_deref(), "token")
            .map(|t| constant_time_eq_str(t, &state.api_token))
            .unwrap_or(false)
    } else if path == "/api/asset" {
        // P2-3: /api/asset never accepts the master token in the query string.
        // Either an Authorization header (API clients/tests) or a short-lived
        // single-use asset token (?asset_token=...) minted by
        // /api/asset/token is accepted; the handler spends the one-time token
        // and binds it to the requested path.
        bearer_ok
            || query_param(query.as_deref(), "asset_token")
                .map(|t| !t.is_empty())
                .unwrap_or(false)
    } else {
        bearer_ok
    };

    // v1.0.109: a rejected request used to vanish without a trace, which made
    // "the panel never polls" indistinguishable from "the panel is broken".
    // One line per rejection is cheap and answers the first diagnostic question.
    if !token_ok {
        tracing::warn!(path = %path, "rejected an API request without a valid token");
    }
    if token_ok {
        next.run(req).await
    } else {
        tracing::warn!(path = %path, "API auth rejected (missing/bad token)");
        error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing or invalid API token",
        )
    }
}

/// v3.2: extract the hostname part of an HTTP authority (`host`, `host:port`,
/// `[v6]`, `[v6]:port`), lowercased.
pub(super) fn authority_host(authority: &str) -> String {
    let a = authority.trim().to_ascii_lowercase();
    if let Some(rest) = a.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return format!("[{}]", &rest[..end]);
        }
        return a;
    }
    a.split(':').next().unwrap_or("").to_string()
}

/// v3.2: Host fence for the /api and /events surfaces.
pub(super) fn host_allowed(state: &ServerState, host_header: Option<&str>) -> bool {
    // The fence exists to stop a browser on another origin (DNS rebinding)
    // from driving the API. P2-2: a missing or empty Host FAILS CLOSED (403).
    // The only exemption is the explicit allow_missing_host flag set by
    // test-oriented constructors, never by production startup.
    let allow_missing = state.web_guard.read().allow_missing_host;
    let Some(raw) = host_header else {
        return allow_missing;
    };
    let authority = raw.trim().to_ascii_lowercase();
    if authority.is_empty() {
        return allow_missing;
    }
    let host = authority_host(&authority);
    if host == "localhost"
        || host == "127.0.0.1"
        || host == "[::1]"
        || host == "::1"
        || (host.starts_with("127.") && host.chars().all(|c| c.is_ascii_digit() || c == '.'))
    {
        return true;
    }
    let guard = state.web_guard.read();
    let authority_port = authoritative_port(&authority);
    for trusted in &guard.trusted_hosts {
        let t = trusted.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        if t == authority {
            return true;
        }
        let t_host = authority_host(&t);
        let t_port = authoritative_port(&t);
        if t_host == host && t_port.is_none() {
            // A bare trusted host accepts any port on that host.
            return true;
        }
        if t_host == host && t_port == authority_port {
            return true;
        }
    }
    false
}

pub(super) fn authoritative_port(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.find("]:").map(|i| &rest[i + 2..]);
    }
    if !authority.contains(':') {
        return None;
    }
    let (_, p) = authority.rsplit_once(':')?;
    if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() {
        Some(p)
    } else {
        None
    }
}

/// v3.2: public health probe for close web (no token, no secrets).
pub(super) async fn api_healthz(State(state): State<Arc<ServerState>>) -> axum::response::Response {
    let tls = state.web_guard.read().tls;
    Json(serde_json::json!({
        "status": "ok",
        "service": "close-gui",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": close_app_server::PROTOCOL_VERSION.to_string(),
        "pid": std::process::id(),
        "tls": tls,
    }))
    .into_response()
}

/// v3.2: readiness probe (503 while the HTTP listener is draining is not
/// modelled in the desktop shell, so this answers ready whenever the route
/// is served).
pub(super) async fn api_readyz(State(_state): State<Arc<ServerState>>) -> axum::response::Response {
    Json(serde_json::json!({ "status": "ready" })).into_response()
}

/// v3.2: web-mode facts for the standalone browser shell (token-protected).
pub(super) async fn api_web_info(
    State(state): State<Arc<ServerState>>,
) -> axum::response::Response {
    let guard = state.web_guard.read();
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": close_app_server::PROTOCOL_VERSION.to_string(),
        "standalone": true,
        "shared_backend": true,
        "tls": guard.tls,
        "public_url": guard.public_url,
        "trusted_hosts": guard.trusted_hosts,
        "auth": "bearer-token-fragment",
    }))
    .into_response()
}

pub(super) async fn index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, APP_CSP),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        INDEX_HTML,
    )
}

impl<S, T> FromRequest<S> for BomJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let _ = state;
        let bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
            Ok(b) => b,
            Err(e) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "read_body",
                    &format!("failed to read body: {e}"),
                ))
            }
        };
        let stripped: &[u8] = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        match serde_json::from_slice::<T>(stripped) {
            Ok(v) => Ok(BomJson(v)),
            Err(e) => Err(error_response(
                StatusCode::BAD_REQUEST,
                "bad_json",
                &format!("failed to parse JSON body: {e}"),
            )),
        }
    }
}
