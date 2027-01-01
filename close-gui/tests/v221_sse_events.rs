//! v2.2.1: GET /api/events — the close-app-server protocol stream.
//!
//! These tests drive the SHIPPED router (with its bearer/query-token
//! middleware) and read real SSE bytes, so what is asserted is what a browser
//! would receive, not a re-implementation of the handler.
//!
//! The bridge is fed by a tap on the GUI's own `AgentEvent` broadcast, so every
//! test pushes the SAME event the runtime pushes at that emission point and then
//! checks the protocol frame that reaches the subscriber.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::{Request, StatusCode};
use axum::Router;
use futures_util::StreamExt;
use tokio::sync::{broadcast, mpsc};
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::{AgentEvent, EvidenceDto};
use close_gui::server::{lag_frame, plan_items_from_text, router, ProtocolBridge};
use close_gui::state::ServerState;

const TOKEN: &str = "v221-sse-test-token";

/// Generous: the tap is a separate thread, but every wait here is normally
/// sub-millisecond. A timeout means the wiring is broken, not that the machine
/// was slow.
const WAIT: Duration = Duration::from_secs(10);

struct Harness {
    /// Kept alive so the SQLite file survives the test body.
    _dir: tempfile::TempDir,
    state: Arc<ServerState>,
    app: Router,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open_at(&dir.path().join("events.db")).expect("db");
        let (event_tx, _events) = broadcast::channel::<AgentEvent>(2048);
        let (command_tx, _commands) = mpsc::unbounded_channel();
        let state = Arc::new(ServerState::new_with_db_and_token(
            event_tx,
            command_tx,
            db,
            TOKEN.to_string(),
        ));
        let app = router(state.clone());
        Self {
            _dir: dir,
            state,
            app,
        }
    }

    /// Open the protocol stream. `extra` is appended to the query string.
    async fn open(&self, extra: &str) -> Frames {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/api/events?token={TOKEN}{extra}"))
            .header("content-length", "0")
            .body(Body::empty())
            .expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the protocol stream must open for a valid token"
        );
        Frames::new(response.into_body().into_data_stream())
    }

    /// Push the event the runtime pushes at one emission point.
    fn emit(&self, event: AgentEvent) {
        self.state
            .event_tx
            .send(event)
            .expect("the tap holds one receiver, so a send must always land");
    }
}

struct Frames {
    stream: BodyDataStream,
    buffer: String,
}

impl Frames {
    fn new(stream: BodyDataStream) -> Self {
        Self {
            stream,
            buffer: String::new(),
        }
    }

    /// The next frame exactly as it went on the wire, `\n\n` included.
    async fn next_raw(&mut self) -> Option<String> {
        loop {
            if let Some(index) = self.buffer.find("\n\n") {
                return Some(self.buffer.drain(..index + 2).collect());
            }
            let chunk = tokio::time::timeout(WAIT, self.stream.next())
                .await
                .expect("timed out waiting for an SSE frame");
            match chunk {
                Some(Ok(bytes)) => self.buffer.push_str(&String::from_utf8_lossy(&bytes)),
                Some(Err(error)) => panic!("SSE body error: {error}"),
                None => return None,
            }
        }
    }

    /// The payload of the next `data:` frame.
    async fn next_frame(&mut self) -> Option<String> {
        let raw = self.next_raw().await?;
        let mut lines = raw.lines().filter_map(|line| line.strip_prefix("data: "));
        let first = lines.next().unwrap_or("").to_string();
        assert!(
            lines.next().is_none(),
            "one frame carries one data line, got: {raw:?}"
        );
        Some(first)
    }

    async fn next_json(&mut self) -> serde_json::Value {
        let frame = self.next_frame().await.expect("expected a frame");
        serde_json::from_str(&frame)
            .unwrap_or_else(|error| panic!("frame is not JSON ({error}): {frame}"))
    }
}

fn tool_started(turn: &str, call: &str, name: &str) -> AgentEvent {
    AgentEvent::ToolCallStarted {
        task_id: turn.to_string(),
        tool_call_id: call.to_string(),
        name: name.to_string(),
        args: serde_json::json!({"command": "ls -la"}),
    }
}

