//! Turn lifecycle, ordering, and plan state machine tests.

use close_app_server::{
    AgentMode, CompactLevel, Plan, PlanError, PlanItem, PlanStatus, ServerMessage, StreamError,
    ToolCallArgs, ToolOutcome, TurnEndReason, TurnStream,
};

fn seq_of(msg: &ServerMessage) -> u64 {
    match msg {
        ServerMessage::TurnStarted { seq, .. }
        | ServerMessage::MessageDelta { seq, .. }
        | ServerMessage::ToolCallStarted { seq, .. }
        | ServerMessage::ToolCallFinished { seq, .. }
        | ServerMessage::PlanUpdated { seq, .. }
        | ServerMessage::ContextCompacted { seq, .. }
        | ServerMessage::ApprovalRequest { seq, .. }
        | ServerMessage::Error { seq, .. }
        | ServerMessage::TurnFinished { seq, .. } => *seq,
        ServerMessage::HelloAck { .. }
        | ServerMessage::CommandAck { .. }
        | ServerMessage::Pong { .. }
        | ServerMessage::SessionCreated { .. }
        | ServerMessage::SessionList { .. }
        | ServerMessage::Narration { .. } => {
            panic!("not a turn event")
        }
    }
}

fn started(turn_id: &str) -> TurnStream {
    let mut turn = TurnStream::new(turn_id, AgentMode::Do);
    turn.turn_started().expect("turn starts");
    turn
}

fn two_step_plan() -> Plan {
    Plan::new(vec![
        PlanItem::new("1", "read the module"),
        PlanItem::new("2", "write the protocol"),
    ])
    .expect("valid plan")
}

#[test]
fn events_of_one_turn_are_strictly_ordered() {
    let mut turn = TurnStream::new("t-1", AgentMode::Do);
    let mut plan = two_step_plan();
    plan.transition("1", PlanStatus::InProgress).expect("start");

    let emitted = vec![
        turn.turn_started().expect("started"),
        turn.delta("first").expect("delta"),
        turn.delta("second").expect("delta"),
        turn.tool_started("c-1", "read_file", ToolCallArgs::summarize("{}"))
            .expect("tool start"),
        turn.tool_finished("c-1", ToolOutcome::succeeded(4))
            .expect("tool finish"),
        turn.plan_updated(&plan).expect("plan"),
        turn.context_compacted(1000, 400, CompactLevel::AttachmentFree)
            .expect("compact"),
        turn.error("tool_failed", "retry", true).expect("error"),
        turn.finish(TurnEndReason::Completed).expect("finish"),
    ];

    let seqs: Vec<u64> = emitted.iter().map(seq_of).collect();
    assert_eq!(seqs, (1..=9).collect::<Vec<u64>>());
    assert!(emitted.iter().all(|msg| msg.turn_id() == Some("t-1")));
    assert!(emitted[8].is_terminal());
}

#[test]
fn a_delta_before_turn_started_is_refused() {
    let mut turn = TurnStream::new("t-1", AgentMode::Do);
    assert_eq!(
        turn.delta("hello").expect_err("no start"),
        StreamError::NotStarted
    );
    assert!(!turn.is_started());
    assert_eq!(turn.next_seq(), 1, "a refused event consumes no sequence");
}

#[test]
fn turn_started_twice_is_refused() {
    let mut turn = started("t-1");
    assert_eq!(
        turn.turn_started().expect_err("already started"),
        StreamError::AlreadyStarted
    );
}

#[test]
fn no_delta_is_emitted_after_cancel() {
    let mut turn = started("t-1");
    turn.delta("before cancel").expect("open");
    let last = turn.finish(TurnEndReason::Cancelled).expect("cancel");
    assert_eq!(
        last,
        ServerMessage::TurnFinished {
            turn_id: "t-1".to_string(),
            seq: 3,
            reason: TurnEndReason::Cancelled,
            detail: None,
        }
    );
    assert!(turn.is_finished());
    assert_eq!(
        turn.delta("after cancel").expect_err("closed"),
        StreamError::Finished
    );
}

