use super::*;
use crate::provider::{ChatMessage, ModelToolCall};
use crate::token_meter::GridImagePricing;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

fn header(provider: &str, model: &str) -> RequestEnvelope {
    RequestEnvelope::new(provider, model)
}

fn long(prefix: &str, chars: usize) -> String {
    let mut s = String::from(prefix);
    while s.chars().count() < chars {
        s.push('x');
    }
    s
}

fn assistant_with_call(id: &str, name: &str) -> ChatMessage {
    ChatMessage::assistant_with_tools(
        "calling tool",
        vec![ModelToolCall {
            id: id.into(),
            name: name.into(),
            arguments: json!({"path": "/tmp/a"}),
            signature: None,
        }],
    )
}

fn tool_msg(id: &str, content: String) -> ChatMessage {
    ChatMessage::tool(id, "read_file", content)
}

fn idle_session_with_header(header: &RequestEnvelope) -> CompactionSession {
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS PROMPT"));
    s.append_request_header(header.clone());
    s.append_user(ChatMessage::user(long("first question ", 1600)), vec![]);
    s.append_assistant(
        1,
        1,
        ChatMessage::assistant(long("first answer ", 1600)),
        None,
    );
    s
}

fn open_turn_session(header: &RequestEnvelope) -> CompactionSession {
    let mut s = idle_session_with_header(header);
    s.start_turn(1);
    s
}

#[test]
fn config_defaults_and_json_validation_match_reference_rules() {
    let d = parse_compaction_config_json(&Value::Null).unwrap();
    assert_eq!(d.threshold_ratio, 0.8);
    assert_eq!(d.headroom_tokens, 65_536);
    assert_eq!(d.retention, ResolvedRetention::Ratio(0.16));
    assert_eq!(d.fields.max_tokens, 65_536);
    assert_eq!(d.fields.compaction_retries, 1);
    assert_eq!(d.fields.max_overflow_retries, 1);
    assert!(d.auto);

    assert!(matches!(
        parse_compaction_config_json(&json!({"bogus": 1})),
        Err(CompactionConfigError::UnknownKey(_))
    ));
    assert!(parse_compaction_config_json(&json!({"thresholdRatio": 0.0})).is_err());
    assert!(parse_compaction_config_json(&json!({"thresholdRatio": 1.5})).is_err());
    assert!(
        parse_compaction_config_json(&json!({"retainRatio": 0.2, "retainTokens": 10})).is_err()
    );
    assert!(parse_compaction_config_json(&json!({"retainRatio": 0.9})).is_err());
    assert!(parse_compaction_config_json(&json!({"maxTokens": 0})).is_err());
    assert!(parse_compaction_config_json(&json!({"summarizationProvider": "p"})).is_err());
    assert!(parse_compaction_config_json(
        &json!({"summarizationProvider": "p", "summarizationModel": "m"})
    )
    .is_ok());
    assert!(parse_compaction_config_json(&json!({"auto": "yes"})).is_err());
    let dup = json!({
        "headroomTokens": 0,
        "modelPolicies": [
            {"provider": "p", "model": "m", "thresholdRatio": 0.5},
            {"provider": "p", "model": "m", "thresholdRatio": 0.6}
        ]
    });
    assert!(matches!(
        parse_compaction_config_json(&dup),
        Err(CompactionConfigError::DuplicatePolicy { .. })
    ));
    let ok = parse_compaction_config_json(&json!({
        "headroomTokens": 1024,
        "retainTokens": 512,
        "modelPolicies": [
            {"provider": "p", "model": "m", "thresholdRatio": 0.5, "maxOverflowRetries": 3}
        ]
    }))
    .unwrap();
    assert_eq!(ok.retention, ResolvedRetention::Tokens(512));
    assert_eq!(ok.model_policies.len(), 1);
    let target = resolve_target_policy(&ok, &RouteTarget::new("p", "m"));
    assert_eq!(target.threshold_ratio, 0.5);
    assert_eq!(target.retention, ResolvedRetention::Tokens(512));
    assert_eq!(target.fields.max_overflow_retries, 3);
    assert_eq!(target.fields.max_tokens, 1024);
    let fallback = resolve_target_policy(&ok, &RouteTarget::new("p", "other"));
    assert_eq!(fallback.threshold_ratio, 0.8);
}

#[test]
fn compact_spec_scales_threshold_and_retention_conservatively() {
    let cfg = parse_compaction_config_json(&json!({
        "thresholdRatio": 0.8,
        "headroomTokens": 65536,
        "retainRatio": 0.16
    }))
    .unwrap();
    let policy = resolve_target_policy(&cfg, &RouteTarget::new("p", "m"));
    let spec = resolve_compact_spec(&policy, 200_000, 20_000).unwrap();
    // message budget 180000; pressure budget 114464; threshold = min(160000, 114464)
    assert_eq!(spec.threshold_tokens, 114_464);
    assert_eq!(spec.retain_tokens, 28_800);
    assert_eq!(spec.max_tokens, 65_536);
    assert_eq!(spec.compaction_retries, 1);

    assert!(matches!(
        resolve_compact_spec(&policy, 0, 0),
        Err(CompactionConfigError::TargetPressure { .. })
    ));
    assert!(resolve_compact_spec(&policy, 50_000, 50_000).is_err());
    assert!(resolve_compact_spec(&policy, 70_000, 0).is_err());
    let huge_retain = ResolvedTargetPolicy {
        retention: ResolvedRetention::Tokens(120_000),
        ..policy.clone()
    };
    assert!(resolve_compact_spec(&huge_retain, 200_000, 20_000).is_err());
}

#[test]
fn prune_config_and_budget_validation() {
    let d = resolve_prune_config_json(&Value::Null).unwrap();
    assert_eq!(
        d,
        PruneConfig {
            threshold_chars: 8192,
            head_chars: 4096,
            tail_chars: 1024
        }
    );
    assert!(matches!(
        resolve_prune_config_json(&json!({"unknown": 1})),
        Err(CompactionError::PruneConfig(_))
    ));
    assert!(resolve_prune_config(100, 60, 60).is_err());
    assert!(resolve_prune_config(0, 0, 0).is_err());
    assert!(resolve_prune_config_json(&json!({"headChars": -1})).is_err());
    assert_eq!(
        resolve_prune_config(8192, 4096, 1024).unwrap(),
        PruneConfig::default()
    );
}