#[tokio::test]
async fn handshake_is_the_first_frame_and_carries_the_protocol_version() {
    let harness = Harness::new();
    let mut frames = harness.open("").await;

    let hello = frames.next_json().await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(
        hello["protocol_version"],
        close_app_server::PROTOCOL_VERSION.to_string(),
        "the handshake must announce the version this build speaks"
    );
    assert!(
        hello["server_version"].as_str().is_some_and(|v| !v.is_empty()),
        "the handshake must name the build"
    );
}

#[tokio::test]
async fn sse_frames_use_the_data_prefix_and_a_blank_line_terminator() {
    let harness = Harness::new();
    let mut frames = harness.open("").await;
    frames.next_frame().await.expect("hello");

    harness.emit(tool_started("turn-format", "c1", "run_shell"));
    let raw = frames.next_raw().await.expect("a frame");

    assert!(raw.starts_with("data: "), "frame must start with data: {raw:?}");
    assert!(raw.ends_with("\n\n"), "frame must end with a blank line: {raw:?}");
    assert!(
        raw.contains("tool_call_started"),
        "frame must carry the event: {raw:?}"
    );
}

#[tokio::test]
async fn tool_call_events_reach_the_subscriber_in_protocol_shape() {
    let harness = Harness::new();
    let mut frames = harness.open("").await;
    frames.next_frame().await.expect("hello");

    harness.emit(AgentEvent::StatusChanged {
        status: "running".to_string(),
        task_id: Some("turn-tools".to_string()),
    });
    harness.emit(tool_started("turn-tools", "c1", "run_shell"));
    harness.emit(AgentEvent::ToolCallFinished {
        task_id: "turn-tools".to_string(),
        tool_call_id: "c1".to_string(),
        name: "run_shell".to_string(),
        status: "error".to_string(),
        output: None,
        error: Some("exit_code=2\nboom".to_string()),
        duration_ms: Some(17),
        images: Vec::new(),
        // v3.0.6 (I-54): the exit code is part of the finished-call wire shape.
        exit_code: Some(2),
    });

    let started = frames.next_json().await;
    assert_eq!(started["type"], "turn_started");
    assert_eq!(started["turn_id"], "turn-tools");
    assert_eq!(started["seq"], 1);
    assert_eq!(started["mode"], "do");

    let call = frames.next_json().await;
    assert_eq!(call["type"], "tool_call_started");
    assert_eq!(call["call_id"], "c1");
    assert_eq!(call["name"], "run_shell");
    assert_eq!(call["seq"], 2, "seq must advance per event");
    assert!(
        call["args"]["preview"].as_str().is_some_and(|p| p.contains("ls -la")),
        "the bounded argument preview must carry the call: {call}"
    );

    let finished = frames.next_json().await;
    assert_eq!(finished["type"], "tool_call_finished");
    assert_eq!(finished["ok"], false, "a failed status is not ok");
    assert_eq!(finished["seq"], 3);
    assert_eq!(
        finished["exit_code"], 2,
        "the exit_code=N line in the output becomes the wire exit code"
    );
    assert_eq!(finished["duration_ms"], 17);
}

#[tokio::test]
async fn every_subscriber_receives_the_same_frame() {
    let harness = Harness::new();
    let mut first = harness.open("").await;
    let mut second = harness.open("").await;
    first.next_frame().await.expect("hello #1");
    second.next_frame().await.expect("hello #2");

    harness.emit(tool_started("turn-many", "c1", "read_file"));

    let a = first.next_json().await;
    let b = second.next_json().await;
    assert_eq!(a, b, "every subscriber sees the same bytes");
    assert_eq!(a["type"], "tool_call_started");
    assert_eq!(a["turn_id"], "turn-many");
}

