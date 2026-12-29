//! v5.0.0 — GUI narration side notes: wire shape and runtime wiring.
//!
//! Pinned here:
//!   * `AgentEvent::Narration` serialises with the fixed field names
//!     `task_id` / `call_id` / `text` (both ids are `null` when absent);
//!   * a raw `narration` frame maps onto the same event;
//!   * the runtime wires the `[SAY]` extractor, the narration persistence row
//!     (`[narration] {...}` role=system, skipped when the model context is
//!     rebuilt) and the unknown-loop-event invitation path.

use close_gui::events::AgentEvent;

fn tags_of(value: &serde_json::Value) -> Vec<(String, bool)> {
    value
        .as_object()
        .expect("object")
        .keys()
        .map(|k| (k.clone(), true))
        .collect()
}

#[test]
fn narration_event_serializes_with_fixed_fields() {
    let evt = AgentEvent::Narration {
        task_id: Some("task-1".into()),
        call_id: Some("call-9".into()),
        text: "Checking the external tool".into(),
    };
    // Direct serde serialisation pins the field order of the enum variant.
    let direct = serde_json::to_string(&evt).expect("serialize");
    assert_eq!(
        direct,
        r#"{"type":"narration","task_id":"task-1","call_id":"call-9","text":"Checking the external tool"}"#
    );
    // The SSE writer re-encodes through a JSON Value (keys sorted), so check
    // its payload by field, and that it adds no session_id here.
    let json = evt.to_sse_data();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["task_id"], "task-1");
    assert_eq!(value["call_id"], "call-9");
    assert_eq!(value["text"], "Checking the external tool");
    assert!(value.get("session_id").is_none());

    let nulls = AgentEvent::Narration {
        task_id: None,
        call_id: None,
        text: "One plain sentence".into(),
    };
    assert_eq!(
        serde_json::to_string(&nulls).unwrap(),
        r#"{"type":"narration","task_id":null,"call_id":null,"text":"One plain sentence"}"#
    );
    let value: serde_json::Value = serde_json::from_str(&nulls.to_sse_data()).unwrap();
    assert!(value.get("task_id").is_some(), "task_id field must exist");
    assert!(value.get("call_id").is_some(), "call_id field must exist");
    assert!(value["task_id"].is_null());
    assert!(value["call_id"].is_null());
    let keys = tags_of(&value);
    for field in ["type", "task_id", "call_id", "text"] {
        assert!(keys.iter().any(|(k, _)| k == field), "missing field {field}: {keys:?}");
    }
    assert_eq!(value["type"], "narration");
}

#[test]
fn core_narration_frame_maps_to_the_event() {
    let raw = r#"{"type":"narration","task_id":"t-1","call_id":"c-1","text":"Reading the file"}"#;
    match AgentEvent::from_core_loop_json(raw) {
        Some(AgentEvent::Narration { task_id, call_id, text }) => {
            assert_eq!(task_id.as_deref(), Some("t-1"));
            assert_eq!(call_id.as_deref(), Some("c-1"));
            assert_eq!(text, "Reading the file");
        }
        other => panic!("wrong mapping: {other:?}"),
    }
    let raw = r#"{"type":"narration","text":"Just text"}"#;
    match AgentEvent::from_core_loop_json(raw) {
        Some(AgentEvent::Narration { task_id, call_id, text }) => {
            assert_eq!(task_id, None);
            assert_eq!(call_id, None);
            assert_eq!(text, "Just text");
        }
        other => panic!("wrong mapping: {other:?}"),
    }
}

#[test]
fn runtime_wires_say_extraction_persistence_and_invitations() {
    let src = include_str!("../src/runtime.rs");
    for needle in [
        "close_core::narration::SayStream::new()",
        "close_core::narration::SayGuard::default()",
        "deliver_say_notes(&st, &session, &tid, &say_guard, say_raws)",
        "st.push_history_to(session, \"system\", format!(\"[narration] {payload}\"), None)",
        "text: text",
        "AgentEvent::Narration {",
        "task_id: Some(tid.to_string())",
        "call_id: None",
        "!e.content.starts_with(\"[narration]\")",
        "record_unmapped_loop_event(&session, json)",
        "take_unmapped_event_hints(&session)",
        "history.push(ChatMessage::user(hint))",
    ] {
        assert!(src.contains(needle), "runtime.rs must contain {needle:?}");
    }
    // The completion-side [SAY] extraction never enters the visible stream:
    // `cleaned` is replaced by the SayStream visible remainder before it is
    // pushed into partial_text / pending.
    assert!(src.contains("stream.push(&cleaned)"));
    assert!(src.contains("close_core::narration::SAY_MARKER"));
}