#[test]
fn tool_result_pruner_cuts_middle_by_unicode_code_points() {
    let cfg = PruneConfig::default();
    assert_eq!(prune_text("short", &cfg).unwrap(), None);
    let big: String = "a".repeat(10_000);
    let pruned = prune_text(&big, &cfg).unwrap().unwrap();
    assert_eq!(
        code_point_length(&pruned),
        4096 + code_point_length(PRUNE_MARKER) + 1024
    );
    assert!(pruned.starts_with(&"a".repeat(4096)));
    assert!(pruned.ends_with(&"a".repeat(1024)));
    assert!(pruned.contains(PRUNE_MARKER));

    // Unicode code points, not bytes or UTF-16: a 3-byte CJK char is one point.
    let cjk: String = "\u{6c49}".repeat(10_000);
    let pruned_cjk = prune_text(&cjk, &cfg).unwrap().unwrap();
    assert_eq!(
        code_point_length(&pruned_cjk),
        4096 + code_point_length(PRUNE_MARKER) + 1024
    );
    let small = PruneConfig {
        threshold_chars: 200,
        head_chars: 50,
        tail_chars: 20,
    };
    let emoji: String = "🙂".repeat(300);
    let pruned_emoji = prune_text(&emoji, &small).unwrap().unwrap();
    assert_eq!(
        code_point_length(&pruned_emoji),
        50 + code_point_length(PRUNE_MARKER) + 20
    );

    // Rich blocks keep their order and only text shrinks; marker appears once.
    let blocks = vec![
        PruneBlock::Text("a".repeat(100)),
        PruneBlock::Rich("image-block".into()),
        PruneBlock::Text("b".repeat(100)),
    ];
    let small = PruneConfig {
        threshold_chars: 120,
        head_chars: 30,
        tail_chars: 30,
    };
    let out = prune_blocks(&blocks, &small).unwrap().unwrap();
    assert_eq!(
        out.iter()
            .filter(|b| matches!(b, PruneBlock::Rich(_)))
            .count(),
        1
    );
    let joined: String = out
        .iter()
        .filter_map(|b| match b {
            PruneBlock::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        joined
            .matches("[... tool result middle pruned ...]")
            .count(),
        1
    );
}

#[test]
fn prune_session_replaces_tool_results_with_shadow_price_and_shrinks_measurement() {
    let hdr = header("deepseek", "deepseek-chat");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user("inspect the log"), vec![]);
    let assistant_seq = s.append_assistant(1, 1, assistant_with_call("c1", "read_file"), None);
    let tool_seq = s.append_tool(tool_msg("c1", "q".repeat(9000)), vec![]);
    let engine = CompactionEngine::default_engine();
    let before = engine.measure_session(&s, None, None).unwrap();
    let result = engine.prune_tool_results(&mut s).unwrap();
    assert_eq!(result.pruned.len(), 1);
    let entry = &result.pruned[0];
    assert_eq!(entry.original_seq, tool_seq);
    assert_eq!(entry.call_id, "c1");
    assert_eq!(entry.chars_before, 9000);
    assert_eq!(
        entry.chars_after,
        4096 + code_point_length(PRUNE_MARKER) + 1024
    );
    assert!(result.chars_removed > 0);
    let after = engine.measure_session(&s, None, None).unwrap();
    assert!(after.surface_tokens < before.surface_tokens);
    // The prune metering event immediately precedes its replacement in the log.
    let log = s.log();
    let replacement_idx = log
        .iter()
        .position(|e| matches!(e, SessionLogEvent::Replacement { seq, .. } if *seq == entry.replacement_seq))
        .unwrap();
    assert!(matches!(
        log[replacement_idx - 1],
        SessionLogEvent::CompactionPrune { .. }
    ));
    // Surface keeps its position; only the tool text changed.
    assert_eq!(s.surface().len(), 4);
    assert_eq!(s.surface()[3].seq, entry.replacement_seq);
    assert_eq!(s.surface()[2].seq, assistant_seq);
    assert!(s.surface()[3].message.content.contains(PRUNE_MARKER));
    // Second pass is a no-op.
    let again = engine.prune_tool_results(&mut s).unwrap();
    assert!(again.pruned.is_empty());
}

#[test]
fn tool_pairing_boundaries_reject_splits_orphans_and_missing_seqs() {
    let mut s = CompactionSession::new();
    let sys = s.append_system(ChatMessage::system("SYS"));
    let user1 = s.append_user(ChatMessage::user("u1"), vec![]);
    let mut call_msg = assistant_with_call("c1", "read_file");
    call_msg.tool_calls.push(ModelToolCall {
        id: "c2".into(),
        name: "grep_files".into(),
        arguments: json!({}),
        signature: None,
    });
    let assistant = s.append_assistant(1, 1, call_msg, None);
    let tool1 = s.append_tool(tool_msg("c1", "out1".into()), vec![]);
    let tool2 = s.append_tool(tool_msg("c2", "out2".into()), vec![]);
    let user2 = s.append_user(ChatMessage::user("u2"), vec![]);

    assert!(tool_pairing_balanced_before(&s, user1).unwrap());
    assert!(tool_pairing_balanced_before(&s, assistant).unwrap());
    assert!(!tool_pairing_balanced_before(&s, tool1).unwrap());
    assert!(!tool_pairing_balanced_before(&s, tool2).unwrap());
    assert!(tool_pairing_balanced_before(&s, user2).unwrap());
    assert!(!tool_pairing_balanced_after(&s, assistant).unwrap());
    assert!(tool_pairing_balanced_after(&s, tool2).unwrap());
    assert!(tool_pairing_balanced_after(&s, user2).unwrap());
    assert_eq!(
        tool_pairing_balanced_before(&s, 999),
        Err(PairingError::MissingSeq(999))
    );
    let _ = sys;

    // An orphan tool result fails validation instead of silently compacting.
    let mut orphan = CompactionSession::new();
    orphan.append_system(ChatMessage::system("SYS"));
    let oseq = orphan.append_tool(tool_msg("nope", "x".into()), vec![]);
    assert!(matches!(
        tool_pairing_balanced_after(&orphan, oseq),
        Err(PairingError::OrphanResult { .. })
    ));
    // Range selection never splits the pair: retain 0 still excludes the open call.
    let engine = CompactionEngine::default_engine();
    let m = engine.measure_session(&s, None, None).unwrap();
    let (start, end) = select_compactable_range(&s, &m, 0).unwrap().unwrap();
    assert_eq!(start, user1);
    assert_eq!(end, tool2);
}

