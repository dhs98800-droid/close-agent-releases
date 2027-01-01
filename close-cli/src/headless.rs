//! Shared headless turn engine (v3.2).
//!
//! One implementation of "run one turn against the configured provider with
//! the shared tool surface and durable SQLite transcript" used by `close ask`,
//! `close serve`, `close sdk`, `close acp` and the Python/TS SDK testdrivers.
//! Keeping one engine is what makes the CLI, daemon, SDK and ACP see the same
//! persistence, cancel semantics and structured-output validation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use close_core::agent::{Agent, AgentConfig, AgentOutcome};
use close_core::config::{Config, ModelProfile};
use close_core::provider::{ChatMessage, ProviderRegistry};
use close_gui::db::Db;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;

/// Per-run provider overrides (`close ask --wire/--base-url/--model`).
#[derive(Clone, Debug, Default)]
pub struct ProviderOverrides {
    pub wire: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
}

impl ProviderOverrides {
    pub fn apply(&self, p: &mut ModelProfile) {
        if let Some(w) = &self.wire {
            p.wire_api = w.clone();
        }
        if let Some(b) = &self.base_url {
            p.base_url = b.clone();
        }
        if let Some(m) = &self.model {
            p.model = m.clone();
        }
    }
}

pub fn synthetic_profile(
    name: &str,
    vendor: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    wire_api: &str,
    vision: bool,
    video: bool,
    audio: bool,
) -> ModelProfile {
    ModelProfile {
        name: name.to_string(),
        vendor: vendor.to_string(),
        base_url: base_url.to_string(),
        api_key: api_key.to_string(),
        api_key_ref: None,
        model: model.to_string(),
        vision,
        video,
        audio,
        reasoning: close_core::config::ReasoningMode::Auto,
        effort: close_core::config::ReasoningEffort::High,
        context_window: 0,
        thinking_wire: String::new(),
        wire_api: wire_api.to_string(),
        ..Default::default()
    }
}