#[tokio::test]
async fn a_disconnected_subscriber_does_not_stop_the_bridge() {
    let harness = Harness::new();
    let mut first = harness.open("").await;
    assert!(
        first.next_frame().await.expect("hello").contains("hello"),
        "the first subscriber was really attached before it left"
    );
    drop(first);

    // Nothing panics while nobody is reading, and nothing wedges.
    for call in 0..16 {
        harness.emit(tool_started("turn-drop", &format!("c{call}"), "run_shell"));
    }

    let mut survivor = harness.open("").await;
    survivor.next_frame().await.expect("hello");
    harness.emit(tool_started("turn-drop", "after", "run_shell"));

    // Every frame is a well-formed event of this turn, the sequence counts
    // exactly what was published, and the marker arrives: a dead subscriber
    // neither panics nor wedges the ring. (Which of the 16 earlier events got
    // translated is a race between the tap and the reconnect, so it is not
    // asserted; the invariant is that nothing is invented and nothing rewinds.)
    let mut seen = 0u64;
    loop {
        let frame = survivor.next_json().await;
        assert_eq!(frame["type"], "tool_call_started");
        assert_eq!(frame["turn_id"], "turn-drop");
        seen += 1;
        assert_eq!(
            frame["seq"].as_u64(),
            Some(seen),
            "seq must count exactly the frames that were published"
        );
        if frame["call_id"] == "after" {
            break;
        }
        assert!(seen < 64, "the bridge must never invent frames");
    }
    assert!(seen <= 17, "at most the 16 queued events plus the marker");
    assert_eq!(
        harness.state.event_tx.receiver_count(),
        1,
        "only the tap remains on the GUI's own event channel"
    );
}

#[tokio::test]
async fn a_slow_subscriber_is_dropped_instead_of_blocking_the_publisher() {
    // Small ring so "slow" is reachable without sending a thousand frames.
    let bridge = ProtocolBridge::with_capacity(2);
    let mut slow = bridge.subscribe();
    assert!(bridge.has_subscribers());

    for index in 0..8 {
        assert!(
            bridge.publish_json(format!("{{\"type\":\"frame\",\"n\":{index}}}")),
            "a full ring must never refuse the publisher"
        );
    }

    let missed = match slow.try_recv() {
        Err(broadcast::error::TryRecvError::Lagged(missed)) => missed,
        Ok(frame) => panic!("expected the slow lane to be told what it lost, got {frame}"),
        Err(other) => panic!("expected Lagged, got {other:?}"),
    };
    assert!(missed >= 1, "at least one frame was dropped for the slow reader");
    assert_eq!(
        bridge.subscriber_count(),
        1,
        "dropping frames must not drop the subscriber"
    );

    let lag: serde_json::Value = serde_json::from_str(&lag_frame(missed)).expect("lag frame");
    assert_eq!(lag["type"], "lag");
    assert_eq!(lag["missed"], missed);
    assert!(
        lag["protocol_version"].as_str().is_some(),
        "a lag notice still states the version it belongs to"
    );
}

#[tokio::test]
async fn no_subscribers_means_no_work_and_no_replay() {
    // Nothing is listening: the bridge refuses to publish instead of buffering,
    // and a late subscriber is never handed what happened before it arrived.
    let bridge = ProtocolBridge::new();
    assert_eq!(bridge.subscriber_count(), 0);
    assert!(!bridge.has_subscribers());
    assert!(!bridge.publish_json("{\"type\":\"before\"}".to_string()));
    assert!(!bridge.publish_lag(4));

    let mut rx = bridge.subscribe();
    assert!(bridge.publish_json("{\"type\":\"live\"}".to_string()));
    let first = rx.try_recv().expect("the live frame");
    assert_eq!(
        &*first, "{\"type\":\"live\"}",
        "the ring starts at the subscription, not at process start"
    );

    // The production tap keeps running with nobody subscribed: events neither
    // panic nor accumulate into the next client's stream.
    let harness = Harness::new();
    for call in 0..8 {
        harness.emit(tool_started("turn-quiet", &format!("c{call}"), "run_shell"));
    }

    let mut frames = harness.open("").await;
    frames.next_frame().await.expect("hello");
    harness.emit(tool_started("turn-quiet", "live", "run_shell"));

    let mut guard = 0;
    loop {
        let frame = frames.next_json().await;
        if frame["call_id"] == "live" {
            break;
        }
        guard += 1;
        assert!(guard < 64, "the live marker must arrive");
    }
}