#[test]
fn compact_region_writes_start_summary_replacement_end_and_releases_lock() {
    let hdr = header("deepseek", "deepseek-chat");
    let mut s = CompactionSession::new();
    let sys = s.append_system(ChatMessage::system("SYS PROMPT"));
    s.append_request_header(hdr.clone());
    let u1 = s.append_user(ChatMessage::user(long("question ", 1600)), vec![]);
    s.start_turn(1);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let summarizer = DeterministicSummarizer;
    let call = CompactionCall::new(&summarizer, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let result = engine.compact_region(&mut s, u1, u1, &call).unwrap();
    assert_eq!(result.shadowed_seqs, vec![u1]);
    assert!(result.shadowed_token_count > 100);
    assert!(result.start_seq < result.summary_seq);
    assert!(result.summary_seq < result.end_seq);
    assert!(is_compact_checkpoint_text(&s.surface()[1].message.content));
    assert_eq!(
        extract_checkpoint_summary(&s.surface()[1].message.content),
        Some(result.summary.trim())
    );
    let node = &s.surface()[1];
    assert_eq!(node.kind, NodeKind::User);
    assert_eq!(
        node.checkpoint.as_ref().unwrap().compaction_id,
        result.compaction_id
    );
    assert_eq!(node.seq, result.end_seq - 1);
    // Lock brackets the whole operation: start -> summary -> replacement -> end.
    let kinds: Vec<&'static str> = s
        .log()
        .iter()
        .map(|e| match e {
            SessionLogEvent::CompactionStart { .. } => "start",
            SessionLogEvent::CompactionSummary { .. } => "summary",
            SessionLogEvent::Replacement { .. } => "replacement",
            SessionLogEvent::CompactionEnd { error, .. } => {
                if error.is_none() {
                    "end"
                } else {
                    "end-error"
                }
            }
            SessionLogEvent::Message { .. } => "message",
            SessionLogEvent::RequestHeader { .. } => "header",
            SessionLogEvent::TurnStart { .. } => "turn-start",
            _ => "other",
        })
        .collect();
    let tail = &kinds[kinds.len() - 4..];
    assert_eq!(tail, &["start", "summary", "replacement", "end"]);
    assert_eq!(s.surface()[0].seq, sys);
    assert!(!s.inspect_entry_state().lock_active());
    assert_eq!(s.surface_generation(), 1);
}

#[test]
fn compact_region_failure_closes_bracket_and_records_error() {
    let hdr = header("deepseek", "deepseek-chat");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    let u1 = s.append_user(ChatMessage::user(long("question ", 1600)), vec![]);
    s.start_turn(1);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let failing = FnSummarizer(|_input: &SummarizationInput, _c: &CancelToken| {
        Err(CompactionError::Summary("model down".into()))
    });
    let call = CompactionCall::new(&failing, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let err = engine.compact_region(&mut s, u1, u1, &call).unwrap_err();
    assert!(matches!(err, CompactionError::Summary(_)));
    let end = s.log().iter().rev().find_map(|e| match e {
        SessionLogEvent::CompactionEnd {
            error, lifecycle, ..
        } => Some((error.clone(), lifecycle.clone())),
        _ => None,
    });
    let (error, lifecycle) = end.expect("compaction end recorded");
    assert!(error.unwrap().contains("model down"));
    assert_eq!(lifecycle.turn, Some(1));
    assert!(!s.inspect_entry_state().lock_active());
    // A later attempt is allowed once the failed bracket closed.
    let ok = DeterministicSummarizer;
    let call2 = CompactionCall::new(&ok, &cancel, &tools).with_header(&hdr);
    assert!(engine.compact_region(&mut s, u1, u1, &call2).is_ok());
}

#[test]
fn summary_not_smaller_is_rejected_and_bracket_closed() {
    let hdr = header("p", "m");
    let mut s = idle_session_with_header(&hdr);
    s.start_turn(1);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let huge = FnSummarizer(|_i: &SummarizationInput, _c: &CancelToken| {
        Ok(SummaryResult::local("z".repeat(80_000), "p", "m"))
    });
    let call = CompactionCall::new(&huge, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let err = engine.compact_region(&mut s, 2, 2, &call).unwrap_err();
    assert!(matches!(err, CompactionError::Summary(_)));
    assert!(s.inspect_entry_state().unmatched_compaction_start.is_none());
}

#[test]
fn cancellation_prevents_commit_and_wins_over_other_failures() {
    let hdr = header("p", "m");
    let mut s = idle_session_with_header(&hdr);
    s.start_turn(1);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let cancelling = FnSummarizer(|_i: &SummarizationInput, c: &CancelToken| {
        c.cancel();
        Ok(SummaryResult::local("short summary", "p", "m"))
    });
    let call = CompactionCall::new(&cancelling, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let err = engine.compact_region(&mut s, 2, 2, &call).unwrap_err();
    assert_eq!(err, CompactionError::Cancelled);
    assert!(s
        .surface()
        .iter()
        .all(|n| !is_compact_checkpoint_text(&n.message.content)));
    assert!(s.inspect_entry_state().unmatched_compaction_start.is_none());
}

#[test]
fn compaction_lock_blocks_entries_until_end_or_newer_seed() {
    let hdr = header("p", "m");
    let mut s = idle_session_with_header(&hdr);
    let lifecycle = CompactionLifecycle {
        compaction_id: "orphan".into(),
        source_command_id: None,
        turn: None,
    };
    s.append_compaction_start(&lifecycle);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let err = engine.compact_now(&mut s, &call, None).unwrap_err();
    assert_eq!(err.manual_code(), Some(ManualCompactionErrorCode::Busy));
    // A newer session end-seed proves the unmatched marker is stale.
    s.append_session_end_seed();
    let result = engine
        .compact_now(&mut s, &call, Some("cmd-1".into()))
        .unwrap();
    assert!(result.is_some());
    let result = result.unwrap();
    assert_eq!(result.source_command_id.as_deref(), Some("cmd-1"));
    let start = s.log().iter().find_map(|e| match e {
        SessionLogEvent::CompactionStart { lifecycle, .. }
            if lifecycle.compaction_id == result.compaction_id =>
        {
            Some(lifecycle.clone())
        }
        _ => None,
    });
    assert_eq!(
        start.unwrap().turn,
        None,
        "manual compaction writes a standalone turn: null bracket"
    );
}

#[test]
fn compact_now_returns_none_without_writing_when_no_useful_range_exists() {
    let hdr = header("p", "m");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user("only one user message"), vec![]);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let before_log = s.log().len();
    assert_eq!(engine.compact_now(&mut s, &call, None).unwrap(), None);
    assert_eq!(
        s.log().len(),
        before_log,
        "no-op manual compaction must not write"
    );
}

#[test]
fn compact_now_errors_are_busy_cancelled_persistence_and_summary() {
    let hdr = header("p", "m");
    let tools: Vec<ToolSpec> = vec![];
    let engine = CompactionEngine::default_engine();

    // Busy: open turn.
    let mut s = open_turn_session(&hdr);
    let cancel = CancelToken::new();
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_header(&hdr);
    assert_eq!(
        engine
            .compact_now(&mut s, &call, None)
            .unwrap_err()
            .manual_code(),
        Some(ManualCompactionErrorCode::Busy)
    );

    // Cancelled before start.
    let mut idle = idle_session_with_header(&hdr);
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let call_cancelled = CompactionCall::new(&sum, &cancelled, &tools).with_header(&hdr);
    assert_eq!(
        engine
            .compact_now(&mut idle, &call_cancelled, None)
            .unwrap_err()
            .manual_code(),
        Some(ManualCompactionErrorCode::Cancelled)
    );

    // Persistence: flush fails after a successful bracket.
    let mut flush_s = idle_session_with_header(&hdr);
    let cancel2 = CancelToken::new();
    let mut call_flush = CompactionCall::new(&sum, &cancel2, &tools).with_header(&hdr);
    let failing_flush = || -> Result<(), String> { Err("disk full".into()) };
    call_flush.flush = Some(&failing_flush);
    assert_eq!(
        engine
            .compact_now(&mut flush_s, &call_flush, None)
            .unwrap_err()
            .manual_code(),
        Some(ManualCompactionErrorCode::Persistence)
    );
    assert!(flush_s
        .surface()
        .iter()
        .any(|n| is_compact_checkpoint_text(&n.message.content)));

    // Flush success is called once.
    let mut flush_ok_s = idle_session_with_header(&hdr);
    let calls = AtomicUsize::new(0);
    let ok_flush = || -> Result<(), String> {
        calls.fetch_add(1, AtomicOrdering::SeqCst);
        Ok(())
    };
    let mut call_ok = CompactionCall::new(&sum, &cancel2, &tools).with_header(&hdr);
    call_ok.flush = Some(&ok_flush);
    assert!(engine
        .compact_now(&mut flush_ok_s, &call_ok, None)
        .unwrap()
        .is_some());
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);

    // Summary failure.
    let mut fail_s = idle_session_with_header(&hdr);
    let failing = FnSummarizer(|_i: &SummarizationInput, _c: &CancelToken| {
        Err(CompactionError::Summary("bad".into()))
    });
    let call_fail = CompactionCall::new(&failing, &cancel2, &tools).with_header(&hdr);
    assert_eq!(
        engine
            .compact_now(&mut fail_s, &call_fail, None)
            .unwrap_err()
            .manual_code(),
        Some(ManualCompactionErrorCode::Summary)
    );
}

#[test]
fn manual_cancel_during_summarization_returns_cancelled_code() {
    let hdr = header("p", "m");
    let mut s = idle_session_with_header(&hdr);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let cancelling = FnSummarizer(|_i: &SummarizationInput, c: &CancelToken| {
        c.cancel();
        Ok(SummaryResult::local("short", "p", "m"))
    });
    let call = CompactionCall::new(&cancelling, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let err = engine.compact_now(&mut s, &call, None).unwrap_err();
    assert_eq!(
        err.manual_code(),
        Some(ManualCompactionErrorCode::Cancelled)
    );
    assert!(s
        .surface()
        .iter()
        .all(|n| !is_compact_checkpoint_text(&n.message.content)));
    assert!(!s.inspect_entry_state().lock_active());
}

#[test]
fn pressure_compaction_triggers_at_threshold_and_respects_per_model_override() {
    let cfg = parse_compaction_config_json(&json!({
        "headroomTokens": 0,
        "thresholdRatio": 0.8,
        "retainRatio": 0.1,
        "modelPolicies": [
            {"provider": "deepseek", "model": "small", "thresholdRatio": 0.9}
        ]
    }))
    .unwrap();
    let big = header("deepseek", "big");
    let small = header("deepseek", "small");
    let tools: Vec<ToolSpec> = vec![];
    let cancel = CancelToken::new();
    let sum = DeterministicSummarizer;

    let mut s_big = open_turn_session(&big);
    let engine = CompactionEngine::new(cfg.clone());
    let m = engine.measure_session(&s_big, None, None).unwrap();
    assert!(
        m.total_tokens >= 800 && m.total_tokens < 900,
        "tokens {}",
        m.total_tokens
    );
    let call_big = CompactionCall::new(&sum, &cancel, &tools)
        .with_header(&big)
        .with_model_info(ModelInfo {
            context_window: Some(1000),
            default_max_tokens: Some(0),
        });
    let result = engine
        .compact_if_needed(&mut s_big, CompactionTrigger::Pressure, &call_big)
        .unwrap();
    assert!(
        result.is_some(),
        "800 threshold must trigger at {} tokens",
        m.total_tokens
    );
    assert!(s_big
        .surface()
        .iter()
        .any(|n| is_compact_checkpoint_text(&n.message.content)));

    let mut s_small = open_turn_session(&small);
    let call_small = CompactionCall::new(&sum, &cancel, &tools)
        .with_header(&small)
        .with_model_info(ModelInfo {
            context_window: Some(1000),
            default_max_tokens: Some(0),
        });
    let result = engine
        .compact_if_needed(&mut s_small, CompactionTrigger::Pressure, &call_small)
        .unwrap();
    assert!(result.is_none(), "per-model 0.9 threshold must not trigger");
    assert!(!s_small
        .surface()
        .iter()
        .any(|n| is_compact_checkpoint_text(&n.message.content)));
}

#[test]
fn pressure_compaction_runs_tool_pruner_first_and_can_advance_without_summary() {
    let cfg = parse_compaction_config_json(&json!({
        "headroomTokens": 0,
        "thresholdRatio": 0.5,
        "retainRatio": 0.1,
        "compactionRetries": 0
    }))
    .unwrap();
    let hdr = header("deepseek", "m");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user("read it"), vec![]);
    s.append_assistant(1, 1, assistant_with_call("c1", "read_file"), None);
    s.append_tool(tool_msg("c1", "z".repeat(9000)), vec![]);
    let user_last = s.append_user(ChatMessage::user("thanks"), vec![]);
    s.start_turn(1);
    let _ = user_last;
    let engine = CompactionEngine::new(cfg);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let summarizer = DeterministicSummarizer;
    let call = CompactionCall::new(&summarizer, &cancel, &tools)
        .with_header(&hdr)
        .with_model_info(ModelInfo {
            context_window: Some(4000),
            default_max_tokens: Some(0),
        });
    let before = engine.measure_session(&s, None, None).unwrap().total_tokens;
    assert!(before >= 4000 * 5 / 10);
    let before_gen = s.surface_generation();
    let result = engine
        .compact_if_needed(&mut s, CompactionTrigger::Pressure, &call)
        .unwrap();
    assert!(s.surface_generation() > before_gen);
    // Either the prune alone dropped below threshold (None) or a summary ran (Some).
    let after = engine.measure_session(&s, None, None).unwrap().total_tokens;
    assert!(after < before);
    assert!(s
        .log()
        .iter()
        .any(|e| matches!(e, SessionLogEvent::CompactionPrune { .. })));
    let _ = result;
}

#[test]
fn overflow_trigger_prunes_then_forces_balanced_reduction() {
    let cfg = parse_compaction_config_json(&json!({
        "thresholdRatio": 0.99,
        "headroomTokens": 0,
        "retainRatio": 0.5
    }))
    .unwrap();
    let hdr = header("deepseek", "m");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user(long("u ", 1200)), vec![]);
    s.append_assistant(1, 1, assistant_with_call("c1", "run_shell"), None);
    s.append_tool(tool_msg("c1", "w".repeat(9000)), vec![]);
    let last = s.append_user(ChatMessage::user("last question"), vec![]);
    s.start_turn(1);
    let engine = CompactionEngine::new(cfg);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools)
        .with_header(&hdr)
        .with_model_info(ModelInfo {
            context_window: Some(100_000),
            default_max_tokens: Some(0),
        });
    // No proactive pressure at this window, yet overflow forces a reduction.
    assert_eq!(
        engine
            .compact_if_needed(&mut s, CompactionTrigger::Pressure, &call)
            .unwrap(),
        None
    );
    let before = engine.measure_session(&s, None, None).unwrap().total_tokens;
    let result = engine
        .compact_if_needed(&mut s, CompactionTrigger::ContextOverflow, &call)
        .unwrap();
    assert!(result.is_some());
    let after = engine.measure_session(&s, None, None).unwrap().total_tokens;
    assert!(after < before);
    assert!(
        s.surface().last().unwrap().seq == last,
        "retained tail stays verbatim"
    );
    assert!(s
        .surface()
        .iter()
        .any(|n| is_compact_checkpoint_text(&n.message.content)));
    assert!(!s.inspect_entry_state().lock_active());
}