/// Register the provider this run should use and return its registry id.
///
/// Resolution order (unchanged from 1.0.117): explicit id (`[[profiles]]`
/// then `[[providers]]`) → `[model]` → first profile → first provider →
/// mock. `--provider mock` is an explicit request for the mock.
pub fn select_provider(
    cfg: &Config,
    providers: &Arc<ProviderRegistry>,
    preferred_id: Option<&str>,
    ov: &ProviderOverrides,
) -> anyhow::Result<String> {
    use close_core::provider::MockProvider;
    use close_core::providers::build_provider_with;

    if preferred_id == Some("mock") {
        providers.register(MockProvider::new("mock", "mock-model", "[Mock] No provider configured."));
        return Ok("mock".to_string());
    }

    let timeout = cfg.tools.timeout_secs.max(60) as u64;

    if let Some(pid) = preferred_id {
        let mut prof = if let Some(p) = cfg.profiles.iter().find(|p| p.name == pid) {
            p.clone()
        } else if let Some(pc) = cfg.providers.iter().find(|p| p.id == pid) {
            synthetic_profile(
                &pc.id,
                "custom",
                &pc.base_url,
                pc.api_key.as_deref().unwrap_or(""),
                &pc.model,
                &pc.wire_api,
                false,
                false,
                false,
            )
        } else if pid == "user-model" && cfg.model.is_some() {
            // Legacy [model] pseudo-profile selected explicitly (ACP/SDK).
            let m = cfg.model.as_ref().unwrap();
            let mut s = synthetic_profile(
                "user-model",
                &m.provider,
                &m.base_url,
                &m.api_key,
                &m.model_name,
                &m.wire_api,
                m.vision_enabled,
                m.video_enabled,
                m.audio_enabled,
            );
            s.api_key_ref = m.api_key_ref.clone();
            s
        } else {
            anyhow::bail!("provider '{pid}' not found (checked [[profiles]] and [[providers]])");
        };
        let mut max_retries = 3;
        if let Some(pc) = cfg.providers.iter().find(|p| p.id == pid) {
            prof.api_key_ref = pc.api_key_ref.clone();
            max_retries = pc.max_retries;
        }
        let thinking_wire = if pid == "user-model" {
            if let Some(m) = cfg.model.as_ref() {
                max_retries = m.max_retries;
                cfg.thinking_wire_for_legacy(&m.provider, &m.base_url, &m.model_name)
            } else {
                String::new()
            }
        } else {
            cfg.thinking_wire_for_profile(&prof)
        };
        ov.apply(&mut prof);
        let built = build_provider_with(Some(cfg), &prof, pid.to_string(), timeout, max_retries, None, true, &thinking_wire)?;
        providers.register_boxed(built);
        return Ok(pid.to_string());
    }

    // v4.0.4: the active profile wins over the legacy [model] section, the
    // same precedence the GUI/TUI use. Settings saves the chosen model into
    // [[profiles]] + [model].active_profile and does NOT rewrite [model], so
    // reading [model] first silently ran the old endpoint in CLI/serve/SDK.
    if let Some(profile) = cfg.active_profile_ref() {
        let mut prof = profile.clone();
        ov.apply(&mut prof);
        let id = prof.name.clone();
        let thinking_wire = cfg.thinking_wire_for_profile(&prof);
        let built = build_provider_with(Some(cfg), &prof, id.clone(), timeout, 3, None, true, &thinking_wire)?;
        providers.register_boxed(built);
        return Ok(id);
    }

    if let Some(m) = &cfg.model {
        let mut prof = synthetic_profile(
            "user-model",
            &m.provider,
            &m.base_url,
            &m.api_key,
            &m.model_name,
            &m.wire_api,
            m.vision_enabled,
            m.video_enabled,
            m.audio_enabled,
        );
        prof.api_key_ref = m.api_key_ref.clone();
        ov.apply(&mut prof);
        let thinking_wire = cfg.thinking_wire_for_legacy(&m.provider, &m.base_url, &m.model_name);
        let built = build_provider_with(
            Some(cfg),
            &prof,
            "user-model".to_string(),
            timeout,
            m.max_retries,
            None,
            true,
            &thinking_wire,
        )?;
        providers.register_boxed(built);
        return Ok("user-model".to_string());
    }

    if let Some(p) = cfg.profiles.first() {
        let mut prof = p.clone();
        ov.apply(&mut prof);
        let id = prof.name.clone();
        let thinking_wire = cfg.thinking_wire_for_profile(&prof);
        let built = build_provider_with(Some(cfg), &prof, id.clone(), timeout, 3, None, true, &thinking_wire)?;
        providers.register_boxed(built);
        return Ok(id);
    }
    if let Some(pc) = cfg.providers.first() {
        let mut prof = synthetic_profile(
            &pc.id,
            "custom",
            &pc.base_url,
            pc.api_key.as_deref().unwrap_or(""),
            &pc.model,
            &pc.wire_api,
            false,
            false,
            false,
        );
        prof.api_key_ref = pc.api_key_ref.clone();
        ov.apply(&mut prof);
        let id = prof.name.clone();
        let thinking_wire = cfg.thinking_wire_for_profile(&prof);
        let built = build_provider_with(Some(cfg), &prof, id.clone(), timeout, pc.max_retries, None, true, &thinking_wire)?;
        providers.register_boxed(built);
        return Ok(id);
    }

    providers.register(MockProvider::new("mock", "mock-model", "[Mock] No provider configured."));
    Ok("mock".to_string())
}

/// What the caller wants the turn's session to be.
#[derive(Clone, Debug)]
pub enum SessionTarget {
    /// No SQLite session row; the turn is not persisted (historical `close ask`).
    Ephemeral,
    /// Continue an existing session; an unknown id is an error.
    Resume(String),
    /// Use the session if it exists, otherwise create it with this title.
    Ensure { id: String, title: Option<String> },
}

/// All knobs for one headless turn.
#[derive(Clone)]
pub struct TurnOptions {
    pub cwd: PathBuf,
    pub task: String,
    pub session: SessionTarget,
    /// Provider selection: `auto`, `mock` or an explicit profile/provider id.
    pub provider: String,
    pub overrides: ProviderOverrides,
    pub steps: usize,
    pub reasoning: bool,
    /// v4.0.4: true when the caller explicitly chose `reasoning` (including
    /// an explicit OFF). When false the value from the user's config/profile
    /// applies, so `close ask` without flags matches the GUI.
    pub reasoning_explicit: bool,
    pub reasoning_effort: Option<close_core::config::ReasoningEffort>,
    /// v4.0.4: per-turn output cap override (`close ask --max-tokens`, SDK
    /// `maxTokens`). None uses `[model].max_tokens` from config.
    pub max_tokens: Option<u32>,
    pub trace: bool,
    /// One-off sandbox tier override (`read-only` | `workspace` | `danger`).
    pub sandbox: Option<String>,
    /// One-off intercept override (`block` | `smart` | `off`).
    pub intercept: Option<String>,
    /// Extra directories allowed for this run (merged into allowed_dirs).
    pub add_dirs: Vec<PathBuf>,
    pub temperature: Option<f64>,
    /// JSON Schema: validate (and if needed repair once) the final answer.
    pub output_schema: Option<Value>,
    /// v5.2.0: prompt family for this turn (Normal = Set A, Atelier(role) = Set B core + card).
    pub prompt_mode: close_core::atelier_prompts::PromptMode,
    /// Caller-chosen turn id (protocol correlation); default uuid.
    pub turn_id: Option<String>,
    /// Optional ask_user router for interactive front ends.
    pub ask_router: Option<close_core::tools::ask_user::AskRouter>,
    /// Optional approval router for approval-aware front ends.
    pub approval_router: Option<close_core::approval::ApprovalRouter>,
    /// v5.3.1: name of the user-visible git worktree this turn runs inside.
    /// The worktree is created (or reused) in the Close pool, the session is
    /// marked as being inside it, and the session's tools resolve their paths
    /// there until the turn ends. Nothing is ever merged automatically.
    pub worktree: Option<String>,
}

