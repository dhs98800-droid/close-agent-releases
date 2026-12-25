//! Round-trip tests for every message kind: serialize, deserialize, compare.
//!
//! These are the stability gate for the wire format. Renaming a tag, making a
//! field required, or dropping a field from serialization all fail here rather
//! than at a client months later.

use std::fmt::Debug;

use close_app_server::{
    AgentMode, ApprovalDecision, ClientMessage, CompactLevel, Decision, PlanItem, PlanStatus,
    ProtocolVersion, ServerMessage, ToolCallArgs, TurnEndReason, PROTOCOL_VERSION,
};
use serde::{de::DeserializeOwned, Serialize};

fn round_trip<T>(value: &T) -> T
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let json = serde_json::to_string(value).expect("serialize");
    serde_json::from_str(&json).expect("deserialize")
}

fn assert_round_trip<T>(value: T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let back = round_trip(&value);
    assert_eq!(back, value);
}

fn args() -> ToolCallArgs {
    ToolCallArgs::summarize("{\"path\":\"/tmp/x\"}")
}

fn plan_items() -> Vec<PlanItem> {
    vec![
        PlanItem {
            id: "1".to_string(),
            title: "read the module".to_string(),
            status: PlanStatus::Completed,
        },
        PlanItem {
            id: "2".to_string(),
            title: "add the protocol".to_string(),
            status: PlanStatus::InProgress,
        },
    ]
}

fn server_samples() -> Vec<ServerMessage> {
    vec![
        ServerMessage::HelloAck {
            request_id: Some("h-1".to_string()),
            protocol_version: PROTOCOL_VERSION,
            server_version: "2.1.0".to_string(),
            capabilities: close_app_server::capabilities(),
        },
        ServerMessage::TurnStarted {
            request_id: Some("r-1".to_string()),
            turn_id: "t-1".to_string(),
            seq: 1,
            mode: AgentMode::Plan,
        },
        ServerMessage::MessageDelta {
            turn_id: "t-1".to_string(),
            seq: 2,
            text: "hello".to_string(),
        },
        ServerMessage::ToolCallStarted {
            turn_id: "t-1".to_string(),
            seq: 3,
            call_id: "c-1".to_string(),
            name: "read_file".to_string(),
            args: args(),
        },
        ServerMessage::ToolCallFinished {
            turn_id: "t-1".to_string(),
            seq: 4,
            call_id: "c-1".to_string(),
            ok: false,
            duration_ms: 12,
            exit_code: Some(2),
            result: Some("Error: read_file: path not found".to_string()),
        },
        ServerMessage::PlanUpdated {
            turn_id: "t-1".to_string(),
            seq: 5,
            items: plan_items(),
        },
        ServerMessage::ContextCompacted {
            turn_id: "t-1".to_string(),
            seq: 6,
            tokens_before: 120_000,
            tokens_after: 40_000,
            level: CompactLevel::MiddleDeletion,
        },
        ServerMessage::Error {
            request_id: Some("r-2".to_string()),
            turn_id: Some("t-1".to_string()),
            seq: 7,
            code: "tool_failed".to_string(),
            message: "the shell exited with 2".to_string(),
            retryable: true,
            hint: Some("check the command".to_string()),
        },
        ServerMessage::TurnFinished {
            turn_id: "t-1".to_string(),
            seq: 8,
            reason: TurnEndReason::Cancelled,
            detail: Some("approval_timeout".to_string()),
        },
        ServerMessage::CommandAck {
            request_id: Some("r-3".to_string()),
            command: "set_mode".to_string(),
            turn_id: None,
            duplicate: false,
        },
        ServerMessage::ApprovalRequest {
            turn_id: "t-2".to_string(),
            seq: 1,
            id: "a-1".to_string(),
            tool: "run_shell".to_string(),
            args_digest: "fnv1a64:0000000000000000".to_string(),
            expires_at: 1_700_000_000_000,
        },
    ]
}

#[test]
fn hello_round_trips() {
    assert_round_trip(ClientMessage::Hello {
        id: Some("h-1".to_string()),
        protocol_version: ProtocolVersion::new(1, 4),
        client_name: Some("close-gui".to_string()),
    });
}

#[test]
fn start_turn_round_trips() {
    assert_round_trip(ClientMessage::StartTurn {
        id: None,
        turn_id: "t-9".to_string(),
        prompt: "refactor the transport".to_string(),
        mode: AgentMode::Do,
    });
}

#[test]
fn cancel_turn_round_trips() {
    assert_round_trip(ClientMessage::CancelTurn {
        id: None,
        turn_id: "t-9".to_string(),
        reason: Some("user pressed stop".to_string()),
    });
}

#[test]
fn approve_tool_round_trips() {
    assert_round_trip(ClientMessage::ApproveTool {
        id: None,
        call_id: "c-9".to_string(),
        decision: Decision::Deny,
    });
}

#[test]
fn set_mode_round_trips() {
    assert_round_trip(ClientMessage::SetMode {
        id: None,
        mode: AgentMode::Plan,
    });
}