#[test]
fn overflow_retry_counter_caps_retries_and_resets_on_success() {
    let hdr = header("deepseek", "m");
    let make = || {
        let mut s = CompactionSession::new();
        s.append_system(ChatMessage::system("SYS"));
        s.append_request_header(hdr.clone());
        s.append_user(ChatMessage::user(long("u ", 1600)), vec![]);
        s.append_assistant(1, 1, ChatMessage::assistant(long("a ", 1600)), None);
        s.append_user(ChatMessage::user("last"), vec![]);
        s.start_turn(1);
        s
    };
    let engine = CompactionEngine::default_engine();
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let mut s = make();
    let call = CompactionCall::new(&sum, &cancel, &tools).with_model_info(ModelInfo {
        context_window: Some(100_000),
        default_max_tokens: Some(0),
    });
    let action = engine
        .on_request_error(&mut s, "agent-1", &RequestFailure::ContextOverflow, &call)
        .unwrap();
    assert_eq!(action, OverflowAction::Retry);
    assert_eq!(engine.overflow_retries("agent-1"), 1);
    assert!(s
        .surface()
        .iter()
        .any(|n| is_compact_checkpoint_text(&n.message.content)));
    // Default maxOverflowRetries is 1, so a second error does not retry.
    let action2 = engine
        .on_request_error(&mut s, "agent-1", &RequestFailure::ContextOverflow, &call)
        .unwrap();
    assert_eq!(action2, OverflowAction::Next);
    engine.record_assistant_success("agent-1");
    assert_eq!(engine.overflow_retries("agent-1"), 0);

    // maxOverflowRetries = 0 disables recovery entirely.
    let cfg = parse_compaction_config_json(&json!({"maxOverflowRetries": 0})).unwrap();
    let disabled = CompactionEngine::new(cfg);
    let mut s2 = make();
    let action3 = disabled
        .on_request_error(&mut s2, "agent-2", &RequestFailure::ContextOverflow, &call)
        .unwrap();
    assert_eq!(action3, OverflowAction::Next);
    assert!(!s2
        .surface()
        .iter()
        .any(|n| is_compact_checkpoint_text(&n.message.content)));
}