impl Default for TurnOptions {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            task: String::new(),
            session: SessionTarget::Ephemeral,
            provider: "auto".to_string(),
            overrides: ProviderOverrides::default(),
            steps: 30,
            reasoning: false,
            reasoning_explicit: false,
            reasoning_effort: None,
            max_tokens: None,
            trace: false,
            sandbox: None,
            intercept: None,
            add_dirs: Vec::new(),
            temperature: None,
            output_schema: None,
            prompt_mode: close_core::atelier_prompts::PromptMode::Normal,
            turn_id: None,
            ask_router: None,
            approval_router: None,
            worktree: None,
        }
    }
}

/// One observable event of a headless turn (serialized as NDJSON for
/// `close ask --json`, mapped to protocol notifications by SDK/ACP/serve).
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    RunStarted {
        session_id: String,
        turn_id: String,
        cwd: String,
        provider: String,
        model: String,
    },
    TextDelta {
        session_id: String,
        turn_id: String,
        delta: String,
    },
    ReasoningDelta {
        session_id: String,
        turn_id: String,
        delta: String,
    },
    ToolStarted {
        session_id: String,
        turn_id: String,
        call_id: String,
        name: String,
        args: String,
    },
    ToolFinished {
        session_id: String,
        turn_id: String,
        call_id: String,
        name: String,
        args: String,
        status: String,
        ok: bool,
        duration_ms: u64,
        result: String,
    },
    /// v5.3.1: what the session worktree changed during the turn. Emitted
    /// right before run_finished; the worktree itself stays on disk and
    /// nothing was merged.
    WorktreeReport {
        session_id: String,
        turn_id: String,
        path: String,
        branch: String,
        files: u64,
        insertions: u64,
        deletions: u64,
    },
    LoopEvent {
        session_id: String,
        turn_id: String,
        event: Value,
    },
    ModelRetry {
        session_id: String,
        turn_id: String,
        attempt: Option<u32>,
        max: Option<u32>,
    },
    RunFinished {
        session_id: String,
        turn_id: String,
        status: String,
        answer: String,
        error: Option<String>,
        steps: usize,
        model_calls: usize,
        tool_calls: usize,
        duration_ms: u64,
        ttft_ms: u64,
        total_prompt_tokens: u64,
        total_completion_tokens: u64,
        total_cache_read_tokens: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        structured: Option<Value>,
        cancelled: bool,
        persisted: bool,
    },
}

/// Result of a completed (including cancelled) headless turn.
#[derive(Clone, Debug)]
pub struct TurnResult {
    pub session_id: String,
    pub turn_id: String,
    pub answer: String,
    pub structured: Option<Value>,
    pub outcome: AgentOutcome,
    pub cancelled: bool,
    pub persisted: bool,
    /// v5.3.1: the worktree the turn ran in (only when the caller asked for
    /// one). The path and branch name the worktree keeps on disk.
    pub worktree: Option<WorktreeReport>,
}

/// v5.3.1: what the session worktree changed during the turn.
#[derive(Debug, Clone, Serialize)]
pub struct WorktreeReport {
    /// Absolute path of the worktree (it stays on disk after the turn).
    pub path: String,
    /// Branch checked out in the worktree.
    pub branch: String,
    /// Number of paths that differ from the fork point.
    pub files: u64,
    /// Added lines across text files.
    pub insertions: u64,
    /// Removed lines across text files.
    pub deletions: u64,
}

/// What goes into the `assistant` row for a finished turn.
pub fn assistant_row_text(outcome: &AgentOutcome) -> String {
    const STOPPED: &str = "[interrupted before the turn finished]";
    let answer = outcome.answer.trim_end();
    if !outcome.cancelled {
        return answer.to_string();
    }
    if answer.is_empty() {
        STOPPED.to_string()
    } else {
        format!("{answer}\n\n{STOPPED}")
    }
}

