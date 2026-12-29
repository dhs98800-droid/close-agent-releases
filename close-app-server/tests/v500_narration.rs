//! v5.0.0 — narration event over the app-server protocol.
//!
//! Pinned here: the additive `narration` tag round-trips with the fixed field
//! names `task_id` / `call_id` / `text` (both optional ids serialise as
//! `null`), a `TurnStream` can emit it, and the unknown-frame semantics do not
//! change: an unknown SERVER tag is still rejected, an unknown CLIENT tag still
//! parses as `ClientMessage::Unknown`.

use close_app_server::{AgentMode, ClientMessage, ServerMessage, TurnStream};

#[test]
fn narration_round_trips_with_the_fixed_shape() {
    let msg = ServerMessage::Narration {
        task_id: Some("t-1".to_string()),
        call_id: Some("c-1".to_string()),
        text: "Reading the config file".to_string(),
    };
    let json = serde_json::to_string(&msg).expect("serialize narration");
    assert_eq!(
        json,
        r#"{"type":"narration","task_id":"t-1","call_id":"c-1","text":"Reading the config file"}"#
    );
    let back: ServerMessage = serde_json::from_str(&json).expect("deserialize narration");
    assert_eq!(back, msg);

    let nulls = ServerMessage::Narration {
        task_id: None,
        call_id: None,
        text: "Just a note".to_string(),
    };
    assert_eq!(
        serde_json::to_string(&nulls).unwrap(),
        r#"{"type":"narration","task_id":null,"call_id":null,"text":"Just a note"}"#
    );
    let back: ServerMessage = serde_json::from_str(&serde_json::to_string(&nulls).unwrap()).unwrap();
    assert_eq!(back, nulls);
}

#[test]
fn turn_stream_emits_narration_and_unknown_frames_keep_their_semantics() {
    let mut turn = TurnStream::new("turn-1", AgentMode::Do);
    turn.turn_started().expect("turn started");
    let msg = turn.narration("Checking the external tool", None).expect("open turn");
    match &msg {
        ServerMessage::Narration { task_id, call_id, text } => {
            assert_eq!(task_id.as_deref(), Some("turn-1"));
            assert_eq!(call_id.as_deref(), None);
            assert_eq!(text, "Checking the external tool");
        }
        other => panic!("expected narration, got {other:?}"),
    }
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.starts_with(r#"{"type":"narration","#), "type tag first: {json}");

    // Unknown server tags are still refused (closed server vocabulary).
    assert!(serde_json::from_str::<ServerMessage>(r#"{"type":"future_frame"}"#).is_err());
    // Unknown client tags still parse as Unknown so the session survives.
    let cmd: ClientMessage = serde_json::from_str(r#"{"type":"future_command"}"#).expect("unknown client tag is data");
    assert_eq!(cmd, ClientMessage::Unknown);
}
