//! v3.1.2 — the fixed Ralph fresh-agent loop.
//!
//! Mirrors Agent Runtime's \`tool-ralph\`: one immutable objective, a fresh
//! child per round that sees ONLY the objective, the round number, the cap,
//! the shared-workspace-as-authority instruction and the previous bounded
//! structured report. Reports are validated (status-specific requirements,
//! normalized strings, serialized size cap); the result is \`complete\`,
//! \`blocked\` or \`budget-limited\`, and an ordinary child failure ends the run
//! with \`RALPH_ROUND_FAILED\` while retaining the last successful handoff.

use serde::{Deserialize, Serialize};

use super::workflow::{
    persist_run, sync_plan_ledger, PhaseRecord, RunStatus, StepRecord, WorkflowRunRecord,
};
use super::{new_id, now_ms};

pub const DEFAULT_RALPH_MAX_ROUNDS: u32 = 256;
pub const DEFAULT_MAX_HANDOFF_CHARS: usize = 16_384;
pub const DEFAULT_MAX_RESULT_CHARS: usize = 16_384;
pub const MAX_OBJECTIVE_CHARS: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RalphError {
    pub code: String,
    pub message: String,
}

impl RalphError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
}

impl std::fmt::Display for RalphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.message, self.code)
    }
}
impl std::error::Error for RalphError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RalphRoundStatus {
    Continue,
    Complete,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RalphReport {
    pub status: RalphRoundStatus,
    pub summary: String,
    pub evidence: Vec<String>,
    pub next_steps: Vec<String>,
    pub blocker: String,
}

fn normalized_text(v: &str) -> bool {
    !v.is_empty() && v.trim() == v
}

fn normalized_list(v: &[String]) -> bool {
    v.iter().all(|s| normalized_text(s))
}

impl RalphReport {
    /// Validate status-specific semantics and normalization.
    pub fn validate(&self) -> Result<(), String> {
        if !normalized_text(&self.summary) {
            return Err("Ralph round report summary must be non-empty and normalized".into());
        }
        if !normalized_list(&self.evidence) || !normalized_list(&self.next_steps) {
            return Err("Ralph round report evidence and nextSteps must contain only non-empty normalized strings".into());
        }
        if !normalized_text(&self.blocker) && !self.blocker.is_empty() {
            return Err("Ralph round report blocker must be empty or normalized".into());
        }
        match self.status {
            RalphRoundStatus::Continue => {
                if self.next_steps.is_empty() {
                    return Err("a continuing Ralph report needs nextSteps".into());
                }
                if !self.blocker.is_empty() {
                    return Err("a continuing Ralph report must have an empty blocker".into());
                }
            }
            RalphRoundStatus::Complete => {
                if self.evidence.is_empty() {
                    return Err("a completion report needs evidence".into());
                }
                if !self.next_steps.is_empty() {
                    return Err("a completion report must have no nextSteps".into());
                }
                if !self.blocker.is_empty() {
                    return Err("a completion report must have an empty blocker".into());
                }
            }
            RalphRoundStatus::Blocked => {
                if self.blocker.is_empty() {
                    return Err("a blocked report needs a concrete blocker".into());
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct RalphSettings {
    pub max_rounds: u32,
    pub max_handoff_chars: usize,
    pub max_result_chars: usize,
}

impl Default for RalphSettings {
    fn default() -> Self {
        Self {
            max_rounds: DEFAULT_RALPH_MAX_ROUNDS,
            max_handoff_chars: DEFAULT_MAX_HANDOFF_CHARS,
            max_result_chars: DEFAULT_MAX_RESULT_CHARS,
        }
    }
}

/// One round's inputs handed to the child runner.
#[derive(Debug, Clone)]
pub struct RalphRound {
    pub objective: String,
    pub round: u32,
    pub max_rounds: u32,
    pub prompt: String,
    pub previous_report: Option<RalphReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RalphRunStatus {
    Complete,
    Blocked,
    BudgetLimited,
    RoundFailed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct RalphRunResult {
    pub status: RalphRunStatus,
    pub rounds_started: u32,
    pub report: Option<RalphReport>,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub run_id: String,
    pub workflow_task_id: String,
}

/// The full prompt one fresh child sees. Parent conversation and prior child
/// sessions never appear here — only the immutable objective, round position,
/// workspace authority sentence and the previous structured handoff.
pub fn render_ralph_prompt(
    objective: &str,
    round: u32,
    max_rounds: u32,
    previous: Option<&RalphReport>,
) -> String {
    let handoff = match previous {
        Some(r) => serde_json::to_string_pretty(r).unwrap_or_else(|_| "{}".into()),
        None => "null (this is the first round)".to_string(),
    };
    format!(
        "You are one fresh worker in a Ralph loop. You have no prior conversation.\n\nObjective (immutable): {}\nRound: {}/{}\n\nThe shared workspace is the long-term memory across rounds: inspect files and tool output directly; treat what you observe as authoritative rather than assuming prior narration is current.\n\nPrevious round handoff (JSON, bounded):\n{}\n\nDo the next concrete piece of work toward the objective, verify it, then answer with ONLY a JSON object matching this schema and no extra keys:\n{{\"status\":\"continue|complete|blocked\",\"summary\":\"non-empty normalized text\",\"evidence\":[\"non-empty strings\"],\"nextSteps\":[\"non-empty strings\"],\"blocker\":\"empty unless blocked\"}}\nRules: continue needs nextSteps and an empty blocker; complete needs evidence, no nextSteps and an empty blocker; blocked needs a concrete blocker.",
        serde_json::to_string(objective).unwrap_or_else(|_| "\"\"".into()),
        round,
        max_rounds,
        handoff
    )
}

/// Parse and validate one child's structured report.
pub fn parse_report(raw: &str, max_chars: usize) -> Result<RalphReport, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Ralph child returned no structured round report".into());
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!(
            "Ralph round report exceeds maxHandoffChars ({max_chars})"
        ));
    }
    let report: RalphReport = serde_json::from_str(trimmed)
        .map_err(|e| format!("Ralph child returned no valid structured round report: {e}"))?;
    report.validate()?;
    let serialized = serde_json::to_string(&report).map_err(|e| e.to_string())?;
    if serialized.chars().count() > max_chars {
        return Err(format!(
            "Ralph serialized report exceeds maxHandoffChars ({max_chars})"
        ));
    }
    Ok(report)
}

/// Run the fixed Ralph loop in the foreground.
///
/// \`runner\` returns the child's raw output text; \`cancel\` is polled between
/// rounds. The loop persists a workflow run record (\`workflow: ralph-loop\`) and
/// a plan-ledger checklist whose items are the rounds actually started.
pub fn run_ralph(
    objective: &str,
    max_rounds: Option<u32>,
    settings: &RalphSettings,
    session_id: &str,
    runner: &mut dyn FnMut(&RalphRound) -> Result<String, String>,
    cancel: &dyn Fn() -> bool,
) -> Result<RalphRunResult, RalphError> {
    let objective_trimmed = objective.trim();
    if objective_trimmed.is_empty() {
        return Err(RalphError::new("RALPH_INVALID_ARGS", "objective must be non-empty"));
    }
    if objective_trimmed.chars().count() > MAX_OBJECTIVE_CHARS {
        return Err(RalphError::new(
            "RALPH_INVALID_ARGS",
            format!("objective must be at most {MAX_OBJECTIVE_CHARS} characters"),
        ));
    }
    let ceiling = settings.max_rounds.max(1);
    let cap = max_rounds.unwrap_or(ceiling);
    if cap == 0 || cap > ceiling {
        return Err(RalphError::new(
            "RALPH_INVALID_ARGS",
            format!("maxRounds must be between 1 and {ceiling}"),
        ));
    }
    // Never trust surrounding whitespace in the immutable objective.
    let objective = objective_trimmed.to_string();
    let run_id = new_id("wfrun");
    let task_id = format!("workflow:{run_id}");
    let mut run_record = WorkflowRunRecord {
        id: run_id.clone(),
        workflow: "ralph-loop".into(),
        description: "Fresh-agent loop toward one immutable objective".into(),
        status: RunStatus::Running,
        started_at_ms: now_ms(),
        ended_at_ms: None,
        agents_started: 0,
        result: None,
        error: None,
        error_code: None,
        steps: Vec::new(),
        phases: vec![PhaseRecord {
            title: "Fresh-agent rounds".into(),
            status: "running".into(),
        }],
        session_id: session_id.to_string(),
        task_id: task_id.clone(),
        background: false,
        reports: Vec::new(),
    };
    persist_run(&run_record).map_err(|e| RalphError::new(&e.code, e.message))?;

    let mut last_report: Option<RalphReport> = None;
    let mut rounds_started = 0u32;
    let mut terminal: RalphRunStatus = RalphRunStatus::BudgetLimited;
    let mut error: Option<String> = None;
    let mut error_code: Option<String> = None;

    for round in 1..=cap {
        if cancel() {
            terminal = RalphRunStatus::Cancelled;
            error = Some("ralph run was cancelled".into());
            error_code = Some("ABORTED".into());
            break;
        }
        rounds_started = round;
        let prompt = render_ralph_prompt(&objective, round, cap, last_report.as_ref());
        let ctx = RalphRound {
            objective: objective.clone(),
            round,
            max_rounds: cap,
            prompt: prompt.clone(),
            previous_report: last_report.clone(),
        };
        let started_at = now_ms();
        let child_result = runner(&ctx);
        let parsed = match child_result {
            Ok(text) => parse_report(&text, settings.max_handoff_chars),
            Err(e) => Err(format!("Ralph round {round} child failed: {e}")),
        };
        match parsed {
            Ok(report) => {
                last_report = Some(report.clone());
                run_record.reports.push(serde_json::to_value(&report).unwrap_or_default());
                run_record.steps.push(StepRecord {
                    id: format!("round-{round}"),
                    kind: "agent".into(),
                    phase: Some("Fresh-agent rounds".into()),
                    status: "completed".into(),
                    started_at_ms: started_at,
                    ended_at_ms: Some(now_ms()),
                    output: serde_json::to_value(&report).unwrap_or_default(),
                    error: None,
                    agents_started: 1,
                });
                run_record.agents_started += 1;
                match report.status {
                    RalphRoundStatus::Continue => continue,
                    RalphRoundStatus::Complete => {
                        terminal = RalphRunStatus::Complete;
                        break;
                    }
                    RalphRoundStatus::Blocked => {
                        terminal = RalphRunStatus::Blocked;
                        break;
                    }
                }
            }
            Err(msg) => {
                run_record.steps.push(StepRecord {
                    id: format!("round-{round}"),
                    kind: "agent".into(),
                    phase: Some("Fresh-agent rounds".into()),
                    status: "failed".into(),
                    started_at_ms: started_at,
                    ended_at_ms: Some(now_ms()),
                    output: serde_json::Value::Null,
                    error: Some(msg.clone()),
                    agents_started: 1,
                });
                run_record.agents_started += 1;
                terminal = RalphRunStatus::RoundFailed;
                error = Some(format!(
                    "Ralph round {round} failed: {msg}{}",
                    match &last_report {
                        Some(r) => format!(
                            " (last successful handoff: round {} — {})",
                            rounds_started.saturating_sub(1),
                            r.summary
                        ),
                        None => String::new(),
                    }
                ));
                error_code = Some("RALPH_ROUND_FAILED".into());
                break;
            }
        }
    }

    // Persist final record + plan ledger checklist.
    run_record.status = match terminal {
        RalphRunStatus::Complete => RunStatus::Completed,
        RalphRunStatus::Blocked | RalphRunStatus::BudgetLimited => RunStatus::Completed,
        RalphRunStatus::RoundFailed => RunStatus::Failed,
        RalphRunStatus::Cancelled => RunStatus::Cancelled,
    };
    run_record.ended_at_ms = Some(now_ms());
    run_record.result = Some(serde_json::json!({
        "status": terminal,
        "roundsStarted": rounds_started,
        "report": last_report,
    }));
    run_record.error = error.clone();
    run_record.error_code = error_code.clone();
    if let Some(phase) = run_record.phases.first_mut() {
        phase.status = match terminal {
            RalphRunStatus::RoundFailed | RalphRunStatus::Cancelled => "failed".into(),
            _ => "completed".into(),
        };
    }
    let _ = persist_run(&run_record);
    sync_plan_ledger(&run_record);

    Ok(RalphRunResult {
        status: terminal,
        rounds_started,
        report: last_report,
        error,
        error_code,
        run_id,
        workflow_task_id: task_id,
    })
}

/// Render the parent-facing terminal text, capped at \`maxResultChars\` with an
/// explicit truncation notice (never silently cut).
pub fn render_result_text(result: &RalphRunResult, max_result_chars: usize) -> String {
    let body = serde_json::to_string_pretty(&serde_json::json!({
        "status": result.status,
        "roundsStarted": result.rounds_started,
        "report": result.report,
    }))
    .unwrap_or_default();
    if body.chars().count() <= max_result_chars {
        body
    } else {
        let head: String = body.chars().take(max_result_chars).collect();
        format!("{head}\n…(truncated at {max_result_chars} chars)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::TEST_ENV_LOCK as ENV_LOCK;

    fn report(status: &str, summary: &str, evidence: Vec<&str>, next: Vec<&str>, blocker: &str) -> String {
        serde_json::json!({
            "status": status,
            "summary": summary,
            "evidence": evidence,
            "nextSteps": next,
            "blocker": blocker,
        })
        .to_string()
    }

    #[test]
    fn prompt_contains_only_objective_round_cap_and_previous_handoff() {
        let p = render_ralph_prompt("ship it", 2, 5, None);
        assert!(p.contains("\"ship it\""));
        assert!(p.contains("Round: 2/5"));
        assert!(p.contains("first round"));
        let prev = parse_report(
            &report("continue", "did A", vec!["file"], vec!["do B"], ""),
            DEFAULT_MAX_HANDOFF_CHARS,
        )
        .unwrap();
        let p2 = render_ralph_prompt("ship it", 3, 5, Some(&prev));
        assert!(p2.contains("did A"));
        assert!(!p2.contains("parent conversation history"));
    }

    #[test]
    fn report_validation_enforces_status_specific_rules_and_normalization() {
        assert!(parse_report(&report("continue", "ok", vec![], vec!["next"], ""), 1000).is_ok());
        assert!(parse_report(&report("continue", "ok", vec![], vec![], ""), 1000).is_err());
        assert!(parse_report(&report("continue", "ok", vec![], vec!["next"], "blocked"), 1000).is_err());
        assert!(parse_report(&report("complete", "done", vec!["test passed"], vec![], ""), 1000).is_ok());
        assert!(parse_report(&report("complete", "done", vec![], vec![], ""), 1000).is_err());
        assert!(parse_report(&report("blocked", "stuck", vec![], vec![], "missing key"), 1000).is_ok());
        assert!(parse_report(&report("blocked", "stuck", vec![], vec![], ""), 1000).is_err());
        // Normalized strings: leading/trailing whitespace rejected.
        assert!(parse_report(&report("continue", " ok", vec![], vec!["next"], ""), 1000).is_err());
        // Oversized serialized report rejected.
        let big = "x".repeat(200);
        assert!(parse_report(&report("continue", &big, vec![], vec!["next"], ""), 100).is_err());
        // Extra keys are rejected.
        let extra = r#"{"status":"complete","summary":"ok","evidence":["e"],"nextSteps":[],"blocker":"","extra":1}"#;
        assert!(parse_report(extra, 1000).is_err());
    }

    #[test]
    fn loop_completes_after_multiple_rounds_with_handoff_and_persists_run() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        let mut seen_prompts = Vec::new();
        let mut round_no = 0;
        let mut runner = |ctx: &RalphRound| -> Result<String, String> {
            round_no += 1;
            seen_prompts.push(ctx.prompt.clone());
            assert_eq!(ctx.round, round_no);
            match ctx.round {
                1 => Ok(report("continue", "did first", vec!["c1"], vec!["second"], "")),
                2 => Ok(report("complete", "all done", vec!["tests pass"], vec![], "")),
                _ => panic!("should have stopped"),
            }
        };
        let res = run_ralph("finish the task", Some(5), &RalphSettings::default(), "s1", &mut runner, &|| false).unwrap();
        assert_eq!(res.status, RalphRunStatus::Complete);
        assert_eq!(res.rounds_started, 2);
        assert_eq!(res.report.as_ref().unwrap().summary, "all done");
        assert!(seen_prompts[1].contains("did first"));
        let run = super::super::workflow::get_run(&res.run_id).unwrap().unwrap();
        assert_eq!(run.workflow, "ralph-loop");
        assert_eq!(run.reports.len(), 2);
        let plan = crate::plan_ledger::list_for(&res.workflow_task_id);
        assert_eq!(plan.items.len(), 2);
        assert!(plan.items.iter().all(|i| i.status == crate::plan_ledger::TodoStatus::Completed));
    }

    #[test]
    fn blocked_budget_limited_round_failed_and_cancelled_are_honest() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        // blocked
        let mut runner = |_c: &RalphRound| Ok(report("blocked", "need credential", vec![], vec![], "missing API key"));
        let res = run_ralph("o", Some(3), &RalphSettings::default(), "s1", &mut runner, &|| false).unwrap();
        assert_eq!(res.status, RalphRunStatus::Blocked);
        assert_eq!(res.rounds_started, 1);
        // budget-limited after 2 continue rounds
        let mut runner = |_c: &RalphRound| Ok(report("continue", "step", vec![], vec!["more"], ""));
        let res = run_ralph("o", Some(2), &RalphSettings::default(), "s1", &mut runner, &|| false).unwrap();
        assert_eq!(res.status, RalphRunStatus::BudgetLimited);
        assert_eq!(res.rounds_started, 2);
        // round failure keeps the last successful handoff
        let mut n = 0;
        let mut runner = |c: &RalphRound| -> Result<String, String> {
            n += 1;
            if c.round == 1 {
                Ok(report("continue", "first ok", vec![], vec!["next"], ""))
            } else {
                Ok("not json".into())
            }
        };
        let res = run_ralph("o", Some(4), &RalphSettings::default(), "s1", &mut runner, &|| false).unwrap();
        assert_eq!(res.status, RalphRunStatus::RoundFailed);
        assert_eq!(res.error_code.as_deref(), Some("RALPH_ROUND_FAILED"));
        assert_eq!(res.report.as_ref().unwrap().summary, "first ok");
        assert!(res.error.unwrap().contains("last successful handoff"));
        // cancellation
        let mut runner = |_c: &RalphRound| Ok(report("continue", "step", vec![], vec!["more"], ""));
        let res = run_ralph("o", Some(3), &RalphSettings::default(), "s1", &mut runner, &|| true).unwrap();
        assert_eq!(res.status, RalphRunStatus::Cancelled);
        assert_eq!(res.rounds_started, 0);
    }

    #[test]
    fn max_rounds_override_is_capped_by_configuration() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let settings = RalphSettings { max_rounds: 3, ..Default::default() };
        let mut runner = |_c: &RalphRound| Ok(report("complete", "done", vec!["e"], vec![], ""));
        let err = run_ralph("o", Some(4), &settings, "s1", &mut runner, &|| false).unwrap_err();
        assert_eq!(err.code, "RALPH_INVALID_ARGS");
        let err = run_ralph("   ", None, &settings, "s1", &mut runner, &|| false).unwrap_err();
        assert_eq!(err.code, "RALPH_INVALID_ARGS");
        let ok = run_ralph("o", None, &settings, "s1", &mut runner, &|| false).unwrap();
        assert_eq!(ok.status, RalphRunStatus::Complete);
    }
}