/// Bounded tool result text stored in the transcript row.
pub fn tool_row_result(out: &str) -> String {
    const KEEP: usize = 4000;
    let total = out.chars().count();
    if total <= KEEP {
        return out.to_string();
    }
    let head: String = out.chars().take(KEEP).collect();
    format!(
        "{head}\n[... truncated for the transcript: {} more character(s)]",
        total - KEEP
    )
}

fn now_iso() -> String {
    close_gui::now_iso()
}

/// Prior user/assistant rows -> model history (tool rows are reconstructed by
/// the loop, not replayed as chat turns).
fn history_from(rows: &[close_gui::db::MessageRow]) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    for m in rows {
        match m.role.as_str() {
            "user" => out.push(ChatMessage::user(&m.content)),
            "assistant" => out.push(ChatMessage::assistant(&m.content)),
            _ => {}
        }
    }
    out
}

fn emit_finished(
    emit: &Arc<dyn Fn(RunEvent) + Send + Sync>,
    session_id: &str,
    turn_id: &str,
    status: &str,
    answer: &str,
    error: Option<String>,
    outcome: Option<&AgentOutcome>,
    structured: Option<Value>,
    cancelled: bool,
    persisted: bool,
) {
    let (steps, model_calls, tool_calls, duration_ms, ttft_ms, prompt, completion, cache) = match outcome {
        Some(o) => (
            o.steps,
            o.model_calls,
            o.tool_calls,
            o.duration_ms,
            o.ttft_ms,
            o.total_prompt_tokens,
            o.total_completion_tokens,
            o.total_cache_read_tokens,
        ),
        None => (0, 0, 0, 0, 0, 0, 0, 0),
    };
    emit(RunEvent::RunFinished {
        session_id: session_id.to_string(),
        turn_id: turn_id.to_string(),
        status: status.to_string(),
        answer: answer.to_string(),
        error,
        steps,
        model_calls,
        tool_calls,
        duration_ms,
        ttft_ms,
        total_prompt_tokens: prompt,
        total_completion_tokens: completion,
        total_cache_read_tokens: cache,
        structured,
        cancelled,
        persisted,
    });
}