#[test]
fn shutdown_round_trips() {
    assert_round_trip(ClientMessage::Shutdown { id: None });
}

#[test]
fn hello_ack_round_trips() {
    assert_round_trip(server_samples().remove(0));
}

#[test]
fn turn_started_round_trips() {
    assert_round_trip(server_samples().remove(1));
}

#[test]
fn message_delta_round_trips() {
    assert_round_trip(server_samples().remove(2));
}

#[test]
fn tool_call_started_round_trips() {
    assert_round_trip(server_samples().remove(3));
}

#[test]
fn tool_call_finished_round_trips() {
    assert_round_trip(server_samples().remove(4));
}

#[test]
fn plan_updated_round_trips() {
    assert_round_trip(server_samples().remove(5));
}

#[test]
fn context_compacted_round_trips() {
    assert_round_trip(server_samples().remove(6));
}

#[test]
fn error_round_trips() {
    assert_round_trip(server_samples().remove(7));
}

#[test]
fn turn_finished_round_trips() {
    assert_round_trip(server_samples().remove(8));
}

#[test]
fn command_ack_round_trips() {
    assert_round_trip(server_samples().remove(9));
}

#[test]
fn approval_request_round_trips() {
    assert_round_trip(server_samples().remove(10));
}

#[test]
fn absent_optional_fields_round_trip_as_none() {
    // A peer talking an older minor omits these entirely; the parse must still
    // produce the same value a newer peer would produce by sending null.
    assert_round_trip(ServerMessage::Error {
        request_id: None,
        turn_id: None,
        seq: 0,
        code: "incompatible_protocol_version".to_string(),
        message: "client speaks 2.0, server speaks 1.0".to_string(),
        retryable: false,
        hint: None,
    });
    assert_round_trip(ServerMessage::ToolCallFinished {
        turn_id: "t-1".to_string(),
        seq: 9,
        call_id: "c-1".to_string(),
        ok: true,
        duration_ms: 0,
        exit_code: None,
        result: None,
    });
}

#[test]
fn server_tags_are_the_documented_snake_case_set() {
    let mut seen: Vec<String> = server_samples()
        .iter()
        .map(|msg| {
            let value = serde_json::to_value(msg).expect("value");
            value["type"].as_str().expect("type tag").to_string()
        })
        .collect();
    seen.sort();
    let mut expected: Vec<String> = [
        "hello_ack",
        "turn_started",
        "message_delta",
        "tool_call_started",
        "tool_call_finished",
        "plan_updated",
        "context_compacted",
        "command_ack",
        "approval_request",
        "error",
        "turn_finished",
    ]
    .iter()
    .map(|tag| tag.to_string())
    .collect();
    expected.sort();
    assert_eq!(seen, expected);
}

#[test]
fn client_tags_are_the_documented_snake_case_set() {
    let samples = [
        ClientMessage::Hello {
            id: None,
            protocol_version: PROTOCOL_VERSION,
            client_name: None,
        },
        ClientMessage::StartTurn {
            id: None,
            turn_id: "t".to_string(),
            prompt: "p".to_string(),
            mode: AgentMode::Do,
        },
        ClientMessage::CancelTurn {
            id: None,
            turn_id: "t".to_string(),
            reason: None,
        },
        ClientMessage::ApproveTool {
            id: None,
            call_id: "c".to_string(),
            decision: Decision::Approve,
        },
        ClientMessage::SetMode {
            id: None,
            mode: AgentMode::Do,
        },
        ClientMessage::Resume {
            id: Some("r-9".to_string()),
            session: Some("s-1".to_string()),
            turn_id: "t".to_string(),
            from_seq: 3,
        },
        ClientMessage::ApprovalResponse {
            id: "a-1".to_string(),
            decision: ApprovalDecision::AllowOnce,
        },
        ClientMessage::Shutdown { id: None },
    ];
    let mut seen: Vec<String> = samples
        .iter()
        .map(|msg| {
            let value = serde_json::to_value(msg).expect("value");
            value["type"].as_str().expect("type tag").to_string()
        })
        .collect();
    seen.sort();
    let mut expected: Vec<String> = [
        "hello",
        "start_turn",
        "cancel_turn",
        "approve_tool",
        "approval_response",
        "set_mode",
        "resume",
        "shutdown",
    ]
    .iter()
    .map(|tag| tag.to_string())
    .collect();
    expected.sort();
    assert_eq!(seen, expected);
}

#[test]
fn unknown_server_tag_is_rejected() {
    let err = serde_json::from_str::<ServerMessage>("{\"type\":\"not_a_thing\"}")
        .expect_err("unknown tag must not be ignored");
    assert!(
        err.to_string().contains("not_a_thing"),
        "error should name the tag: {err}"
    );
}

#[test]
fn unknown_client_tag_parses_as_unknown_so_the_session_survives() {
    // A 1.1 server answers unknown_command instead of killing the connection;
    // malformed JSON is still a transport error (see transport tests).
    let message: ClientMessage = serde_json::from_str("{\"type\":\"restart\"}")
        .expect("an unknown tag is data, not a parser failure");
    assert_eq!(message, ClientMessage::Unknown);
}
