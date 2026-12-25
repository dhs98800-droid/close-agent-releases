//! v3.0.6 (I-14): the exact strings on the wire.
//!
//! Why this file exists: the SSE tag is produced by serde
//! (`#[serde(tag = "type", rename_all = "snake_case")]`), and snake_case puts an
//! underscore at EVERY word boundary. `SubAgentReport` therefore goes out as
//! `sub_agent_report`. The frontend listened for `subagent_report`, a name no
//! backend ever sent, so the sub-agent report card, the rail refresh and the
//! workbench subscription were dead code — and nothing failed loudly, because no
//! test in this tree pinned an event NAME.
//!
//! The table below is the contract: one row per variant, compared literally.
//! Renaming a variant now changes this test before it changes a user's screen.

use close_gui::events::{AgentEvent, EvidenceDto, FileChangeDto};

/// The `type` tag the browser receives for one event.
fn tag(evt: &AgentEvent) -> String {
    let value = serde_json::to_value(evt).expect("every event must serialize");
    value
        .get("type")
        .and_then(|t| t.as_str())
        .expect("every event is tagged with `type`")
        .to_string()
}

#[test]
fn every_event_variant_has_the_exact_wire_name() {
    let cases: Vec<(String, &str)> = vec![
        (tag(&AgentEvent::AdvisorConsulted {
            task_id: None,
            model: "m".into(),
            verdict: "ok".into(),
            trigger: "always".into(),
            latency_ms: 1,
            calls: 1,
            failures: 0,
            advice: "".into(),
        }), "advisor_consulted"),
        (tag(&AgentEvent::AdvisorSkipped {
            task_id: None,
            reason: "same_model_as_worker".into(),
            worker_model: "m".into(),
            advisor_model: "m".into(),
        }), "advisor_skipped"),
        (tag(&AgentEvent::StatusChanged { status: "idle".into(), task_id: None }), "status_changed"),
        (tag(&AgentEvent::ResyncNeeded { task_id: None }), "resync_needed"),
        (tag(&AgentEvent::AssistantDelta { task_id: "t".into(), text: "x".into() }), "assistant_delta"),
        (tag(&AgentEvent::Reflection { task_id: "t".into(), text: "x".into() }), "reflection"),
        (tag(&AgentEvent::AssistantDone { task_id: "t".into() }), "assistant_done"),
        (tag(&AgentEvent::TurnStats {
            task_id: "t".into(),
            completion_tokens: 1,
            generation_ms: 1,
            calls: 1,
            prompt_tokens: 1,
            ttft_ms: 1,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        }), "turn_stats"),
        (tag(&AgentEvent::PlanGenerated { task_id: "t".into(), plan: serde_json::json!({}) }), "plan_generated"),
        (tag(&AgentEvent::PlanStepDone { task_id: "t".into(), step: 1 }), "plan_step_done"),
        (tag(&AgentEvent::ToolCallStarted {
            task_id: "t".into(),
            tool_call_id: "c".into(),
            name: "read_file".into(),
            args: serde_json::json!({}),
        }), "tool_call_started"),
        (tag(&AgentEvent::ToolCallPreparing {
            task_id: "t".into(),
            index: 0,
            name: "read_file".into(),
            args_bytes: 3,
        }), "tool_call_preparing"),
        (tag(&AgentEvent::ToolCallProgress {
            task_id: "t".into(),
            tool_call_id: "c".into(),
            output_delta: "x".into(),
        }), "tool_call_progress"),
        (tag(&AgentEvent::ApprovalRequested {
            task_id: "t".into(),
            tool_call_id: "c".into(),
            approval_id: "a".into(),
            tool: "delete_file".into(),
            args_summary: "x".into(),
            args_json: "{}".into(),
            preview: serde_json::json!({}),
            risk_class: None,
            expires_at: 0,
            expires_at_iso: "".into(),
        }), "approval_requested"),
        (tag(&AgentEvent::ToolCallFinished {
            task_id: "t".into(),
            tool_call_id: "c".into(),
            name: "read_file".into(),
            status: "ok".into(),
            output: None,
            error: None,
            duration_ms: None,
            images: vec![],
            exit_code: Some(0),
        }), "tool_call_finished"),
        (tag(&AgentEvent::ToolFileChanges {
            task_id: "t".into(),
            tool_call_id: "c".into(),
            name: "write_file".into(),
            changes: vec![FileChangeDto {
                path: "a".into(),
                kind: "created".into(),
                backup_path: None,
                size: None,
                added: None,
                removed: None,
                new_file: true,
                diff_note: String::new(),
            }],
        }), "tool_file_changes"),
        (tag(&AgentEvent::WorkspaceRequest {
            task_id: None,
            request_id: "r".into(),
            request: serde_json::json!({}),
        }), "workspace_request"),
        (tag(&AgentEvent::AskRequested {
            task_id: "t".into(),
            ask_id: "q".into(),
            question: "?".into(),
            options: vec![],
        }), "ask_requested"),
        // I-14 itself: this one shipped wrong for a whole release.
        (tag(&AgentEvent::SubAgentReport {
            task_id: "t".into(),
            report_path: "r.md".into(),
            title: "T".into(),
        }), "sub_agent_report"),
        (tag(&AgentEvent::ProcessHanging {
            task_id: "t".into(),
            tool: "run_shell".into(),
            call_id: "c".into(),
            elapsed_s: 1,
        }), "process_hanging"),
        (tag(&AgentEvent::ProcessResolved { task_id: "t".into(), decision: "kill".into() }), "process_resolved"),
        (tag(&AgentEvent::Stuck { task_id: "t".into(), message: "m".into() }), "stuck"),
        (tag(&AgentEvent::BgJobFinished {
            job_id: "j".into(),
            session_id: "s".into(),
            kind: "proc".into(),
            tool: "run_shell".into(),
            status: "succeeded".into(),
            exit_code: Some(0),
            elapsed_ms: 1,
            bytes_total: 1,
            summary: "".into(),
        }), "bg_job_finished"),
        (tag(&AgentEvent::PlanComplete { task_id: "t".into(), path: "p".into() }), "plan_complete"),
        (tag(&AgentEvent::Cancelled { task_id: "t".into() }), "cancelled"),
        (tag(&AgentEvent::AuditSummary {
            task_id: "t".into(),
            created: 0,
            modified: 0,
            trashed: 0,
            unprotected: vec![],
            undo_available: false,
        }), "audit_summary"),
        (tag(&AgentEvent::Blocked {
            task_id: None,
            tool: "run_shell".into(),
            args_summary: "x".into(),
            reason: "doom_loop".into(),
        }), "blocked"),
        (tag(&AgentEvent::Error { task_id: None, message: "m".into() }), "error"),
        (tag(&AgentEvent::SteerQueued { task_id: "t".into(), text: "x".into() }), "steer_queued"),
        (tag(&AgentEvent::AllowlistChanged { rule: "r".into() }), "allowlist_changed"),
        (tag(&AgentEvent::SelfEvolveHint { task_id: "t".into(), hint: "h".into() }), "self_evolve_hint"),
        (tag(&AgentEvent::NewContextWindow {
            session_id: "s".into(),
            from_session: "o".into(),
            title: "T".into(),
        }), "new_context_window"),
        (tag(&AgentEvent::SessionTitleChanged { session_id: "s".into(), title: "T".into() }), "session_title_changed"),
        (tag(&AgentEvent::SessionCategoryChanged { session_id: "s".into(), category: "c".into() }), "session_category_changed"),
        (tag(&AgentEvent::EvolveLog { status: "ok".into(), message: "m".into() }), "evolve_log"),
        (tag(&AgentEvent::ModelRetryAttempt { task_id: "t".into(), attempt: 1, max_attempts: 2 }), "model_retry_attempt"),
        (tag(&AgentEvent::ModelRetrySucceeded { task_id: "t".into(), attempt: 1 }), "model_retry_succeeded"),
        (tag(&AgentEvent::StreamReset { task_id: "t".into() }), "stream_reset"),
        (tag(&AgentEvent::ContextPressure { task_id: None, pressure: "warn".into(), used: 1, window: 2 }), "context_pressure"),
        (tag(&AgentEvent::ContextCompacted {
            task_id: None,
            step: 1,
            tokens_before: 1,
            tokens_after: 1,
            kept: 1,
            summarized: 1,
            dropped: 1,
            reason: "auto".into(),
        }), "context_compacted"),
        (tag(&AgentEvent::TurnOutcome {
            task_id: None,
            terminal: "completed".into(),
            downgrade_reason: None,
            evidence: EvidenceDto::default(),
            stage: None,
            cause: None,
            limit_secs: None,
        }), "turn_outcome"),
        (tag(&AgentEvent::TurnHeartbeat { task_id: None, elapsed_secs: 1, steps: 1, tool: "".into() }), "turn_heartbeat"),
        (tag(&AgentEvent::JudgeFallback {
            task_id: None,
            tool: "run_shell".into(),
            decision: "allow".into(),
            category: "read_only".into(),
            timeout_ms: 1,
        }), "judge_fallback"),
        (tag(&AgentEvent::Maintenance { kind: "storage".into(), message: "m".into() }), "maintenance"),
    ];

    assert!(
        cases.len() >= 40,
        "the table must cover the whole enum, not a sample: {} rows",
        cases.len()
    );
    let mut seen: Vec<&str> = Vec::new();
    for (got, want) in &cases {
        assert_eq!(got, want, "wire name drifted: expected {want:?}, got {got:?}");
        assert!(!seen.contains(want), "two variants share the tag {want:?}");
        seen.push(want);
    }
}

