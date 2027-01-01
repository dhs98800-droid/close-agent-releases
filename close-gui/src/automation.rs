//! v3.1.2 — automation runtime wiring for the desktop server and CLI.
//!
//! Connects the durable stores in close_core::automation to the real runtime:
//!
//! * schedule due scan -> AgentCommand::Chat in the target session + bg_jobs row;
//! * goal continuation -> one admitted round after a completed turn;
//! * workflow/ralph host -> fresh Agent runs over the shared tool registry;
//! * background workflow runs -> bg_jobs registration/settlement;
//! * webhook actions -> session creation / chat / workflow / goal.

use std::cell::Cell;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use close_core::automation::goal::{self, GoalPhase};
use close_core::automation::schedule::{self, DeliveryReceipt, ScheduleRecord};
use close_core::automation::webhook::{self, WebhookAction, WebhookDispatch, WebhookError, WebhookExecutor};
use close_core::automation::workflow::{
    self, AgentCall, RunOptions, RunStatus, WorkflowHost, WorkflowJobSink,
};
use close_core::automation::{now_ms, subdir};
use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;

use crate::db::BgJobInsert;
use crate::dto::AgentMode;
use crate::state::{AgentCommand, ServerState};

fn job_cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".into())
}

/// v4.0.0 (P1-5): the working directory for a workflow/ralph/automation run:
/// the session's recorded cwd (session_meta), else the configured workspace
/// ([tools] allowed_dirs.first()), else the process cwd. A Finder-launched app
/// has a process cwd of "/", so current_dir() is only the last resort.
pub fn session_workspace(state: &Arc<ServerState>, session: Option<&str>) -> String {
    if let Some(sid) = session.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(Some(cwd)) = state.db.session_cwd(sid) {
            if !cwd.trim().is_empty() {
                return cwd;
            }
        }
    }
    let cfg = close_core::config::Config::load_auto();
    if let Some(dir) = cfg.tools.allowed_dirs.first().filter(|p| !p.as_os_str().is_empty()) {
        let p = dir.clone();
        let p = if p.is_relative() {
            std::env::current_dir().map(|d| d.join(&p)).unwrap_or(p)
        } else {
            p
        };
        if !p.as_os_str().is_empty() {
            return p.to_string_lossy().to_string();
        }
    }
    job_cwd()
}

// ---------------------------------------------------------------------------
// Workflow host: fresh Agent + shared tool registry
// ---------------------------------------------------------------------------

/// The real workflow host. Agent steps run a FRESH Agent (no parent transcript)
/// over the shared tool registry; tool steps invoke the registered tool by name.
pub struct RuntimeWorkflowHost {
    pub providers: Arc<ProviderRegistry>,
    pub tools: Arc<parking_lot::RwLock<ToolRegistry>>,
    pub provider_id: String,
}

