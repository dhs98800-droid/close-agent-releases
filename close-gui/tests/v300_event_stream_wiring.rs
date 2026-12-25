//! v3.0: the event stream wiring, pinned where it lives.
//!
//! The defect this replaces was not a missing feature: the client had a complete
//! protocol reader, aimed at `/app-server/events` (a route no build serves), over
//! POST ndjson (the route is GET SSE), and it only accepted a `hello_ack`
//! handshake (the transport sends `hello`). Three independent mistakes, each of
//! which alone was enough to keep the stream dead, so each is pinned separately
//! here rather than as one "it works" assertion.

fn app_js() -> &'static str {
    static SRC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SRC.get_or_init(close_gui::server::app_js_source)
}

fn section(start: &str, end: &str) -> &'static str {
    let at = app_js().find(start).unwrap_or_else(|| panic!("{start} is gone"));
    let tail = &app_js()[at..];
    let stop = tail
        .find(end)
        .unwrap_or_else(|| panic!("{end} is gone"));
    &tail[..stop]
}

#[test]
fn the_protocol_client_targets_the_route_the_server_actually_serves() {
    assert!(
        app_js().contains("const APP_SERVER_PATH = \"/api/events\";"),
        "the client must subscribe to GET /api/events, the route close-gui serves"
    );
    assert!(
        !app_js().contains("/app-server/events"),
        "the dead route is back: no build ever served it, so the stream cannot start"
    );
}

#[test]
fn the_transport_is_get_sse_not_post_ndjson() {
    let connect = section("function appServerConnect(", "function appServerPump(");
    assert!(
        connect.contains("method: \"GET\""),
        "the route is answered by GET; a POST cannot reach the stream"
    );
    assert!(
        !connect.contains("application/x-ndjson"),
        "ndjson bodies are not what this route speaks"
    );
    assert!(
        connect.contains("protocol_version="),
        "the client must announce its protocol version to negotiate the handshake"
    );
    assert!(
        connect.contains("token="),
        "SSE paths authenticate from ?token=; without it the stream answers 401"
    );
}

#[test]
fn the_sse_reader_understands_frames_and_keep_alive_comments() {
    let pump = section("function appServerPump(", "function appServerWatchdogStop(");
    assert!(
        pump.contains("indexOf(\"data:\")"),
        "an SSE frame carries its JSON on a data: line"
    );
    assert!(
        pump.contains("line.charAt(0) === \":\""),
        "keep-alive comments must be skipped, not parsed as frames"
    );
    assert!(
        pump.contains("if (line === \"\")"),
        "a blank line ends a frame; without it every frame is glued to the next"
    );
}

#[test]
fn the_handshake_accepts_both_frame_names() {
    let dispatch = section("function appServerDispatch(", "// --- SSE ---");
    assert!(
        dispatch.contains("case \"hello\":"),
        "the transport names its handshake hello; only accepting hello_ack keeps the stream dead"
    );
    assert!(
        dispatch.contains("case \"hello_ack\":"),
        "hello_ack stays accepted for the in-process vocabulary"
    );
}

#[test]
fn a_silent_or_broken_stream_falls_back_and_comes_back() {
    assert!(
        app_js().contains("const APP_SERVER_HELLO_TIMEOUT_MS = 5000;"),
        "the contract says five seconds: a silent handshake must fall back by then"
    );
    assert!(
        app_js().contains("const APP_SERVER_RECOVERY_MS = 30000;"),
        "degradation is a mode, not a verdict: the client must keep probing"
    );
    let degrade = section("function appServerDegrade(", "function appServerStart(");
    assert!(
        degrade.contains("appServer.retryTimer = setTimeout("),
        "a degraded client that never retries can only come back with a page reload"
    );
    assert!(
        degrade.contains("if (wasLive) appServerFullRefresh();"),
        "a repeated failed probe must not re-fetch and flash the transcript"
    );
    let failed = section("function appServerFailed(", "function appServerHandshake(");
    assert!(
        failed.contains("appServer.watchdog") || failed.contains("appServerClose()"),
        "a failure path must tear the connection down, timer included"
    );
}

#[test]
fn rails_refresh_on_the_event_that_changed_them() {
    assert!(
        app_js().contains("function railRefreshSoon()"),
        "the rails need an event-driven refresh, not only their own tick"
    );
    let handler = section("function handleAgentEvent(", "switch (event.type)");
    assert!(
        handler.contains("railRefreshSoon()"),
        "handleAgentEvent must schedule the rail refresh or the tick stays the only source"
    );
    assert!(
        handler.contains("RAIL_REFRESH_EVENTS.indexOf(event.type)"),
        "only the events that actually change a rail may pay for a refresh"
    );
}