/// The same contract seen from the other side: the browser must listen for the
/// name the server sends.
///
/// I-14 is why this exists. `subagent_report` was a perfectly plausible name —
/// it is what the Rust variant looks like when you drop the word boundary — and
/// the handler it guarded could never run. Both sides of that pair are literals
/// in files, so the check is on the literals: the correct one is present, the
/// dead one is gone from the whole frontend.
#[test]
fn the_frontend_listens_for_the_names_the_server_sends() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/web");
    for file in ["app-shell.js", "workbench.js", "app-tools.js", "app-core.js", "app-chat.js", "app-sessions.js"] {
        let path = format!("{root}/{file}");
        let Ok(src) = std::fs::read_to_string(&path) else { continue };
        // Line-wise, and comments are skipped: the comment that EXPLAINS this
        // defect necessarily names the dead string.
        for (n, line) in src.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            assert!(
                !code.contains("subagent_report"),
                "{file}:{} still listens for \"subagent_report\", a name no backend sends (the wire name is sub_agent_report): {line}",
                n + 1
            );
        }
    }
    let shell = std::fs::read_to_string(format!("{root}/app-shell.js")).unwrap();
    assert!(
        shell.contains("case \"sub_agent_report\":"),
        "app-shell.js must dispatch on sub_agent_report"
    );
    let wb = std::fs::read_to_string(format!("{root}/workbench.js")).unwrap();
    assert!(
        wb.contains("sub_agent_report"),
        "workbench.js must repaint on sub_agent_report"
    );
}
