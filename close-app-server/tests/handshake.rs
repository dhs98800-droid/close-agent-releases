//! Handshake tests: version negotiation and the error a peer actually reads.

use close_app_server::{
    negotiate, ClientMessage, HandshakeError, ProtocolVersion, ServerMessage, PROTOCOL_VERSION,
};

fn ack(message: ServerMessage) -> (ProtocolVersion, String) {
    match message {
        ServerMessage::HelloAck {
            protocol_version,
            server_version,
            ..
        } => (protocol_version, server_version),
        other => panic!("expected hello_ack, got {other:?}"),
    }
}

#[test]
fn same_version_is_accepted() {
    let (negotiated, server_version) = ack(negotiate(PROTOCOL_VERSION).expect("same version"));
    assert_eq!(negotiated, PROTOCOL_VERSION);
    assert!(!server_version.is_empty());
}

#[test]
fn older_minor_negotiates_down_to_the_client() {
    let older = ProtocolVersion::new(PROTOCOL_VERSION.major, 0);
    let (negotiated, _) = ack(negotiate(older).expect("minor mismatch is compatible"));
    assert_eq!(negotiated, older);
}

#[test]
fn newer_minor_negotiates_down_to_the_server() {
    let newer = ProtocolVersion::new(PROTOCOL_VERSION.major, PROTOCOL_VERSION.minor + 1);
    let (negotiated, _) = ack(negotiate(newer).expect("minor mismatch is compatible"));
    assert_eq!(negotiated, PROTOCOL_VERSION);
}

#[test]
fn major_mismatch_is_refused_with_a_readable_message() {
    let future = ProtocolVersion::new(PROTOCOL_VERSION.major + 1, 0);
    let err = negotiate(future).expect_err("major mismatch must be refused");
    let text = err.to_string();
    assert!(
        text.contains(&future.to_string()),
        "message should name the client version: {text}"
    );
    assert!(
        text.contains(&PROTOCOL_VERSION.to_string()),
        "message should name the server version: {text}"
    );
    assert!(
        text.contains("major versions must match"),
        "message should say what to fix: {text}"
    );
}

#[test]
fn mismatch_error_becomes_a_non_retryable_protocol_error() {
    let err = negotiate(ProtocolVersion::new(PROTOCOL_VERSION.major + 1, 0))
        .expect_err("major mismatch must be refused");
    assert_eq!(err.code(), "incompatible_protocol_version");
    assert!(!err.retryable());
    match err.into_message() {
        ServerMessage::Error {
            request_id,
            turn_id,
            seq,
            code,
            message,
            retryable,
            hint,
        } => {
            assert_eq!(request_id, None);
            assert_eq!(turn_id, None, "handshake errors are not turn-scoped");
            assert_eq!(seq, 0, "seq 0 is reserved for protocol-level messages");
            assert_eq!(code, "incompatible_protocol_version");
            assert!(!retryable);
            assert!(message.contains("major versions must match"));
            assert!(hint.is_some(), "every protocol error points at the fix");
        }
        other => panic!("expected an error message, got {other:?}"),
    }
}

#[test]
fn handshake_error_carries_both_versions() {
    let client = ProtocolVersion::new(PROTOCOL_VERSION.major + 2, 1);
    let err = negotiate(client).expect_err("major mismatch must be refused");
    assert_eq!(
        err,
        HandshakeError::MajorMismatch {
            client,
            server: PROTOCOL_VERSION,
        }
    );
}

#[test]
fn hello_with_a_malformed_version_fails_to_parse() {
    let wire = "{\"type\":\"hello\",\"protocol_version\":\"v1\"}";
    let err = serde_json::from_str::<ClientMessage>(wire).expect_err("garbage version");
    let text = err.to_string();
    assert!(
        text.contains("major.minor"),
        "parser error should explain the shape: {text}"
    );
}

#[test]
fn hello_wire_form_is_a_version_string() {
    let hello = ClientMessage::Hello {
        id: Some("h-1".to_string()),
        protocol_version: PROTOCOL_VERSION,
        client_name: None,
    };
    let value = serde_json::to_value(&hello).expect("value");
    assert_eq!(value["type"], "hello");
    assert_eq!(value["protocol_version"], PROTOCOL_VERSION.to_string());
}