#[test]
fn overflow_retry_succeeds_when_prune_landed_even_if_summary_throws() {
    let hdr = header("deepseek", "m");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user("read"), vec![]);
    s.append_assistant(1, 1, assistant_with_call("c1", "read_file"), None);
    s.append_tool(tool_msg("c1", "y".repeat(9000)), vec![]);
    s.append_user(ChatMessage::user("last"), vec![]);
    s.start_turn(1);
    let engine = CompactionEngine::default_engine();
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let failing = FnSummarizer(|_i: &SummarizationInput, _c: &CancelToken| {
        Err(CompactionError::Summary("summarizer down".into()))
    });
    let call = CompactionCall::new(&failing, &cancel, &tools).with_model_info(ModelInfo {
        context_window: Some(100_000),
        default_max_tokens: Some(0),
    });
    let action = engine
        .on_request_error(
            &mut s,
            "agent-prune",
            &RequestFailure::ContextOverflow,
            &call,
        )
        .unwrap();
    assert_eq!(
        action,
        OverflowAction::Retry,
        "durable prune is retry proof"
    );
    assert_eq!(engine.overflow_retries("agent-prune"), 1);
    assert!(s
        .surface()
        .iter()
        .any(|n| n.message.content.contains(PRUNE_MARKER)));
    assert!(!s.inspect_entry_state().lock_active());
}

