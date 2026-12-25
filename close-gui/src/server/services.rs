use super::*;

/// GET /api/events — the app-server protocol stream.
///
/// The first frame is always `hello` carrying the version both sides will speak.
/// A client that announces an incompatible major gets one protocol `error`
/// frame and the stream closes; the legacy `/events` stream is untouched.
pub(super) async fn api_events(
    Extension(bridge): Extension<Arc<ProtocolBridge>>,
    Query(params): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let mut head: Vec<Result<Event, std::convert::Infallible>> = Vec::new();
    let mut refused = false;
    match params
        .protocol_version
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    {
        None => head.push(Ok(Event::default().data(hello_frame(PROTOCOL_VERSION)))),
        Some(raw) => match raw.parse::<ProtocolVersion>() {
            Ok(client) => match close_app_server::negotiate(client) {
                Ok(ServerMessage::HelloAck {
                    protocol_version, ..
                }) => head.push(Ok(Event::default().data(hello_frame(protocol_version)))),
                Ok(_) => head.push(Ok(Event::default().data(hello_frame(PROTOCOL_VERSION)))),
                Err(error) => {
                    refused = true;
                    head.push(Ok(Event::default()
                        .data(protocol_error_frame(error.code(), &error.to_string()))));
                }
            },
            Err(error) => {
                refused = true;
                head.push(Ok(Event::default().data(protocol_error_frame(
                    "malformed_protocol_version",
                    &error.to_string(),
                ))));
            }
        },
    }

    let tail: EventStream = if refused {
        futures_util::stream::empty().boxed()
    } else {
        BroadcastStream::new(bridge.subscribe())
            .map(|item| {
                let data = match item {
                    Ok(json) => json.as_ref().to_string(),
                    Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(
                        missed,
                    )) => {
                        tracing::warn!(missed, "protocol subscriber lagged; sent a lag frame");
                        lag_frame(missed)
                    }
                };
                Ok::<_, std::convert::Infallible>(Event::default().data(data))
            })
            .boxed()
    };

    Sse::new(futures_util::stream::iter(head).chain(tail).boxed())
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(15)))
}

// ---------------------------------------------------------------------------
// REST API
// ---------------------------------------------------------------------------

/// GET /api/services — live service registry, service-plugin states, profile
/// composition rows/layers and HMR status, in one payload for the Services tab
/// and CLI parity tests.
pub(super) async fn api_services() -> Json<serde_json::Value> {
    let rt = close_core::services::ensure_global();
    close_plugins::services::ensure_services(rt);
    Json(rt.snapshot_json())
}

/// POST /api/services/plugin/toggle — enable/disable a service plugin row by
/// editing the profile patch (minimal departure from bundle defaults), then
/// recompose and reconcile the running service tree.
pub(super) async fn api_services_toggle_plugin(Json(body): Json<TogglePluginBody>) -> Response {
    match close_core::profile::toggle_plugin_row(&body.id, body.name.as_deref(), body.enabled) {
        Ok(outcome) => {
            let rt = close_core::services::ensure_global();
            close_plugins::services::ensure_services(rt);
            Json(serde_json::json!({
                "ok": true,
                "changed": outcome.changed,
                "enabled": outcome.enabled,
                "event": outcome.reload,
                "status": rt.snapshot_json(),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// POST /api/profile/reload — recompose the profile layers now (manual HMR).
/// A malformed layer returns 422 with the error and keeps the last good config.
pub(super) async fn api_profile_reload() -> Response {
    match close_core::profile::global_hmr().reload_now() {
        Ok(ev) => {
            let rt = close_core::services::ensure_global();
            Json(serde_json::json!({
                "ok": true,
                "event": ev,
                "status": rt.snapshot_json(),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "ok": false,
                "error": e.to_string(),
                "hmr": close_core::profile::global_hmr().status(),
            })),
        )
            .into_response(),
    }
}

pub(super) async fn api_state(State(state): State<Arc<ServerState>>) -> Json<AgentStateSnapshot> {
    Json(state.snapshot_clone())
}

/// GET /api/tokenizer — which vocabulary the token counter is using.
///
/// `exact` is true only when a byte-level BPE vocabulary is loaded; otherwise
/// counts come from a calibrated estimate and the UI must not imply precision.
pub(super) async fn api_tokenizer() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "exact": close_core::tokenizer::is_exact(),
        "detail": close_core::tokenizer::describe(),
        "model": close_core::tokenizer::active_model(),
    }))
}