#[test]
fn a_finished_turn_refuses_every_event() {
    let mut turn = started("t-1");
    turn.finish(TurnEndReason::Completed).expect("finish");
    assert_eq!(
        turn.turn_started().expect_err("closed"),
        StreamError::Finished
    );
    assert_eq!(
        turn.finish(TurnEndReason::Error).expect_err("closed"),
        StreamError::Finished
    );
    assert_eq!(
        turn.error("late", "too late", false).expect_err("closed"),
        StreamError::Finished
    );
    assert_eq!(
        turn.plan_updated(&two_step_plan()).expect_err("closed"),
        StreamError::Finished
    );
}

#[test]
fn a_turn_error_is_scoped_and_recoverable() {
    let mut turn = started("t-1");
    let event = turn
        .error("model_rate_limited", "wait and retry", true)
        .expect("error");
    assert!(!event.is_terminal(), "an error does not close the turn");
    match &event {
        ServerMessage::Error {
            turn_id,
            seq,
            retryable,
            code,
            ..
        } => {
            assert_eq!(turn_id.as_deref(), Some("t-1"));
            assert_eq!(*seq, 2);
            assert!(retryable);
            assert_eq!(code, "model_rate_limited");
        }
        other => panic!("expected an error, got {other:?}"),
    }
    turn.delta("recovered").expect("the turn continues");
}

#[test]
fn retryable_distinguishes_transient_from_fatal_across_the_wire() {
    let transient = ServerMessage::Error {
        request_id: None,
        turn_id: Some("t-1".to_string()),
        seq: 2,
        code: "model_rate_limited".to_string(),
        message: "slow down".to_string(),
        retryable: true,
        hint: None,
    };
    let fatal = ServerMessage::Error {
        request_id: None,
        turn_id: Some("t-1".to_string()),
        seq: 3,
        code: "invalid_api_key".to_string(),
        message: "the key was rejected".to_string(),
        retryable: false,
        hint: None,
    };
    let decode = |msg: &ServerMessage| -> ServerMessage {
        let json = serde_json::to_string(msg).expect("serialize");
        serde_json::from_str(&json).expect("deserialize")
    };
    assert!(matches!(
        decode(&transient),
        ServerMessage::Error {
            retryable: true,
            ..
        }
    ));
    assert!(matches!(
        decode(&fatal),
        ServerMessage::Error {
            retryable: false,
            ..
        }
    ));
}

#[test]
fn tool_events_pair_up_and_carry_the_outcome() {
    let mut turn = started("t-1");
    let started_event = turn
        .tool_started(
            "c-1",
            "run_shell",
            ToolCallArgs::summarize("{\"cmd\":\"ls\"}"),
        )
        .expect("tool start");
    let finished_event = turn
        .tool_finished("c-1", ToolOutcome::failed(2, 35))
        .expect("tool finish");
    assert_eq!(seq_of(&started_event), 2);
    assert_eq!(seq_of(&finished_event), 3);
    match finished_event {
        ServerMessage::ToolCallFinished {
            call_id,
            ok,
            duration_ms,
            exit_code,
            ..
        } => {
            assert_eq!(call_id, "c-1");
            assert!(!ok);
            assert_eq!(duration_ms, 35);
            assert_eq!(exit_code, Some(2));
        }
        other => panic!("expected tool_call_finished, got {other:?}"),
    }
}

#[test]
fn tool_args_preview_cuts_on_a_character_boundary() {
    let raw = "\u{4f60}\u{597d}\u{4e16}\u{754c}\u{518d}\u{89c1}";
    let cut = ToolCallArgs::summarize_with(raw, 2);
    assert_eq!(cut.preview, "\u{4f60}\u{597d}");
    assert!(cut.truncated);
    assert_eq!(cut.bytes, raw.len());
    let whole = ToolCallArgs::summarize_with(raw, 20);
    assert_eq!(whole.preview, raw);
    assert!(!whole.truncated);
}

