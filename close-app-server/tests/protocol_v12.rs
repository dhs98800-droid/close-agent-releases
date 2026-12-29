//! v1.2 protocol additions for the close serve daemon: auth, ping, sessions,
//! queued turns and their server responses. Referenced by docs/v3/PROTOCOL.md.

use close_app_server::{
    negotiate, AgentMode, ApprovalDecision, ClientMessage, ProtocolVersion, ServerMessage,
    SessionSummary, PROTOCOL_VERSION,
};

#[test]
fn v12_client_and_server_messages_round_trip() {
    let client_cases = vec![
        ClientMessage::Authenticate { id: Some("a1".into()), token: "tok".into() },
        ClientMessage::Ping { id: Some("p1".into()) },
        ClientMessage::CreateSession {
            id: Some("c1".into()),
            session_id: "s1".into(),
            title: Some("Title".into()),
            cwd: Some("/tmp".into()),
        },
        ClientMessage::SubmitTurn {
            id: Some("t1".into()),
            session_id: "s1".into(),
            turn_id: "turn-1".into(),
            prompt: "hello".into(),
            mode: AgentMode::Plan,
        },
        ClientMessage::ListSessions { id: Some("l1".into()), include_archived: true },
    ];
    for msg in &client_cases {
        let json = serde_json::to_string(msg).expect("serialize client");
        assert_eq!(json, serde_json::to_string(msg).unwrap());
        let back: ClientMessage = serde_json::from_str(&json).expect("deserialize client");
        assert_eq!(&back, msg);
        assert!(back.request_id().is_some());
        assert!(ClientMessage::TAGS.contains(&msg.tag()));
        assert!(back.validate().is_ok(), "valid command rejected: {back:?}");
    }
    // Request ids propagate for every new variant.
    let with_ids: Vec<ClientMessage> = vec![
        ClientMessage::Authenticate { id: Some("x".into()), token: "t".into() },
        ClientMessage::Ping { id: Some("x".into()) },
        ClientMessage::CreateSession { id: Some("x".into()), session_id: "s".into(), title: None, cwd: None },
        ClientMessage::SubmitTurn { id: Some("x".into()), session_id: "s".into(), turn_id: "t".into(), prompt: "p".into(), mode: AgentMode::Do },
        ClientMessage::ListSessions { id: Some("x".into()), include_archived: false },
    ];
    for msg in with_ids {
        assert_eq!(msg.request_id(), Some("x"));
    }
    // Validation failures use the existing stable error tags.
    assert!(ClientMessage::CreateSession { id: None, session_id: " ".into(), title: None, cwd: None }.validate().is_err());
    assert!(ClientMessage::SubmitTurn { id: None, session_id: "s".into(), turn_id: "t".into(), prompt: " ".into(), mode: AgentMode::Do }.validate().is_err());
    assert!(ClientMessage::Authenticate { id: None, token: "".into() }.validate().is_err());

    let server_cases = vec![
        ServerMessage::Pong {
            request_id: Some("p1".into()),
            status: "ok".into(),
            version: "3.1.1".into(),
            protocol_version: PROTOCOL_VERSION,
            uptime_ms: 42,
            sessions: 2,
            queue_depth: 1,
        },
        ServerMessage::SessionCreated {
            request_id: Some("c1".into()),
            session_id: "s1".into(),
            title: "Title".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        },
        ServerMessage::SessionList {
            request_id: Some("l1".into()),
            sessions: vec![SessionSummary {
                session_id: "s1".into(),
                title: "Title".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:01Z".into(),
                cwd: Some("/tmp".into()),
                running: true,
                queued: 3,
            }],
        },
    ];
    for msg in &server_cases {
        let json = serde_json::to_string(msg).expect("serialize server");
        let back: ServerMessage = serde_json::from_str(&json).expect("deserialize server");
        assert_eq!(&back, msg);
        assert!(ServerMessage::TAGS.contains(&msg.tag_for_test()));
        assert_eq!(back.turn_id(), None);
        assert_eq!(back.seq(), None);
        assert!(!back.is_terminal());
        let mut with_id = back.clone();
        with_id.set_request_id(Some("rid".into()));
        assert!(serde_json::to_string(&with_id).unwrap().contains("\"rid\""));
    }
    // Tags list stays consistent with the variant set (documentation gate also
    // enforces this against docs/v3/PROTOCOL.md).
    assert_eq!(ClientMessage::TAGS.len(), 13);
    // v5.0.0: one new server event, `narration` (documented in docs/v3/PROTOCOL.md).
    assert_eq!(ServerMessage::TAGS.len(), 15);
    assert_eq!(ApprovalDecision::AllowOnce.label(), "allow_once");
}

trait TagForTest {
    fn tag_for_test(&self) -> &'static str;
}

impl TagForTest for ServerMessage {
    fn tag_for_test(&self) -> &'static str {
        match self {
            ServerMessage::Pong { .. } => "pong",
            ServerMessage::SessionCreated { .. } => "session_created",
            ServerMessage::SessionList { .. } => "session_list",
            _ => "other",
        }
    }
}

#[test]
fn v12_negotiates_down_and_advertises_serve_capability() {
    assert_eq!(PROTOCOL_VERSION, ProtocolVersion::new(1, 2));
    let ack = negotiate(ProtocolVersion::new(1, 1)).expect("1.1 speaks minor-compatible");
    match ack {
        ServerMessage::HelloAck { protocol_version, capabilities, .. } => {
            assert_eq!(protocol_version, ProtocolVersion::new(1, 1));
            assert!(capabilities.iter().any(|c| c == "serve"), "{capabilities:?}");
        }
        other => panic!("expected hello_ack, got {other:?}"),
    }
    let ack = negotiate(ProtocolVersion::new(1, 2)).unwrap();
    match ack {
        ServerMessage::HelloAck { protocol_version, .. } => assert_eq!(protocol_version, ProtocolVersion::new(1, 2)),
        other => panic!("expected hello_ack, got {other:?}"),
    }
    assert!(negotiate(ProtocolVersion::new(2, 0)).is_err());
}