/// Run one turn synchronously. The `emit` callback is invoked on the turn's
/// thread in event order; it must not block on the turn itself.
///
/// Errors (provider failure, missing session, invalid structured output after
/// one repair) emit a final `run_finished { status: "error" }` before returning
/// `Err`, so protocol front ends always see a terminal event.
pub fn run_turn(
    opts: &TurnOptions,
    emit: Arc<dyn Fn(RunEvent) + Send + Sync>,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<TurnResult> {
    run_turn_with_cwd_lock(opts, emit, cancel, None)
}

fn run_turn_with_cwd_lock(
    opts: &TurnOptions,
    emit: Arc<dyn Fn(RunEvent) + Send + Sync>,
    cancel: Arc<AtomicBool>,
    _cwd_lock: Option<std::sync::MutexGuard<'static, ()>>,
) -> anyhow::Result<TurnResult> {
    // v4.0.0 (P2-9): no process-wide set_current_dir. Two concurrent turns
    // (serve/sdk/acp threads) used to race on the process cwd; the per-session
    // directory now travels through AgentConfig.cwd, the per-tool
    // CallContextGuard/ToolExecCtx and each tool's explicit dir argument.
    let mut want_cwd = std::fs::canonicalize(&opts.cwd).unwrap_or_else(|_| opts.cwd.clone());

    let mut cfg = Config::load_auto();
    if let Some(sb) = &opts.sandbox {
        cfg.tools.sandbox = sb.clone();
    }
    if let Some(ic) = &opts.intercept {
        cfg.tools.intercept = ic.clone();
    }
    for d in &opts.add_dirs {
        if !cfg.tools.allowed_dirs.contains(d) {
            cfg.tools.allowed_dirs.push(d.clone());
        }
    }
    // v4.0.4: sandbox tier + writable roots + approval policy + the
    // process-wide tool concurrency/timeout ceilings from [tools].
    cfg.tools.apply_process_runtime();
    close_core::sandbox::set_workspace(&want_cwd);

    let preferred = if opts.provider == "auto" {
        None
    } else {
        Some(opts.provider.as_str())
    };
    let providers = Arc::new(ProviderRegistry::new());
    let provider_id = select_provider(&cfg, &providers, preferred, &opts.overrides)?;
    let model_label = cfg
        .active_profile_ref()
        .map(|p| p.model.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.model.as_ref().map(|m| m.model_name.clone()))
        .or_else(|| cfg.profiles.iter().find(|p| p.name == provider_id).map(|p| p.model.clone()))
        .or_else(|| cfg.providers.iter().find(|p| p.id == provider_id).map(|p| p.model.clone()))
        .unwrap_or_else(|| "mock-model".to_string());

    let state = crate::shared::open_headless_state()?;
    let db: Arc<Db> = state.db.clone();

    let mut persisted = false;
    let mut existed = false;
    let session_id: String;
    match &opts.session {
        SessionTarget::Ephemeral => {
            session_id = uuid::Uuid::new_v4().to_string();
        }
        SessionTarget::Resume(id) => {
            if !db.session_exists(id)? {
                emit_finished(
                    &emit,
                    id,
                    opts.turn_id.as_deref().unwrap_or(""),
                    "error",
                    "",
                    Some(format!("session '{id}' does not exist")),
                    None,
                    None,
                    false,
                    true,
                );
                anyhow::bail!("session '{id}' does not exist");
            }
            session_id = id.clone();
            persisted = true;
            existed = true;
        }
        SessionTarget::Ensure { id, title } => {
            session_id = id.clone();
            existed = db.session_exists(id)?;
            if !existed {
                let ts = now_iso();
                let t = title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| task_title(&opts.task));
                db.create_session(id, &t, &ts)?;
            }
            persisted = true;
        }
    }
    let turn_session = session_id.clone();
    state.set_active_session(turn_session.clone());
    close_gui::close_ops::set_turn_session(&turn_session);

    // v5.3.1: --worktree runs this turn inside a user-visible git worktree.
    // The worktree is created (or reused) in the Close pool and the session
    // is marked as being inside it, so every path the session's tools resolve
    // afterwards comes from that worktree (the agent resolves its cwd through
    // session_worktree::effective_cwd). The worktree must be usable BEFORE
    // any model call: a failed enter fails the turn with the reason.
    let mut worktree_entered: Option<close_core::session_worktree::WorktreeSession> = None;
    if let Some(name) = opts
        .worktree
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        let entered = close_core::session_worktree::enter(&turn_session, &want_cwd, name, "", "")
            .map_err(|e| anyhow::anyhow!("--worktree {name}: {e}"))?;
        want_cwd = entered.path.clone();
        worktree_entered = Some(entered);
    }

    let tools = crate::shared::build_registry(state.clone(), providers.clone());
    let turn_id = opts
        .turn_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    let cwd_str_for_prompt = want_cwd.to_string_lossy().to_string();
    let mut system_prompt = match opts.prompt_mode {
        close_core::atelier_prompts::PromptMode::Normal => close_core::agent::build_system_prompt_for_wire(
            cfg.model.as_ref().map(|m| m.autonomy_level).unwrap_or(close_core::config::AutonomyLevel::Balanced),
            &cwd_str_for_prompt,
            &cfg.effective_wire_api(),
        ),
        close_core::atelier_prompts::PromptMode::Atelier(role) => {
            close_core::atelier_prompts::build_atelier_system_prompt(role, &cwd_str_for_prompt)
        }
    };
    if let Some(schema) = &opts.output_schema {
        if !system_prompt.contains("[STRUCTURED OUTPUT CONTRACT]") {
            system_prompt.push_str(&crate::schema::structured_instruction(schema));
        }
    }
    // v5.2.0 (FINAL-SPEC §0.3 option B conservative fallback): legacy conversations
    // with session_kind == "close" keep their compatibility orchestrator contract
    // so CLI close/item legacy entry points keep working. Normal chats and ALL
    // Atelier roles never enter this branch (legacyCloseEnabled is false in GUI).
    let is_close = matches!(opts.prompt_mode, close_core::atelier_prompts::PromptMode::Normal)
        && db.session_kind(&session_id).map(|k| k == "close").unwrap_or(false);
    let is_close_summary = is_close && opts.task.contains("[Close system notice]");
    if is_close && !is_close_summary {
        system_prompt.push_str(close_gui::close_ops::CLOSE_PROMPT);
    }
    let model_task = if is_close && !is_close_summary && !opts.task.contains("[Close protocol]") {
        format!(
            "[Close protocol] You are not the writer; you are the dispatcher. Do not complete this goal directly: first break it down with close_plan, then call close_dispatch for every task so workers produce the output.\n\n{}",
            opts.task
        )
    } else {
        opts.task.clone()
    };
    // v4.0.4: every Config-owned field goes through the shared mapper so the
    // headless engine (close ask / serve / sdk / acp) behaves like the GUI:
    // max_tokens, temperature, wire/window, reasoning/effort, media caps,
    // autonomy/trust/paranoid, intercept/judge policy, context thresholds,
    // max_turn_secs, max_parallel_tool_calls and the retry policy.
    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);
    ac.prompt_mode = opts.prompt_mode;
    if matches!(opts.prompt_mode, close_core::atelier_prompts::PromptMode::Atelier(_)) {
        ac.max_idle_rounds = 2;
    }
    // A configured [model].max_steps is honored verbatim (same value the GUI
    // and TUI use); unset keeps the CLI's --steps budget.
    ac.max_steps = match cfg.model.as_ref().and_then(|m| m.max_steps) {
        Some(n) => n as usize,
        None => opts.steps.max(1),
    };
    ac.cwd = want_cwd.to_string_lossy().to_string();
    ac.temperature = opts.temperature.or(ac.temperature);
    ac.max_tokens = opts.max_tokens.or(ac.max_tokens);
    if opts.reasoning {
        ac.reasoning = true;
    } else if opts.reasoning_explicit {
        ac.reasoning = false;
    }
    if let Some(effort) = opts.reasoning_effort {
        ac.reasoning_effort = Some(effort);
    } else if opts.reasoning_explicit && !opts.reasoning {
        ac.reasoning_effort = None;
    }
    ac.provider_id = provider_id.clone();
    ac.system_prompt = system_prompt.clone();
    ac.task_id = uuid::Uuid::new_v4().to_string();
    ac.session_id = turn_session.clone();
    let mut agent = Agent::new(providers.clone(), tools, ac)
        .with_compaction_engine(std::sync::Arc::new(cfg.compaction_engine()));
    let advisor = close_core::advisor::from_config(
        &cfg,
        cfg.model
            .as_ref()
            .and_then(|m| m.active_profile.clone())
            .unwrap_or_default()
            .as_str(),
    );
    agent = agent.with_advisor_opt(advisor);
    agent = agent.with_cancel(cancel.clone());
    // v4.0.0 (P1-2): the session_events write-ahead contract now covers the
    // shared headless engine (close ask / serve / sdk / acp), not only the GUI
    // runtime and the interactive CLI. Before every model request and every
    // tool body a checkpoint event is committed synchronously; a write failure
    // fails closed so the provider call / tool body never runs.
    {
        let persist_events = persisted;
        let db_req = db.clone();
        let session_req = session_id.clone();
        let db_tool = db.clone();
        let session_tool = session_id.clone();
        agent = agent
            .with_before_request(move |step: u32| -> anyhow::Result<()> {
                if !persist_events {
                    return Ok(());
                }
                let ts = now_iso();
                db_req
                    .checkpoint_before_request(&session_req, step as u64, None, &ts)
                    .map_err(|e| anyhow::anyhow!("session checkpoint failed: {e}"))
            })
            .with_before_tool(move |call_id: &str, name: &str, args: &str| -> anyhow::Result<()> {
                if !persist_events {
                    return Ok(());
                }
                let ts = now_iso();
                db_tool
                    .checkpoint_before_tool(&session_tool, call_id, name, args, &ts)
                    .map_err(|e| anyhow::anyhow!("tool checkpoint failed: {e}"))
            });
    }
    if let Some(router) = &opts.approval_router {
        agent = agent.with_approval_router(router.clone());
    }
    if let Some(ask) = &opts.ask_router {
        let ask = ask.clone();
        agent = agent.with_ask(move |req| ask(req));
    }

    // History loaded from the durable transcript when the session existed.
    let stored = if persisted && existed {
        db.list_messages(&session_id)?
    } else {
        Vec::new()
    };
    let mut history = vec![ChatMessage::system(&system_prompt)];
    history.extend(history_from(&stored));
    let history_len = history.len();

    // Emit run.started once the provider and session are known.
    emit(RunEvent::RunStarted {
        session_id: session_id.clone(),
        turn_id: turn_id.clone(),
        cwd: want_cwd.to_string_lossy().to_string(),
        provider: provider_id.clone(),
        model: model_label.clone(),
    });

    // Persist the user row before any model call.
    let opened = now_iso();
    if persisted {
        // v4.0.0 (P1-2): open the turn in the append-only session log before
        // the user row and any model/tool work, mirroring the CLI/GUI runtime.
        let _ = db.begin_turn(&session_id, &opened);
        db.add_message(&session_id, "user", &opts.task, None, &opened)?;
        db.touch_session(&session_id, &opened)?;
    }
    // Close the open turn in the session event log on every exit path.
    let end_turn_events = |reason: &str, out: Option<&AgentOutcome>| {
        if persisted {
            let usage = out.map(|o| {
                serde_json::json!({
                    "prompt_tokens": o.total_prompt_tokens,
                    "completion_tokens": o.total_completion_tokens,
                    "cache_read_tokens": o.total_cache_read_tokens,
                })
            });
            let _ = db.end_turn(&session_id, reason, usage, &now_iso());
        }
    };

    // Tool-row bookkeeping for durable transcripts.
    type RowIds = Mutex<HashMap<String, i64>>;
    let rows: Arc<RowIds> = Arc::new(Mutex::new(HashMap::new()));
    {
        let db = db.clone();
        let session = session_id.clone();
        let rows = rows.clone();
        let emit = emit.clone();
        let tid = turn_id.clone();
        let sid = session_id.clone();
        let persist = persisted;
        agent = agent.with_tool_start(move |call_id, name, args| {
            if persist {
                let meta = serde_json::json!([{
                    "name": name,
                    "status": "running",
                    "call_id": call_id,
                    "args": args,
                }]);
                let ts = now_iso();
                if let Ok(id) = db.add_message(&session, "tool", &format!("{name} running"), Some(&meta), &ts) {
                    rows.lock().insert(call_id.to_string(), id);
                }
            }
            emit(RunEvent::ToolStarted {
                session_id: sid.clone(),
                turn_id: tid.clone(),
                call_id: call_id.to_string(),
                name: name.to_string(),
                args: args.to_string(),
            });
        });
    }
    {
        let db = db.clone();
        let session = session_id.clone();
        let rows = rows.clone();
        let emit = emit.clone();
        let tid = turn_id.clone();
        let sid = session_id.clone();
        let persist = persisted;
        agent = agent.with_tool_trace(move |call_id, name, args, status, ms, out| {
            let ok = status == "ok";
            let shown = tool_row_result(out);
            if persist {
                let err = if ok {
                    Value::Null
                } else {
                    Value::String(shown.clone())
                };
                let meta = serde_json::json!([{
                    "name": name,
                    "status": status,
                    "call_id": call_id,
                    "args": args,
                    "result": shown,
                    "error": err,
                }]);
                let content = format!("{name} {status}");
                match rows.lock().remove(call_id) {
                    Some(id) if id > 0 => {
                        let _ = db.update_tool_message(id, &content, Some(&meta));
                    }
                    _ => {
                        let ts = now_iso();
                        let _ = db.add_message(&session, "tool", &content, Some(&meta), &ts);
                    }
                }
            }
            emit(RunEvent::ToolFinished {
                session_id: sid.clone(),
                turn_id: tid.clone(),
                call_id: call_id.to_string(),
                name: name.to_string(),
                args: args.to_string(),
                status: status.to_string(),
                ok,
                duration_ms: ms,
                result: shown,
            });
        });
    }
    {
        let emit = emit.clone();
        let sid = session_id.clone();
        let tid = turn_id.clone();
        agent = agent.with_text_delta(move |text| {
            emit(RunEvent::TextDelta {
                session_id: sid.clone(),
                turn_id: tid.clone(),
                delta: text.to_string(),
            });
        });
    }
    {
        let emit = emit.clone();
        let sid = session_id.clone();
        let tid = turn_id.clone();
        agent = agent.with_reflection(move |text| {
            emit(RunEvent::ReasoningDelta {
                session_id: sid.clone(),
                turn_id: tid.clone(),
                delta: text.to_string(),
            });
        });
    }
    {
        let emit = emit.clone();
        let sid = session_id.clone();
        let tid = turn_id.clone();
        agent = agent.with_event_sink(move |json| {
            if let Ok(value) = serde_json::from_str::<Value>(json) {
                emit(RunEvent::LoopEvent {
                    session_id: sid.clone(),
                    turn_id: tid.clone(),
                    event: value,
                });
            }
        });
    }
    {
        let emit = emit.clone();
        let sid = session_id.clone();
        let tid = turn_id.clone();
        agent = agent.with_model_retry(move |retry| {
            emit(RunEvent::ModelRetry {
                session_id: sid.clone(),
                turn_id: tid.clone(),
                attempt: retry.map(|(a, _)| a),
                max: retry.map(|(_, m)| m),
            });
        });
    }

    let build_messages = |extra: &[(String, String)]| -> Vec<ChatMessage> {
        let mut msgs = history.clone();
        msgs.push(ChatMessage::user(&model_task));
        for (role, content) in extra {
            if role == "assistant" {
                msgs.push(ChatMessage::assistant(content));
            } else {
                msgs.push(ChatMessage::user(content));
            }
        }
        msgs
    };

    let messages = build_messages(&[]);
    let first = agent.run_from(messages, None);
    let mut outcome = match first {
        Ok(o) => o,
        Err(e) => {
            let _ = db.finalize_running_tool_rows(&session_id, "cancelled");
            end_turn_events(if cancel.load(Ordering::Relaxed) { "cancelled" } else { "error" }, None);
            let msg = format!("{e:#}");
            emit_finished(
                &emit,
                &session_id,
                &turn_id,
                "error",
                "",
                Some(msg.clone()),
                None,
                None,
                false,
                persisted,
            );
            return Err(e);
        }
    };

    // Structured output: validate; one repair round on failure.
    let mut structured: Option<Value> = None;
    if let Some(schema) = &opts.output_schema {
        match crate::schema::validate_answer(schema, &outcome.answer) {
            Ok(value) => structured = Some(value),
            Err(errors) if outcome.cancelled => {
                let _ = errors;
            }
            Err(errors) => {
                let repair = crate::schema::repair_prompt(&errors, schema);
                let msgs2 = build_messages(&[
                    ("assistant".to_string(), outcome.answer.clone()),
                    ("user".to_string(), repair),
                ]);
                match agent.run_from(msgs2, None) {
                    Ok(o2) => {
                        match crate::schema::validate_answer(schema, &o2.answer) {
                            Ok(value) => {
                                outcome = o2;
                                structured = Some(value);
                            }
                            Err(errors2) => {
                                let _ = db.finalize_running_tool_rows(&session_id, "error");
                                end_turn_events("error", Some(&o2));
                                let msg = format!(
                                    "structured output did not match the schema after one repair: {}",
                                    errors2.join("; ")
                                );
                                emit_finished(
                                    &emit,
                                    &session_id,
                                    &turn_id,
                                    "error",
                                    &o2.answer,
                                    Some(msg.clone()),
                                    Some(&o2),
                                    None,
                                    o2.cancelled,
                                    persisted,
                                );
                                anyhow::bail!("{msg}");
                            }
                        }
                    }
                    Err(e) => {
                        let _ = db.finalize_running_tool_rows(&session_id, "cancelled");
                        end_turn_events("error", None);
                        let msg = format!("{e:#}");
                        emit_finished(
                            &emit,
                            &session_id,
                            &turn_id,
                            "error",
                            "",
                            Some(msg.clone()),
                            None,
                            None,
                            false,
                            persisted,
                        );
                        return Err(e);
                    }
                }
            }
        }
    }

    let _ = db.finalize_running_tool_rows(&session_id, "cancelled");
    if persisted {
        let ts = now_iso();
        let answer = assistant_row_text(&outcome);
        db.add_message(&session_id, "assistant", &answer, None, &ts)?;
        db.touch_session(&session_id, &ts)?;
        if opts.trace {
            let now = db.list_messages(&session_id).map(|r| r.len()).unwrap_or(0);
            eprintln!(
                "[resume] session={} history={} -> messages now {}",
                session_id.chars().take(8).collect::<String>(),
                history_len,
                now
            );
        }
    }

    let cancelled = outcome.cancelled || cancel.load(Ordering::Relaxed);
    let status = if cancelled { "cancelled" } else { "ok" };
    end_turn_events(if cancelled { "cancelled" } else { "completed" }, Some(&outcome));

    // v5.3.1: measure what the worktree changed and release the session's
    // pointer to it. The worktree and its branch stay on disk (an exit never
    // deletes), and merging stays a separate, explicit act.
    let worktree = worktree_entered.map(|ws| {
        let diff = close_core::session_worktree::diff_summary(&ws);
        close_core::session_worktree::leave(&session_id);
        WorktreeReport {
            path: ws.path.to_string_lossy().to_string(),
            branch: ws.branch.clone(),
            files: diff.files,
            insertions: diff.insertions,
            deletions: diff.deletions,
        }
    });
    if let Some(report) = &worktree {
        emit(RunEvent::WorktreeReport {
            session_id: session_id.clone(),
            turn_id: turn_id.clone(),
            path: report.path.clone(),
            branch: report.branch.clone(),
            files: report.files,
            insertions: report.insertions,
            deletions: report.deletions,
        });
    }

    emit_finished(
        &emit,
        &session_id,
        &turn_id,
        status,
        &outcome.answer,
        None,
        Some(&outcome),
        structured.clone(),
        cancelled,
        persisted,
    );

    Ok(TurnResult {
        session_id,
        turn_id,
        answer: outcome.answer.clone(),
        structured,
        cancelled,
        persisted,
        outcome,
        worktree,
    })
}

fn task_title(task: &str) -> String {
    let one = task.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = one.chars().take(60).collect();
    if trimmed.trim().is_empty() {
        "New chat".to_string()
    } else {
        trimmed
    }
}
