//! v3.2 (agent loop parity): GUI event bridge + frontend asset contract.

use close_gui::events::AgentEvent;

#[test]
fn loop_state_event_maps_to_the_sse_variant() {
    let ev = AgentEvent::from_core_loop_json(
        r#"{"type":"loop_state","turn":2,"step":3,"phase":"tool_batch","queued_turn":1,"queued_step":4}"#,
    )
    .expect("loop_state maps");
    let v = serde_json::to_value(&ev).unwrap();
    assert_eq!(v["type"], "loop_state");
    assert_eq!(v["turn"], 2);
    assert_eq!(v["step"], 3);
    assert_eq!(v["phase"], "tool_batch");
    assert_eq!(v["queued_turn"], 1);
    assert_eq!(v["queued_step"], 4);
}

#[test]
fn retry_events_map_to_sse_variants() {
    let ev = AgentEvent::from_core_loop_json(
        r#"{"type":"retry_scheduled","retry_id":"r1","turn":1,"step":2,"provider":"p","mode":"normal","retry":1,"max_retries":3,"delay_ms":500,"code":"SERVER","message":"HTTP 503"}"#,
    )
    .expect("retry_scheduled maps");
    let v = serde_json::to_value(&ev).unwrap();
    assert_eq!(v["type"], "retry_scheduled");
    assert_eq!(v["retry"], 1);
    assert_eq!(v["max_retries"], 3);
    assert_eq!(v["delay_ms"], 500);
    assert_eq!(v["code"], "SERVER");

    let ev = AgentEvent::from_core_loop_json(
        r#"{"type":"retry_started","retry_id":"r1","turn":1,"step":2,"retry":1}"#,
    )
    .expect("retry_started maps");
    let v = serde_json::to_value(&ev).unwrap();
    assert_eq!(v["type"], "retry_started");
    assert_eq!(v["retry"], 1);
}

#[test]
fn frontend_loop_status_is_a_separate_bounded_script_wired_into_the_shell() {
    let js = include_str!("../web/loop-status.js");
    assert!(js.contains("window.LoopStatus"));
    assert!(js.contains("onStreamEvent"));
    assert!(js.contains("loop_state"));
    assert!(js.contains("retry_scheduled"));
    assert!(js.lines().count() < 4000, "new UI must stay under the 4000-line cap");
    let html = include_str!("../web/index.html");
    assert!(html.contains("loop-status.js"), "index.html must load the chip script");
    let shell = include_str!("../web/app-shell.js");
    assert!(shell.contains("window.LoopStatus.onStreamEvent"));
    let server = include_str!("../src/server.rs");
    assert!(server.contains("/loop-status.js"), "the asset must be embedded in the binary");
    // Existing client slices remain under the 4000-line cap.
    for (name, src) in [
        ("app-core.js", include_str!("../web/app-core.js")),
        ("app-chat.js", include_str!("../web/app-chat.js")),
        ("app-tools.js", include_str!("../web/app-tools.js")),
        ("app-sessions.js", include_str!("../web/app-sessions.js")),
        ("app-shell.js", include_str!("../web/app-shell.js")),
    ] {
        assert!(src.lines().count() <= 4000, "{name} exceeded the 4000-line cap: {}", src.lines().count());
    }
}