#[test]
fn overflow_without_surface_progress_does_not_retry() {
    let hdr = header("deepseek", "m");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    s.append_user(ChatMessage::user("only one message"), vec![]);
    s.start_turn(1);
    let engine = CompactionEngine::default_engine();
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_model_info(ModelInfo {
        context_window: Some(100_000),
        default_max_tokens: Some(0),
    });
    let action = engine
        .on_request_error(
            &mut s,
            "agent-none",
            &RequestFailure::ContextOverflow,
            &call,
        )
        .unwrap();
    assert_eq!(action, OverflowAction::Next);
    assert_eq!(engine.overflow_retries("agent-none"), 0);
}

#[test]
fn stability_modes_catch_whole_surface_and_selected_span_changes() {
    let hdr = header("p", "m");
    let mut s = idle_session_with_header(&hdr);
    s.start_turn(1);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let selection = validate_surface_region(&s, 2, 2).unwrap();
    let prepared = engine.prepare(&s, &selection, &call).unwrap();

    // Adding an unrelated node outside the selected span is allowed for
    // selected-span stability but invalidates whole-surface stability.
    s.append_user(ChatMessage::user("idle injected context"), vec![]);
    assert!(matches!(
        engine.assert_stable(&s, &prepared, StabilityMode::WholeSurface, &call),
        Err(CompactionError::SurfaceChanged(_))
    ));
    assert!(engine
        .assert_stable(&s, &prepared, StabilityMode::SelectedSpan, &call)
        .is_ok());

    // Rewriting the selected node invalidates selected-span stability too.
    let shadow = estimate_message(&s.surface()[1].message);
    s.append_compaction_prune((2, 2), &[2], shadow);
    let _ = s
        .append_replacement_event(
            NodeKind::User,
            ChatMessage::user("rewritten content"),
            vec![],
            2,
            2,
            vec![2],
            None,
        )
        .unwrap();
    assert!(matches!(
        engine.assert_stable(&s, &prepared, StabilityMode::SelectedSpan, &call),
        Err(CompactionError::SurfaceChanged(_))
    ));
}

#[test]
fn invalid_regions_are_rejected_before_any_write() {
    let hdr = header("p", "m");
    let mut s = idle_session_with_header(&hdr);
    s.start_turn(1);
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let log_len = s.log().len();
    // Protected system head.
    assert!(matches!(
        engine.compact_region(&mut s, 0, 2, &call),
        Err(CompactionError::InvalidRegion(_))
    ));
    // Missing seq.
    assert!(matches!(
        engine.compact_region(&mut s, 999, 999, &call),
        Err(CompactionError::InvalidRegion(_))
    ));
    // Reverse order.
    assert!(matches!(
        engine.compact_region(&mut s, 3, 2, &call),
        Err(CompactionError::InvalidRegion(_))
    ));
    assert_eq!(s.log().len(), log_len, "rejected regions never write");

    // Automatic compaction outside an open turn is refused.
    let mut idle = idle_session_with_header(&hdr);
    assert!(matches!(
        engine.compact_region(&mut idle, 2, 2, &call),
        Err(CompactionError::InvalidRegion(_))
    ));
}

#[test]
fn image_offload_selects_oldest_inputs_excludes_assistant_and_logs_event() {
    let img = |n: &str| SurfaceImage::new("image/png", n.repeat(20));
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    let user_seq = s.append_user(
        ChatMessage::user("see these"),
        vec![img("A"), img("B"), img("C")],
    );
    let assistant_seq =
        s.append_assistant_with_images(1, 1, ChatMessage::assistant("I see"), vec![img("D")], None);
    s.append_assistant(1, 2, assistant_with_call("c1", "screenshot"), None);
    let tool_seq = s.append_tool(tool_msg("c1", "shot".into()), vec![img("E")]);
    let a_seq = assistant_seq;
    assert!(offload_oldest_images(&mut s, &[user_seq, a_seq, tool_seq], 2).unwrap());
    let user_node = s.surface().iter().find(|n| n.seq == user_seq).unwrap();
    assert!(user_node.images[0].offloaded);
    assert!(user_node.images[1].offloaded);
    assert!(!user_node.images[2].offloaded);
    assert!(!s.surface().iter().find(|n| n.seq == a_seq).unwrap().images[0].offloaded);
    let events: Vec<&SessionLogEvent> = s
        .log()
        .iter()
        .filter(|e| matches!(e, SessionLogEvent::ImageOffload { .. }))
        .collect();
    assert_eq!(events.len(), 1);
    match events[0] {
        SessionLogEvent::ImageOffload { targets, .. } => {
            assert_eq!(
                targets,
                &vec![ImageOffloadTarget {
                    seq: user_seq,
                    image_indexes: vec![0, 1]
                }]
            );
        }
        _ => unreachable!(),
    }
    // Indexes count previously offloaded occurrences: next pick is index 2.
    assert!(offload_oldest_images(&mut s, &[user_seq, a_seq, tool_seq], 1).unwrap());
    let node = s.surface().iter().find(|n| n.seq == user_seq).unwrap();
    assert!(node.images[2].offloaded);
    // Then the tool result image; the assistant occurrence is never selected.
    assert!(offload_oldest_images(&mut s, &[user_seq, a_seq, tool_seq], 1).unwrap());
    let tool_node = s.surface().iter().find(|n| n.seq == tool_seq).unwrap();
    assert!(tool_node.images[0].offloaded);
    assert!(!s.surface().iter().find(|n| n.seq == a_seq).unwrap().images[0].offloaded);
    // Nothing retained: no new event.
    let log_len = s.log().len();
    assert!(!offload_oldest_images(&mut s, &[user_seq, a_seq, tool_seq], 1).unwrap());
    assert_eq!(s.log().len(), log_len);
}