#[test]
fn plan_updated_carries_a_full_snapshot() {
    let mut plan = two_step_plan();
    plan.transition("1", PlanStatus::InProgress).expect("start");
    let mut turn = started("t-1");
    match turn.plan_updated(&plan).expect("plan event") {
        ServerMessage::PlanUpdated { items, seq, .. } => {
            assert_eq!(seq, 2);
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].status, PlanStatus::InProgress);
            assert_eq!(items[1].status, PlanStatus::Pending);
        }
        other => panic!("expected plan_updated, got {other:?}"),
    }
}

#[test]
fn plan_walks_from_pending_to_completed() {
    let mut plan = two_step_plan();
    assert_eq!(plan.active().map(|item| item.id.as_str()), None);
    plan.transition("1", PlanStatus::InProgress).expect("start");
    assert_eq!(plan.active().map(|item| item.id.as_str()), Some("1"));
    plan.transition("1", PlanStatus::Completed)
        .expect("complete");
    assert_eq!(plan.active(), None);
    assert!(!plan.is_complete(), "the second step is still pending");
    plan.transition("2", PlanStatus::InProgress)
        .expect("start 2");
    plan.transition("2", PlanStatus::Completed)
        .expect("complete 2");
    assert!(plan.is_complete());
}

#[test]
fn a_completed_step_cannot_reopen() {
    let mut plan = two_step_plan();
    plan.transition("1", PlanStatus::InProgress).expect("start");
    plan.transition("1", PlanStatus::Completed)
        .expect("complete");
    assert_eq!(
        plan.transition("1", PlanStatus::InProgress)
            .expect_err("completed is terminal"),
        PlanError::IllegalTransition {
            id: "1".to_string(),
            from: PlanStatus::Completed,
            to: PlanStatus::InProgress,
        }
    );
    assert_eq!(plan.items()[0].status, PlanStatus::Completed);
}

#[test]
fn only_one_step_runs_at_a_time() {
    let mut plan = two_step_plan();
    plan.transition("1", PlanStatus::InProgress)
        .expect("start 1");
    assert!(matches!(
        plan.transition("2", PlanStatus::InProgress)
            .expect_err("second active"),
        PlanError::AlreadyActive { .. }
    ));
    assert_eq!(
        plan.active().map(|item| item.id.as_str()),
        Some("1"),
        "a refused transition changes nothing"
    );
    plan.transition("1", PlanStatus::Blocked).expect("block");
    plan.transition("2", PlanStatus::InProgress)
        .expect("the active slot is free again");
}

#[test]
fn a_plan_with_two_active_steps_is_rejected() {
    let mut first = PlanItem::new("1", "a");
    first.status = PlanStatus::InProgress;
    let mut second = PlanItem::new("2", "b");
    second.status = PlanStatus::InProgress;
    assert!(matches!(
        Plan::new(vec![first, second]).expect_err("two active steps"),
        PlanError::AlreadyActive { .. }
    ));
}

#[test]
fn duplicate_plan_ids_are_rejected() {
    assert_eq!(
        Plan::new(vec![PlanItem::new("x", "a"), PlanItem::new("x", "b")])
            .expect_err("duplicate id"),
        PlanError::DuplicateId {
            id: "x".to_string()
        }
    );
}

#[test]
fn transitioning_to_the_current_state_is_a_no_op() {
    let mut plan = two_step_plan();
    plan.transition("1", PlanStatus::Pending).expect("no-op");
    assert_eq!(plan.items()[0].status, PlanStatus::Pending);
}

#[test]
fn an_unknown_plan_item_is_reported() {
    let mut plan = two_step_plan();
    assert_eq!(
        plan.transition("missing", PlanStatus::InProgress)
            .expect_err("unknown id"),
        PlanError::UnknownItem {
            id: "missing".to_string()
        }
    );
}