#[tokio::test]
async fn a_version_mismatch_is_answered_with_one_error_frame_and_ends() {
    let harness = Harness::new();
    let mut frames = harness.open("&protocol_version=9.0").await;

    let error = frames.next_json().await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["code"], "incompatible_protocol_version");
    assert_eq!(error["retryable"], false);
    assert_eq!(error["seq"], 0, "a protocol-level error is not turn-scoped");
    assert!(
        frames.next_frame().await.is_none(),
        "the refused stream must close instead of streaming events"
    );
}

#[tokio::test]
async fn a_malformed_protocol_version_is_reported_without_a_panic() {
    let harness = Harness::new();
    let mut frames = harness.open("&protocol_version=one").await;

    let error = frames.next_json().await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["code"], "malformed_protocol_version");
    assert!(
        error["message"].as_str().is_some_and(|m| m.contains("major.minor")),
        "the error must say what shape was expected: {error}"
    );
}

#[tokio::test]
async fn a_turn_is_bracketed_once_and_a_duplicate_ending_is_dropped() {
    let harness = Harness::new();
    let mut frames = harness.open("").await;
    frames.next_frame().await.expect("hello");

    harness.emit(AgentEvent::StatusChanged {
        status: "running".to_string(),
        task_id: Some("turn-life".to_string()),
    });
    harness.emit(AgentEvent::TurnOutcome {
        // v3.0.6 (I-11): a loop event now carries the turn it belongs to.
        task_id: Some("turn-life".to_string()),
        terminal: "done".to_string(),
        downgrade_reason: None,
        evidence: EvidenceDto::default(),
        // A completed turn carries no failure detail (v3.0 R3-B) and no
        // wall-clock limit (v3.0.3 F3).
        stage: None,
        cause: None,
        limit_secs: None,
    });
    // The runtime also reports assistant_done (and a cancel) on the same path.
    // The wire allows exactly one turn_finished, and the first one wins.
    harness.emit(AgentEvent::AssistantDone {
        task_id: "turn-life".to_string(),
    });
    harness.emit(AgentEvent::Cancelled {
        task_id: "turn-life".to_string(),
    });
    harness.emit(tool_started("turn-life", "late", "run_shell"));

    let started = frames.next_json().await;
    assert_eq!(started["type"], "turn_started");
    assert_eq!(started["seq"], 1);

    let finished = frames.next_json().await;
    assert_eq!(finished["type"], "turn_finished");
    assert_eq!(finished["reason"], "completed");
    assert_eq!(finished["seq"], 2);

    let after = frames.next_json().await;
    assert_eq!(after["type"], "tool_call_started");
    assert_eq!(
        after["seq"], 3,
        "the two duplicate endings must not consume sequence numbers"
    );
}

#[tokio::test]
async fn a_reported_plan_step_becomes_a_full_status_snapshot() {
    let plan = "- [ ] \u{8bfb}\u{53d6}\u{4e8b}\u{4ef6}\u{5b9a}\u{4e49}\n2. \u{5199}\u{6865}\u{63a5}\n3) \u{8dd1}\u{6d4b}\u{8bd5}\n";
    let items = plan_items_from_text(plan, 2);

    assert_eq!(items.len(), 3, "every plan row ships, not just the done one");
    assert_eq!(items[0].title, "\u{8bfb}\u{53d6}\u{4e8b}\u{4ef6}\u{5b9a}\u{4e49}");
    assert_eq!(items[1].title, "\u{5199}\u{6865}\u{63a5}");
    assert_eq!(items[2].title, "\u{8dd1}\u{6d4b}\u{8bd5}");
    assert_eq!(items[0].id, "1");
    let status = |index: usize| {
        serde_json::to_string(&items[index].status).expect("status serializes")
    };
    assert_eq!(status(0), "\"completed\"");
    assert_eq!(status(1), "\"completed\"");
    assert_eq!(status(2), "\"in_progress\"", "the next row is in progress");
}