thread_local! {
    static AGENT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

impl WorkflowHost for RuntimeWorkflowHost {
    fn run_agent(&self, call: &AgentCall) -> Result<String, String> {
        let depth = AGENT_DEPTH.with(|d| d.get());
        if depth >= 2 {
            return Err("workflow agent recursion depth exceeded".into());
        }
        let cfg = close_core::config::Config::load_auto();
        let pid = if !self.provider_id.is_empty() && self.providers.get(&self.provider_id).is_some() {
            self.provider_id.clone()
        } else {
            let active = cfg.model.as_ref().and_then(|m| m.active_profile.clone());
            match active.filter(|a| self.providers.get(a).is_some()) {
                Some(a) => a,
                None => self
                    .providers
                    .ids()
                    .first()
                    .cloned()
                    .ok_or_else(|| "no model provider is configured".to_string())?,
            }
        };
        if self.providers.get(&pid).is_none() {
            return Err(format!("provider {pid} is not available"));
        }
        let task_id = uuid::Uuid::new_v4().to_string();
        let prev_session = close_core::automation::current_session();
        let prev_agent = close_core::automation::current_agent_name();
        close_core::automation::set_current_session(&call.session_id);
        close_core::automation::set_current_agent(&format!(
            "workflow-{}",
            call.step_id.replace('#', "-")
        ));
        AGENT_DEPTH.with(|d| d.set(depth + 1));
        let _inherit = close_core::tools::spawn_agent::ProviderInherit::install(
            self.providers.clone(),
            pid.clone(),
        );
        // v4.0.4: shared Config→AgentConfig mapper (max_tokens, temperature,
        // wire/window, reasoning, media caps, approval/judge policy, limits).
        // The workflow's own 24-step budget stays the default when the user
        // did not configure [model].max_steps.
        let mut ac = close_core::agent::AgentConfig::default();
        ac.apply_config(&cfg);
        ac.max_steps = match cfg.model.as_ref().and_then(|m| m.max_steps) {
            Some(n) => n as usize,
            None => 24,
        };
        ac.provider_id = pid;
        ac.cwd = call.cwd.clone();
        ac.task_id = task_id;
        ac.session_id = call.session_id.clone();
        ac.journal_enabled = true;
        let agent = close_core::agent::Agent::new(
            self.providers.clone(),
            self.tools.clone(),
            ac,
        )
        .with_compaction_engine(std::sync::Arc::new(cfg.compaction_engine()));
        let outcome = agent.run(&call.prompt);
        AGENT_DEPTH.with(|d| d.set(depth));
        close_core::automation::set_current_session(&prev_session);
        close_core::automation::set_current_agent(&prev_agent);
        match outcome {
            Ok(o) if o.cancelled => Err("workflow agent was cancelled".into()),
            Ok(o) => Ok(o.answer),
            Err(e) => Err(e.to_string()),
        }
    }

    fn run_tool(&self, name: &str, args: &serde_json::Value, cwd: &str) -> Result<String, String> {
        self.run_tool_guarded(name, args, cwd)
    }

    /// v4.0.0 (P0-1): shell steps run through the SAME guarded registry
    /// pipeline as any other tool call (run_shell -> guard deny/ask, approval,
    /// intercept, sandbox::command confinement, journal pre-image). A workflow
    /// can no longer spawn an unguarded shell behind the tool surface's back.
    fn run_shell(&self, command: &str, cwd: &str) -> Result<String, String> {
        let args = serde_json::json!({ "command": command, "dir": cwd });
        self.run_tool_guarded("run_shell", &args, cwd)
    }

    /// v4.0.0 (N6): feed `{{steps.<id>}}` with the structured raw stdout
    /// captured out of band by run_shell (private token argument), never by
    /// parsing the guarded envelope text. The envelope stays as the step's
    /// recorded output.
    fn run_shell_capture(
        &self,
        command: &str,
        cwd: &str,
    ) -> Result<close_core::automation::workflow::ShellCapture, String> {
        let token = format!("wfcap-{}", uuid::Uuid::new_v4().simple());
        let args = serde_json::json!({
            "command": command,
            "dir": cwd,
            "_workflow_stdout_capture": token,
        });
        let result = self.run_tool_guarded("run_shell", &args, cwd);
        // Always consume the capture slot, including the failure path, so a
        // failed shell step cannot leave a stale token entry behind.
        let captured = close_core::tools::run_shell::take_captured_stdout(&token);
        let output = result?;
        let stdout = captured.unwrap_or_else(|| output.clone());
        Ok(close_core::automation::workflow::ShellCapture { output, stdout })
    }
}

impl RuntimeWorkflowHost {
    /// Run one workflow tool/shell step through the full guarded pipeline:
    /// registry guard rules (allow/deny/ask), approval card (fail-closed when
    /// no channel exists), intercept gate and the registry execution contract.
    fn run_tool_guarded(&self, name: &str, args: &serde_json::Value, cwd: &str) -> Result<String, String> {
        use close_core::approval;
        use close_core::intercept::{self, Gate, GatePolicy, GateState};
        use close_core::tool::TOOL_ERROR_PREFIX;
        let call_ctx = close_core::sandbox_policy::current_call_context().unwrap_or_default();
        let session_id = call_ctx.session_id.unwrap_or_default();
        let cwd_abs = {
            let p = std::path::PathBuf::from(cwd);
            if p.is_relative() {
                std::env::current_dir().map(|d| d.join(&p)).unwrap_or(p)
            } else {
                p
            }
            .to_string_lossy()
            .to_string()
        };
        let call_id = format!("wf-tool-{}", uuid::Uuid::new_v4().simple());
        let task_id = {
            let t = close_core::journal::current_task();
            if t.trim().is_empty() {
                call_id.clone()
            } else {
                t
            }
        };
        let args_json = serde_json::to_string(args).unwrap_or_default();
        let _call_ctx_guard = close_core::sandbox_policy::CallContextGuard::install(
            close_core::sandbox_policy::CallContext {
                session_id: if session_id.is_empty() { None } else { Some(session_id.clone()) },
                cwd: Some(cwd_abs.clone()),
                call_id: Some(call_id.clone()),
                args_json: Some(args_json.clone()),
            },
        );
        let _cwd_guard = close_core::tools::use_skill::ToolCwdGuard::install(
            std::path::PathBuf::from(&cwd_abs),
        );
        let _plan_scope = close_core::plan_ledger::TaskScope::install(&task_id);
        let _tool_ctx = close_core::tool_ctx::enter(close_core::tool_ctx::ToolExecCtx {
            owner_id: if session_id.is_empty() { task_id.clone() } else { session_id.clone() },
            session_id: session_id.clone(),
            task_id: task_id.clone(),
            turn: 0,
            cwd: std::path::PathBuf::from(&cwd_abs),
            read_only: false,
            call_id: call_id.clone(),
            nested: None,
            registry: Some(self.tools.clone()),
        });
        let cfg = close_core::config::Config::load_auto();
        let guard = { self.tools.read().guard_decision(name, args) };
        match guard {
            Some(close_core::tool_pipeline::GuardDecision::Deny { reason, code }) => {
                return Err(format!("{TOOL_ERROR_PREFIX}[guard {code}] {reason}"));
            }
            Some(close_core::tool_pipeline::GuardDecision::Ask { reason }) => {
                let secs = approval::timeout_secs(cfg.tools.approval_timeout_secs);
                let now = approval::now_secs();
                let view = approval::ApprovalView {
                    approval_id: approval::new_id(),
                    task_id: task_id.clone(),
                    session_id: session_id.clone(),
                    tool_call_id: call_id.clone(),
                    tool: name.to_string(),
                    args_json: close_core::approval::bounded_args_json(&args_json),
                    args_summary: reason.chars().take(160).collect(),
                    preview: close_core::confirm::preview_for(name, args, &cwd_abs),
                    risk_class: Some("guard_ask".to_string()),
                    risk_explanation: close_core::safety::risk_explanation("guard_ask").to_string(),
                    expires_at: now.saturating_add(secs),
                    expires_at_iso: approval::iso8601(now.saturating_add(secs)),
                };
                match approval::request(view, std::time::Duration::from_secs(secs), None) {
                    approval::Decision::Approve => {}
                    approval::Decision::Deny => {
                        return Err(format!(
                            "{TOOL_ERROR_PREFIX}[guard_ask APPROVAL_REJECTED] the user rejected tool \"{name}\" (tool guard ask rule: {reason})"
                        ));
                    }
                    approval::Decision::Cancelled => {
                        return Err(format!(
                            "{TOOL_ERROR_PREFIX}[guard_ask APPROVAL_CANCELLED] approval for tool \"{name}\" was cancelled"
                        ));
                    }
                    approval::Decision::Timeout => {
                        return Err(format!(
                            "{TOOL_ERROR_PREFIX}[guard_ask APPROVAL_TIMEOUT] approval for tool \"{name}\" timed out; the call did NOT run"
                        ));
                    }
                    approval::Decision::Unavailable => {
                        return Err(format!(
                            "{TOOL_ERROR_PREFIX}[guard_ask APPROVAL_UNAVAILABLE] tool \"{name}\" requires approval, but no approval channel is available"
                        ));
                    }
                }
            }
            Some(close_core::tool_pipeline::GuardDecision::Allow) => {}
            None => {
                let mode = intercept::InterceptMode::resolve(&cfg.tools.intercept);
                if mode != intercept::InterceptMode::Off {
                    let pid = if !self.provider_id.is_empty()
                        && self.providers.get(&self.provider_id).is_some()
                    {
                        self.provider_id.clone()
                    } else {
                        cfg.model
                            .as_ref()
                            .and_then(|m| m.active_profile.clone())
                            .filter(|a| self.providers.get(a).is_some())
                            .or_else(|| self.providers.ids().first().cloned())
                            .unwrap_or_default()
                    };
                    let mut gate_state = GateState::default();
                    let gate_policy = GatePolicy {
                        mode,
                        judge_enabled: cfg.tools.judge_enabled,
                        provider_id: &pid,
                        bg_scope: false,
                        auto_approve: false,
                        cwd: &cwd_abs,
                        providers: &self.providers,
                        approval_timeout_secs: cfg.tools.approval_timeout_secs,
                        judge_timeout_ms: cfg.tools.judge_timeout_ms,
                        task_id: &task_id,
                        session_id: &session_id,
                        tool_call_id: &call_id,
                        cancel: None,
                    };
                    if let Gate::Answer { result, .. } =
                        intercept::decide(&gate_policy, name, args, &args_json, &mut gate_state)
                    {
                        return Err(result);
                    }
                }
            }
        }
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        match close_core::tool::execute_via_arc(&self.tools, name, args.clone(), &call_id, &noop) {
            Ok(res) if res.success => Ok(res.output),
            Ok(res) => Err(res.output),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Install the global workflow host and the bg_jobs-backed run sink. Called by
/// the shared tool surface so the GUI, CLI and TUI all get a real runner.
pub fn install_workflow_runtime(
    state: Arc<ServerState>,
    providers: Arc<ProviderRegistry>,
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
) {
    let host = Arc::new(RuntimeWorkflowHost {
        providers,
        tools,
        provider_id: String::new(),
    });
    workflow::set_global_host(Some(host));
    workflow::set_job_sink(Some(Arc::new(DbWorkflowJobSink { state })));
}

struct DbWorkflowJobSink {
    state: Arc<ServerState>,
}

impl WorkflowJobSink for DbWorkflowJobSink {
    fn register(&self, run_id: &str, workflow_name: &str, session_id: &str) -> Result<String, String> {
        let id = format!("wf-{}", uuid::Uuid::new_v4().simple());
        let ts = crate::now_iso();
        let insert = BgJobInsert {
            id: id.clone(),
            session_id: session_id.to_string(),
            task_id: Some(format!("workflow:{workflow_name}")),
            parent_job_id: None,
            depth: 0,
            kind: "workflow".into(),
            tool: Some("workflow".into()),
            args_json: Some(
                serde_json::json!({"workflow": workflow_name, "runId": run_id}).to_string(),
            ),
            prompt: Some(format!("workflow {workflow_name}")),
            started_at: ts.clone(),
            deadline_at: None,
            on_finish: "silent".into(),
            on_deadline: "report".into(),
            wake_prompt: None,
            output_path: None,
            read_only: false,
            cwd: Some(session_workspace(&self.state, Some(session_id))),
        };
        let _ = self.state.db.bg_insert_job(&insert, None);
        let _ = self.state.db.bg_mark_running(&id, &ts);
        Ok(id)
    }

    fn finish(&self, job_id: &str, _run_id: &str, ok: bool, summary: &str) {
        let ts = crate::now_iso();
        let short: String = summary.chars().take(400).collect();
        let _ = self.state.db.bg_set_terminal_if_active(
            job_id,
            if ok { "succeeded" } else { "failed" },
            Some(if ok { 0 } else { 1 }),
            &ts,
            Some(&short),
            None,
        );
    }
}

// ---------------------------------------------------------------------------
// Schedule delivery
// ---------------------------------------------------------------------------

/// Deliver one due occurrence into the runtime. Returns Err when the target is
/// missing or busy so the task stays due and the next tick retries.
pub fn deliver_schedule(
    state: &Arc<ServerState>,
    task: &ScheduleRecord,
    target_session: &str,
    new_session: bool,
    occurrence_ms: i64,
) -> Result<(), String> {
    let ts = crate::now_iso();
    if new_session {
        let title: String = format!("⏰ {}", task.title.chars().take(60).collect::<String>());
        state
            .db
            .create_session(target_session, &title, &ts)
            .map_err(|e| format!("cannot create target session: {e}"))?;
    } else if !state.db.session_exists(target_session).unwrap_or(false) {
        return Err(format!("target session {target_session} does not exist"));
    }
    if state.turn_running(target_session) {
        return Err("target session is busy; delivery will retry".into());
    }
    let job_id = format!("sched-{}", uuid::Uuid::new_v4().simple());
    let insert = BgJobInsert {
        id: job_id.clone(),
        session_id: target_session.to_string(),
        task_id: Some(format!("schedule:{}", task.id)),
        parent_job_id: None,
        depth: 0,
        kind: "schedule".into(),
        tool: Some("schedule".into()),
        args_json: Some(
            serde_json::json!({
                "taskId": task.id,
                "title": task.title,
                "scheduledAtMs": occurrence_ms,
            })
            .to_string(),
        ),
        prompt: Some(task.prompt.clone()),
        started_at: ts.clone(),
        deadline_at: None,
        on_finish: "silent".into(),
        on_deadline: "report".into(),
        wake_prompt: None,
        output_path: None,
        read_only: false,
        cwd: Some(job_cwd()),
    };
    let _ = state.db.bg_insert_job(&insert, None);
    let _ = state.db.bg_mark_running(&job_id, &ts);
    let task_id = uuid::Uuid::new_v4().to_string();
    let cmd = AgentCommand::Chat {
        task_id: task_id.clone(),
        session_id: target_session.to_string(),
        input: task.prompt.clone(),
        mode: AgentMode::Do,
        attachments: Vec::new(),
        already_persisted: false,
    };
    match state.command_tx.send(cmd) {
        Ok(()) => {
            let _ = state.db.bg_set_terminal_if_active(
                &job_id,
                "succeeded",
                Some(0),
                &ts,
                Some(&format!("scheduled occurrence delivered to {target_session}")),
                None,
            );
            Ok(())
        }
        Err(_) => {
            let _ = state.db.bg_set_terminal_if_active(
                &job_id,
                "failed",
                Some(1),
                &ts,
                Some("runtime worker unavailable"),
                None,
            );
            Err("runtime worker unavailable".into())
        }
    }
}

/// One deterministic due scan (the worker calls this every tick; tests call it
/// directly). Returns the receipts accepted in this scan.
pub fn run_schedule_tick(state: &Arc<ServerState>) -> Vec<DeliveryReceipt> {
    let mut deliver = |task: &ScheduleRecord, target: &str, new: bool, occ: i64| {
        deliver_schedule(state, task, target, new, occ)
    };
    match schedule::tick_at(now_ms(), &mut deliver) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(code = %e.code, error = %e.message, "schedule tick failed");
            Vec::new()
        }
    }
}

/// Background scheduler thread (started by the server boot path).
pub fn spawn_schedule_worker(state: Arc<ServerState>) {
    let _ = std::thread::Builder::new()
        .name("close-schedule".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = run_schedule_tick(&state);
        });
}

/// Run one task now (the UI/CLI Run now action).
pub fn run_schedule_task_now(state: &Arc<ServerState>, id: &str) -> Result<ScheduleRecord, schedule::ScheduleError> {
    let mut deliver = |task: &ScheduleRecord, target: &str, new: bool, occ: i64| {
        deliver_schedule(state, task, target, new, occ)
    };
    schedule::run_now_at(id, now_ms(), &mut deliver)
}

// ---------------------------------------------------------------------------
// Goal continuation
// ---------------------------------------------------------------------------

/// After a completed turn, admit and queue the next goal round when the session
/// has an active, armed goal. Returns true when a round was queued.
pub fn maybe_continue_goal(state: &Arc<ServerState>, session: &str) -> bool {
    let current = match goal::get(session) {
        Ok(Some(g)) => g,
        _ => return false,
    };
    if current.phase != GoalPhase::Active || !goal::is_armed(&current.id) {
        return false;
    }
    if current.rounds_started >= current.max_goal_rounds {
        let _ = goal::block(
            session,
            &current.id,
            current.revision,
            "round-limit",
            &format!(
                "Goal reached its configured limit of {} rounds.",
                current.max_goal_rounds
            ),
        );
        return false;
    }
    match goal::admit_round(session) {
        Ok(Some(round)) => {
            let cmd = AgentCommand::Chat {
                task_id: round.task_id.clone(),
                session_id: session.to_string(),
                input: round.prompt.clone(),
                mode: AgentMode::Do,
                attachments: Vec::new(),
                already_persisted: false,
            };
            if state.command_tx.send(cmd).is_ok() {
                true
            } else {
                // Queue failure blocks the goal honestly instead of spinning.
                let latest = goal::get(session).ok().flatten();
                if let Some(l) = latest {
                    let _ = goal::block(
                        session,
                        &l.id,
                        l.revision,
                        "queue-failed",
                        &format!("Could not queue goal round {}: runtime worker unavailable", round.round),
                    );
                }
                false
            }
        }
        Ok(None) => {
            // An active, armed goal that admits nothing is at its round limit.
            let latest = goal::get(session).ok().flatten();
            if let Some(l) = latest {
                if l.phase == GoalPhase::Active && l.rounds_started >= l.max_goal_rounds {
                    let _ = goal::block(
                        session,
                        &l.id,
                        l.revision,
                        "round-limit",
                        &format!("Goal reached its configured limit of {} rounds.", l.max_goal_rounds),
                    );
                }
            }
            false
        }
        Err(e) => {
            tracing::warn!(error = %e, "goal round admission failed");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Webhook executor + helpers
// ---------------------------------------------------------------------------

/// Create a new conversation and start its first turn (used by schedule
/// new_once/new targets and webhook create_session actions).
fn record_webhook_job(state: &Arc<ServerState>, session: &str, prompt: &str, ok: bool, summary: &str) {
    let id = format!("wh-{}", uuid::Uuid::new_v4().simple());
    let ts = crate::now_iso();
    let insert = BgJobInsert {
        id: id.clone(),
        session_id: session.to_string(),
        task_id: Some("webhook:action".to_string()),
        parent_job_id: None,
        depth: 0,
        kind: "webhook".into(),
        tool: Some("webhook".into()),
        args_json: Some(serde_json::json!({"source": "webhook"}).to_string()),
        prompt: Some(prompt.to_string()),
        started_at: ts.clone(),
        deadline_at: None,
        on_finish: "silent".into(),
        on_deadline: "report".into(),
        wake_prompt: None,
        output_path: None,
        read_only: false,
        cwd: Some(job_cwd()),
    };
    let _ = state.db.bg_insert_job(&insert, None);
    let _ = state.db.bg_mark_running(&id, &ts);
    let short: String = summary.chars().take(400).collect();
    let _ = state.db.bg_set_terminal_if_active(
        &id,
        if ok { "succeeded" } else { "failed" },
        Some(if ok { 0 } else { 1 }),
        &ts,
        Some(&short),
        None,
    );
}

pub fn create_session_and_chat(state: &Arc<ServerState>, title: &str, prompt: &str) -> Result<String, String> {
    let sid = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    state
        .db
        .create_session(&sid, title, &ts)
        .map_err(|e| format!("cannot create session: {e}"))?;
    record_webhook_job(state, &sid, prompt, true, &format!("webhook opened session {sid}"));
    let task_id = uuid::Uuid::new_v4().to_string();
    state
        .command_tx
        .send(AgentCommand::Chat {
            task_id,
            session_id: sid.clone(),
            input: prompt.to_string(),
            mode: AgentMode::Do,
            attachments: Vec::new(),
            already_persisted: false,
        })
        .map_err(|_| "runtime worker unavailable".to_string())?;
    Ok(sid)
}

/// Send a message into an existing conversation.
pub fn chat_in_session(state: &Arc<ServerState>, session: &str, prompt: &str) -> Result<String, String> {
    if !state.db.session_exists(session).unwrap_or(false) {
        return Err(format!("session {session} does not exist"));
    }
    if state.turn_running(session) {
        return Err(format!("session {session} is busy"));
    }
    record_webhook_job(state, session, prompt, true, &format!("webhook delivered chat to {session}"));
    let task_id = uuid::Uuid::new_v4().to_string();
    state
        .command_tx
        .send(AgentCommand::Chat {
            task_id: task_id.clone(),
            session_id: session.to_string(),
            input: prompt.to_string(),
            mode: AgentMode::Do,
            attachments: Vec::new(),
            already_persisted: false,
        })
        .map_err(|_| "runtime worker unavailable".to_string())?;
    Ok(task_id)
}

pub struct ServerWebhookExecutor {
    pub state: Arc<ServerState>,
}

impl WebhookExecutor for ServerWebhookExecutor {
    fn create_session(&self, title: &str, prompt: &str) -> Result<String, String> {
        create_session_and_chat(&self.state, title, prompt)
    }
    fn chat(&self, session_id: &str, prompt: &str) -> Result<String, String> {
        chat_in_session(&self.state, session_id, prompt)
    }
    fn run_workflow(&self, name: &str, args: &serde_json::Value) -> Result<serde_json::Value, String> {
        let def = workflow::get_definition(name)
            .map_err(|e| e.message)?
            .ok_or_else(|| format!("workflow definition {name:?} not found"))?;
        let host = workflow::global_host().ok_or_else(|| "workflow host is not installed".to_string())?;
        let opts = RunOptions {
            session_id: String::new(),
            cwd: session_workspace(&self.state, None),
            max_agents: None,
            background: false,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let rec = workflow::execute_definition(&def, args, &opts, host.as_ref())
            .map_err(|e| e.message)?;
        if rec.status == RunStatus::Completed {
            Ok(serde_json::json!({
                "status": "completed",
                "runId": rec.id,
                "agentsStarted": rec.agents_started,
                "result": rec.result.unwrap_or(serde_json::Value::Null),
            }))
        } else {
            Err(rec
                .error
                .unwrap_or_else(|| format!("workflow settled {:?}", rec.status)))
        }
    }
    fn set_goal(&self, session_id: &str, objective: &str, max_rounds: Option<u32>) -> Result<serde_json::Value, String> {
        let g = goal::create(session_id, objective, max_rounds).map_err(|e| e.message)?;
        Ok(g.view_value())
    }
}

/// Dispatch a webhook delivery through the real server executor.
pub fn dispatch_webhook_http(
    state: &Arc<ServerState>,
    rule_id: &str,
    event: &str,
    raw_body: &[u8],
    signature: &str,
) -> Result<WebhookDispatch, WebhookError> {
    let exec = ServerWebhookExecutor { state: state.clone() };
    webhook::dispatch_with_executor(rule_id, None, event, raw_body, signature, now_ms(), &exec)
}

/// Self-test a rule through the real server executor.
pub fn test_webhook_rule(state: &Arc<ServerState>, rule_id: &str) -> Result<WebhookDispatch, WebhookError> {
    let exec = ServerWebhookExecutor { state: state.clone() };
    webhook::test_rule(rule_id, &exec)
}

/// Create a rule through the GUI/CLI form helper (action parsed from JSON).
pub fn action_from_json(v: &serde_json::Value) -> Result<WebhookAction, String> {
    serde_json::from_value(v.clone()).map_err(|e| format!("invalid webhook action: {e}"))
}

/// Startup housekeeping: mark orphaned workflow runs failed and provide the
/// webhook directory (created lazily by the stores).
pub fn startup_recover() {
    match workflow::recover_orphaned_runs() {
        Ok(n) if n > 0 => tracing::warn!(runs = n, "recovered orphaned workflow runs after restart"),
        _ => {}
    }
    let _ = subdir("webhooks");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_json_parses_all_five_actions() {
        let a = action_from_json(&serde_json::json!({"kind":"notify","title":"t","message":"m"})).unwrap();
        assert!(matches!(a, WebhookAction::Notify { .. }));
        let b = action_from_json(&serde_json::json!({"kind":"chat","session_id":"s","prompt":"p"})).unwrap();
        assert!(matches!(b, WebhookAction::Chat { .. }));
        let c = action_from_json(&serde_json::json!({"kind":"create_session","title":"t","prompt":"p"})).unwrap();
        assert!(matches!(c, WebhookAction::CreateSession { .. }));
        assert!(action_from_json(&serde_json::json!({"kind":"goal","objective":"o"})).is_ok());
        assert!(action_from_json(&serde_json::json!({"kind":"workflow","name":"w"})).is_ok());
        assert!(action_from_json(&serde_json::json!({"kind":"bogus"})).is_err());
    }
}