#[test]
fn image_offload_event_validation_and_projection() {
    let img = SurfaceImage::new("image/png", "AAAA");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    let u = s.append_user(ChatMessage::user("see"), vec![img.clone(), img.clone()]);
    let a = s.append_assistant(1, 1, ChatMessage::assistant("out"), None);
    // Missing target node.
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: 99,
            image_indexes: vec![0]
        }])
        .is_err());
    // Empty targets / indexes.
    assert!(s.append_image_offload(vec![]).is_err());
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: u,
            image_indexes: vec![]
        }])
        .is_err());
    // Assistant target excluded.
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: a,
            image_indexes: vec![0]
        }])
        .is_err());
    // Duplicate seq / non-increasing indexes.
    assert!(s
        .append_image_offload(vec![
            ImageOffloadTarget {
                seq: u,
                image_indexes: vec![0]
            },
            ImageOffloadTarget {
                seq: u,
                image_indexes: vec![1]
            },
        ])
        .is_err());
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: u,
            image_indexes: vec![1, 1]
        }])
        .is_err());
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: u,
            image_indexes: vec![1, 0]
        }])
        .is_err());
    // Out of range index.
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: u,
            image_indexes: vec![5]
        }])
        .is_err());
    // Valid.
    s.append_image_offload(vec![ImageOffloadTarget {
        seq: u,
        image_indexes: vec![1],
    }])
    .unwrap();
    // Already offloaded.
    assert!(s
        .append_image_offload(vec![ImageOffloadTarget {
            seq: u,
            image_indexes: vec![1]
        }])
        .is_err());
    let out = offload_message_images(&[img.clone(), img.clone()], &[0, 1]).unwrap();
    assert!(out.iter().all(|i| i.offloaded));
    assert!(offload_message_images(&[img.clone().offloaded()], &[0]).is_err());
    assert!(offload_message_images(&[img], &[]).is_err());
}

#[test]
fn image_budget_required_count_uses_byte_and_count_quanta() {
    let payload = "A".repeat(400); // 300 decoded bytes
    let imgs: Vec<SurfaceImage> = (0..5)
        .map(|_| SurfaceImage::new("image/png", payload.clone()))
        .collect();
    // 1500 bytes over a 900-byte budget, 150-byte quantum => 4 removals.
    assert_eq!(
        image_offload_required_count(&imgs, 900, 10, 150, 2),
        Some(4)
    );
    // Count limit: 5 images over 3 with count quantum 1 => 2 removals.
    assert_eq!(
        image_offload_required_count(&imgs, 10_000, 3, 150, 1),
        Some(2)
    );
    // All offloaded => None.
    let off: Vec<SurfaceImage> = imgs.iter().map(|i| i.clone().offloaded()).collect();
    assert_eq!(image_offload_required_count(&off, 100, 1, 10, 1), None);
    // Within limits => None.
    assert_eq!(
        image_offload_required_count(&imgs, 10_000, 10, 150, 1),
        None
    );
}

#[test]
fn image_offload_required_from_summarizer_recovers_inside_bracket() {
    let hdr = header("deepseek", "m");
    let img = SurfaceImage::new("image/png", "AAAA".repeat(10));
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    let u = s.append_user(ChatMessage::user(long("see image ", 1600)), vec![img]);
    s.append_assistant(1, 1, ChatMessage::assistant(long("answer ", 1600)), None);
    s.start_turn(1);
    let calls = AtomicUsize::new(0);
    let summarizer = FnSummarizer(|_i: &SummarizationInput, _c: &CancelToken| {
        if calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
            Err(CompactionError::ImageOffloadRequired { count: 1 })
        } else {
            Ok(SummaryResult::local("short summary", "p", "m"))
        }
    });
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let call = CompactionCall::new(&summarizer, &cancel, &tools).with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let result = engine.compact_region(&mut s, u, u, &call).unwrap();
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    assert_eq!(result.shadowed_seqs, vec![u]);
    let kinds: Vec<&'static str> = s
        .log()
        .iter()
        .map(|e| match e {
            SessionLogEvent::CompactionStart { .. } => "start",
            SessionLogEvent::ImageOffload { .. } => "offload",
            SessionLogEvent::CompactionSummary { .. } => "summary",
            SessionLogEvent::Replacement { .. } => "replacement",
            SessionLogEvent::CompactionEnd { .. } => "end",
            _ => "other",
        })
        .collect();
    let pos = |k: &str| kinds.iter().position(|x| *x == k).unwrap();
    assert!(pos("start") < pos("offload"));
    assert!(pos("offload") < pos("summary"));
    assert!(pos("summary") < pos("replacement"));
    assert!(pos("replacement") < pos("end"));
    // The checkpoint replaced the user node, which carried the offloaded mark.
    let offload_event = s.log().iter().find_map(|e| match e {
        SessionLogEvent::ImageOffload { targets, .. } => Some(targets.clone()),
        _ => None,
    });
    assert_eq!(
        offload_event.unwrap(),
        vec![ImageOffloadTarget {
            seq: u,
            image_indexes: vec![0]
        }]
    );
    assert!(!s.inspect_entry_state().lock_active());
}

#[test]
fn on_request_error_image_offload_retries_until_exhausted() {
    let hdr = header("deepseek", "m");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr.clone());
    let u = s.append_user(
        ChatMessage::user("look"),
        vec![SurfaceImage::new("image/png", "AAAA")],
    );
    s.start_turn(1);
    let engine = CompactionEngine::default_engine();
    let cancel = CancelToken::new();
    let tools: Vec<ToolSpec> = vec![];
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools).with_header(&hdr);
    let action = engine
        .on_request_error(
            &mut s,
            "agent-img",
            &RequestFailure::ImageOffloadRequired { count: 1 },
            &call,
        )
        .unwrap();
    assert_eq!(action, OverflowAction::Retry);
    assert!(s.surface().iter().find(|n| n.seq == u).unwrap().images[0].offloaded);
    let action2 = engine
        .on_request_error(
            &mut s,
            "agent-img",
            &RequestFailure::ImageOffloadRequired { count: 1 },
            &call,
        )
        .unwrap();
    assert_eq!(action2, OverflowAction::Next);
    assert_eq!(
        classify_request_failure("IMAGE_OFFLOAD_REQUIRED offload_images=2"),
        RequestFailure::ImageOffloadRequired { count: 2 }
    );
    assert_eq!(
        classify_request_failure("context_length_exceeded"),
        RequestFailure::ContextOverflow
    );
    assert_eq!(classify_request_failure("boom"), RequestFailure::Other);
}

#[test]
fn checkpoint_framing_and_manual_messages_are_stable() {
    let framed = frame_summary("facts here");
    assert!(is_compact_checkpoint_text(&framed));
    assert_eq!(extract_checkpoint_summary(&framed), Some("facts here"));
    assert!(!is_compact_checkpoint_text("plain user message"));
    assert!(COMPACTION_INSTRUCTION.contains("CONTEXT CHECKPOINT COMPACTION"));
    assert!(COMPACTION_INSTRUCTION.contains("<compacted-summary>"));
    for code in [
        ManualCompactionErrorCode::Busy,
        ManualCompactionErrorCode::Cancelled,
        ManualCompactionErrorCode::Changed,
        ManualCompactionErrorCode::Summary,
        ManualCompactionErrorCode::Commit,
        ManualCompactionErrorCode::Persistence,
    ] {
        assert!(!code.as_str().is_empty());
        assert!(!code.user_message().is_empty());
    }
    let err =
        ManualCompactionError::new(ManualCompactionErrorCode::Busy, "busy").with_cause("cause");
    assert_eq!(err.code, ManualCompactionErrorCode::Busy);
    assert_eq!(err.cause.as_deref(), Some("cause"));
}

#[test]
fn deterministic_summarizer_produces_small_nonempty_text() {
    let input = SummarizationInput {
        tools: None,
        messages: vec![
            ChatMessage::system("SYS"),
            ChatMessage::user("hello world"),
            ChatMessage::assistant("done"),
        ],
    };
    let out = DeterministicSummarizer
        .summarize(&input, &CancelToken::new())
        .unwrap();
    assert!(!out.summary.trim().is_empty());
    assert!(out.summary.len() < 1500);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        DeterministicSummarizer
            .summarize(&input, &cancel)
            .unwrap_err(),
        CompactionError::Cancelled
    );
}

#[test]
fn measure_session_exposes_replay_nodes_matching_surface_order() {
    let hdr = header("p", "m");
    let s = idle_session_with_header(&hdr);
    let engine = CompactionEngine::default_engine();
    let m = engine.measure_session(&s, None, None).unwrap();
    assert_eq!(m.nodes.len(), s.surface().len());
    for (node, surface) in m.nodes.iter().zip(s.surface().iter()) {
        assert_eq!(node.seq, surface.seq);
        assert_eq!(node.tokens, node.heuristic_tokens);
    }
    assert_eq!(m.log_revision, s.seq());
}

#[test]
fn compact_command_reports_outcomes_and_error_codes() {
    let hdr = header("p", "m");
    let engine = CompactionEngine::default_engine();
    let tools: Vec<ToolSpec> = vec![];
    let cancel = CancelToken::new();
    let sum = DeterministicSummarizer;
    let call = CompactionCall::new(&sum, &cancel, &tools);

    // Arguments are rejected with the usage line.
    let mut s = idle_session_with_header(&hdr);
    let bad = execute_compact_command(&engine, &mut s, &call, "now please", None);
    assert!(!bad.ok);
    assert!(bad.text.contains("Usage: /compact"));
    assert_eq!(s.log().len(), s.seq() as usize);

    // No-op success.
    let mut tiny = CompactionSession::new();
    tiny.append_system(ChatMessage::system("SYS"));
    tiny.append_user(ChatMessage::user("only"), vec![]);
    let none = execute_compact_command(&engine, &mut tiny, &call, "", None);
    assert!(none.ok);
    assert_eq!(none.text, "No compactable history yet.");
    assert!(none.source_event_seq.is_none());

    // Success reports counts, source event and result.
    let ok = execute_compact_command(&engine, &mut s, &call, "", Some("cmd-7".into()));
    assert!(ok.ok, "{}", ok.text);
    assert!(ok.text.starts_with("Compacted 1 history items (~"));
    let res = ok.result.expect("result");
    assert_eq!(ok.source_event_seq, Some(res.summary_seq));
    assert_eq!(res.source_command_id.as_deref(), Some("cmd-7"));

    // Busy surfaces as code busy with the human message.
    let mut busy = idle_session_with_header(&hdr);
    busy.start_turn(1);
    let busy_out = execute_compact_command(&engine, &mut busy, &call, "", None);
    assert!(!busy_out.ok);
    assert_eq!(busy_out.error_code, Some(ManualCompactionErrorCode::Busy));
    assert_eq!(
        busy_out.text,
        ManualCompactionErrorCode::Busy.user_message()
    );

    // Cancelled surfaces as code cancelled.
    let c = CancelToken::new();
    c.cancel();
    let call_c = CompactionCall::new(&sum, &c, &tools);
    let mut s2 = idle_session_with_header(&hdr);
    let cancelled = execute_compact_command(&engine, &mut s2, &call_c, "", None);
    assert_eq!(
        cancelled.error_code,
        Some(ManualCompactionErrorCode::Cancelled)
    );
    assert_eq!(
        cancelled.text,
        ManualCompactionErrorCode::Cancelled.user_message()
    );
}

#[test]
fn compaction_engine_reads_snake_case_config_and_rejects_unknown() {
    let cfg = parse_compaction_config_json(&json!({
        "threshold_ratio": 0.7,
        "headroom_tokens": 100,
        "retain_ratio": 0.1,
        "model_policies": [{"provider": "p", "model": "m", "threshold_ratio": 0.6}]
    }))
    .unwrap();
    assert_eq!(cfg.threshold_ratio, 0.7);
    assert_eq!(cfg.headroom_tokens, 100);
    assert_eq!(cfg.model_policies.len(), 1);
    assert!(parse_compaction_config_json(&json!({"threshold_percent": 70})).is_err());
    let engine = CompactionEngine::from_json(&json!({"thresholdRatio": 0.5})).unwrap();
    assert!(engine.policy_configured());
    assert!(!CompactionEngine::default_engine().policy_configured());
}

#[test]
fn session_sync_handles_append_and_tail_rewrite() {
    let mut s = CompactionSession::new();
    let system = ChatMessage::system("SYS");
    s.sync_from_messages(&[system.clone(), ChatMessage::user("u1")], &[]);
    assert_eq!(s.surface().len(), 2);
    s.sync_from_messages(
        &[
            system.clone(),
            ChatMessage::user("u1"),
            ChatMessage::assistant("a1"),
        ],
        &[],
    );
    assert_eq!(s.surface().len(), 3);
    // Tail rewrite (legacy compaction): common prefix 1, tail replaced.
    let before_seq = s.seq();
    s.sync_from_messages(
        &[
            system.clone(),
            ChatMessage::user("checkpoint"),
            ChatMessage::assistant("a1"),
        ],
        &[],
    );
    assert_eq!(s.surface().len(), 3);
    assert!(s.seq() > before_seq);
    assert_eq!(s.to_messages()[1].content, "checkpoint");
    // Pure truncation resets cleanly.
    s.sync_from_messages(&[system.clone(), ChatMessage::assistant("only tail")], &[]);
    assert_eq!(s.surface().len(), 2);
    assert!(!s.inspect_entry_state().lock_active());
}
