//! Close-Code TUI — three-pane terminal interface (ratatui)
//!
//! Layout:
//!   ┌─────────────┬─────────────┐
//!   │ conversation │ tool call log │
//!   ├─────────────┴─────────────┤
//!   │ input box                  │
//!   ├───────────────────────────┤
//!   │ status bar                 │
//!   └───────────────────────────┘

pub mod app;
/// v5.0.0: activity blocks (turn folds + live summary). Declared here instead
/// of lib.rs so the binary and the #[path] test harnesses share one module.
#[path = "../activity.rs"]
pub mod activity;
/// v5.3.0: reusable card blocks (title, rule, key/value rows) for the
/// welcome screen and the GUI-parity panels.
pub mod cards;
pub mod commands;
/// v5.3.0: the adaptive header (wordmark, brand line, open conversation).
pub mod header;
/// v5.3.0: the terminal's version of the desktop side panels.
pub mod gui_panels;
/// v5.3.0: the help overlay's content (grouped keys, about, diagnostics).
pub mod help;
pub mod panels;
pub mod render;
pub mod refs;
/// v5.3.0: the styled footer (status line, meta line, key hints).
pub mod status_bar;
/// v5.3.0: reading the fields out of a worker status line.
pub mod status_fields;
pub mod store;
/// v5.3.0: the terminal front end's visual vocabulary.
pub mod theme;
/// v5.3.0: the task-list panel's meter and step markers.
pub mod todo_card;
pub mod undo;
// v5.3.0: one stop gesture (cancel the turn, kill its children, stop the
// Atelier mission). It lives here so the binary and the #[path] test
// harnesses share one module.
pub mod stop;
/// v5.3.0: the empty-state welcome card.
pub mod welcome;

use std::sync::mpsc::{channel, Receiver, Sender};

use crossterm::{
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};

pub use app::{AgentEvent, App};

/// Serialises every test in the `close` binary that points CLOSE_CODE_HOME /
/// CLOSE_CODE_DATA_DIR at a temporary directory. Those are PROCESS-GLOBAL env
/// vars; the app tests and the worker tests each used to own a private lock,
/// so they ran through each other's home: one test's config load saw another
/// test's `work` profile (three regression tests failed in every parallel
/// run). One lock for the whole binary is the only thing that serialises them.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What the UI sends the agent worker.
///
/// This used to be a bare `String`, with `/plan` and `/model x` recognised by
/// prefix. That made a *user* typing `/plan` toggle read-only mode instead of
/// sending a message about it, and it left no way to hand the worker a restored
/// session. A closed enum removes both holes.
#[derive(Debug, Clone)]
pub enum UserInput {
    /// A chat turn.
    Say(String),
    /// Plan (read-only) / Build.
    Plan(bool),
    /// Switch provider by config id.
    Model(String),
    /// Replace the worker's conversation with a stored session.
    Resume(Resume),
    /// Deep-thinking switch and depth, changed from the settings sheet or
    /// `/think` / `/effort` while the worker keeps running.
    Reasoning {
        on: bool,
        /// `None` keeps whatever depth the agent already carries — which is
        /// what `effective_reasoning` reports when it cannot name one.
        effort: Option<close_core::config::ReasoningEffort>,
        /// The one-line status the UI already put on screen, echoed back
        /// verbatim once the change is applied.
        ///
        /// v1.1.18: the worker used to rebuild this string from `on`/`effort`
        /// alone, which dropped whether the change reached disk. The UI wrote
        /// "saved to the active profile", the worker then overwrote it with
        /// "thinking: on · effort high", and a user with no active profile was
        /// told nothing about their edit being session-only.
        label: String,
    },
    /// v3.1.1 (G07): name the conversation the following turns belong to.
    /// Empty means "no conversation yet" (tools report that honestly).
    Session(String),
    /// v3.1.1 (G07): `/compact` — compress the worker's in-memory history now.
    Compact,
    /// v3.1.1 (G07): `/tools [name]` — list the shared tool surface or one spec.
    Tools(Option<String>),
    /// v3.1.1 (G07): `/jobs stop <id>` — stop one background job.
    StopJob(String),
    /// v3.2 (agent loop parity): `/steer <text>` — steer the inbox.
    Steer(String),
    /// v3.2: `/inject <text>` — inject context for the next step.
    Inject(String),
    /// v3.2: `/followup <text>` — queue a followup prompt for the next turn.
    Followup(String),
}

/// A session read back from the app's database.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resume {
    /// `(role, content)` in order, user/assistant only.
    pub turns: Vec<(String, String)>,
    /// Compaction summaries the app recorded (role `system`).
    pub summaries: Vec<String>,
}

/// The worker's starting history for a session.
///
/// The summaries are folded into the system prompt rather than appended as a
/// turn: they are the app's own compression of earlier context, not something
/// the model said, and answering one as if it were a user message is how you
/// get a model that re-introduces itself.
pub fn history_for(system_prompt: &str, resume: &Resume) -> Vec<close_core::provider::ChatMessage> {
    use close_core::provider::ChatMessage;
    let mut prompt = system_prompt.to_string();
    if !resume.summaries.is_empty() {
        prompt.push_str("\n\n## Earlier context (compacted by the app)\n");
        prompt.push_str(&resume.summaries.join("\n\n"));
    }
    let mut h = vec![ChatMessage::system(&prompt)];
    for (role, content) in &resume.turns {
        match role.as_str() {
            "user" => h.push(ChatMessage::user(content)),
            "assistant" => h.push(ChatMessage::assistant(content)),
            _ => {}
        }
    }
    h
}

/// Launch the TUI. Returns Ok(()) on clean exit.
pub fn run_tui() -> anyhow::Result<()> {
    let (to_agent, from_ui) = channel::<UserInput>();
    let (to_ui, from_agent) = channel::<AgentEvent>();

    // v3.1.1 (F-G3-02): one cooperative cancel token shared by the screen and
    // the worker. Ctrl+C while a turn runs sets it (GUI Stop semantics); the
    // worker's agent checks it between steps and mid-stream.
    let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_cancel = cancel_flag.clone();
    // Agent worker thread
    std::thread::spawn(move || {
        agent_worker(from_ui, to_ui, worker_cancel);
    });

    // Probe the palette *before* raw mode: the reply to `OSC 11` arrives on
    // stdin, and once crossterm owns the input queue it would be read (or
    // block) as a keystroke. This is the same ordering the reference implementation uses.
    let ui = crate::style::Style::detect();

    // Ctrl-C must not kill the process while the alternate screen is active:
    // in cooked mode (the composer) it arrives as a signal, not a key.
    crate::tui::app::install_interrupt_handler();

    // Terminal setup
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    if let Err(e) = execute!(stdout, EnterAlternateScreen) {
        let _ = disable_raw_mode();
        return Err(e.into());
    }
    // A paste is one event, not a hundred keystrokes: without this the composer
    // sees `\r` between lines and (before 1.1.15) every one of them submitted.
    let _ = execute!(stdout, crossterm::event::EnableBracketedPaste);
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(e) => {
            let mut out = std::io::stdout();
            let _ = execute!(out, crossterm::event::DisableBracketedPaste, LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(e.into());
        }
    };
    // Anything logged during startup (a config warning, a provider retry) was
    // written to stderr *before* the alternate screen existed, so it lands on
    // rows 0..n. ratatui only sends cells that change, so those rows would
    // stay painted over the wordmark for the whole session.
    if let Err(e) = terminal.clear() {
        let _ = teardown_terminal(&mut terminal, false);
        return Err(e.into());
    }

    // Diagnostics keep being written, but not onto the surface the UI owns:
    // after `EnterAlternateScreen`, one `tracing` WARN paints its text over the
    // frame and ratatui never repaints those cells (it only sends changes).
    // Fields from a failed provider call are the only record of why a turn
    // died, so they go to a file instead of being dropped.
    //
    // This must happen *before* anything that can log: `Db::open` emits
    // `tracing::info!("sqlite database opened")`, and with the redirect later
    // that line was painted across the first row of the wordmark. v1.1.12
    // opened the store first and shipped exactly that bug.
    let saved_stderr = redirect_stderr_to_log();

    let mut app = App::new(to_agent, from_agent, ui);
    app.cancel_flag = cancel_flag;
    // v5.0.0: the terminal front end is English-only in every environment.
    app.lang = close_cli::i18n::Lang::En;
    // Conversations live in the app's database, so the sidebar and the terminal
    // see one list. A database that cannot be opened is not fatal: the TUI
    // still runs, it just cannot list or resume. The reason goes to `notice`
    // rather than `status`, because the worker's first `Ready` event clears
    // `status` — the message was written and then immediately wiped.
    match store::Store::open() {
        Ok(s) => app.attach_store(s),
        Err(e) => app.set_notice(format!("Sessions unavailable: {e}")),
    }

    let result = app::run_event_loop(&mut terminal, &mut app);

    // Teardown
    let cleanup = teardown_terminal(&mut terminal, saved_stderr);
    // v3.1.1 (F-G3-07): if SIGTERM/SIGHUP asked us to leave, the terminal is
    // restored now — re-raise with the default disposition so the parent still
    // observes the signal termination it asked for.
    #[cfg(unix)]
    {
        let sig = app::take_termination_signal();
        if sig != 0 {
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
        }
    }
    match (result, cleanup) {
        (Err(e), _) => Err(e),
        (Ok(()), Err(e)) => Err(e),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// Put the terminal back the way we found it, attempting EVERY step even if an
/// earlier one fails. The old chain used `?` between steps, so one failure
/// skipped the rest; and it never sent `DisableBracketedPaste`, leaving the
/// shell in bracketed-paste mode after exit (a paste then showed `ESC[200~…`).
fn teardown_terminal(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    saved_stderr: bool,
) -> anyhow::Result<()> {
    let mut first: Option<anyhow::Error> = None;
    if let Err(e) = execute!(terminal.backend_mut(), crossterm::event::DisableBracketedPaste) {
        first = Some(e.into());
    }
    if let Err(e) = execute!(terminal.backend_mut(), LeaveAlternateScreen) {
        if first.is_none() {
            first = Some(e.into());
        }
    }
    if let Err(e) = terminal.show_cursor() {
        if first.is_none() {
            first = Some(e.into());
        }
    }
    if let Err(e) = disable_raw_mode() {
        if first.is_none() {
            first = Some(e.into());
        }
    }
    restore_stderr(saved_stderr);
    match first {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Point the diagnostics at `<data_root>/logs/tui.log` for the duration of the
/// TUI.
///
/// Until v1.1.18 this redirected **fd 2** with `dup`/`dup2`. Those are Unix
/// syscalls, so `close-cli` did not compile for Windows — the source package
/// was not neutral even though no part of the TUI needs a Unix. The mechanism
/// is now the subscriber's writer (`crate::log_sink`), which is plain std.
///
/// Returns whether a log file was opened. Losing it is not a reason to refuse
/// to start; the terminal simply keeps the diagnostics.
fn redirect_stderr_to_log() -> bool {
    crate::log_sink::install().is_ok()
}

fn restore_stderr(installed: bool) {
    if installed {
        crate::log_sink::uninstall();
    }
}

/// Apply `[tools] sandbox` to the process-global policy.
///
/// Extracted from the worker so a test can drive it without a terminal. The bug
/// this exists for was never "`set_mode` is broken" — it was "the TUI never
/// called it", so a correct `set_mode` and a correct `sandbox show` could both
/// pass while every write outside the workspace was still refused.
fn apply_sandbox_policy(cfg: &close_core::config::Config) {
    // v4.0.4: also push [tools] tool_concurrency / tool_queue_* and the
    // per-tool timeout ceilings, which the GUI boot path configured but the
    // terminal never did.
    cfg.tools.apply_process_runtime();
}

/// Provider id the terminal starts on for `cfg`.
///
/// Same precedence as the worker: active profile → legacy `[model]` → first
/// profile → first `[[providers]]` entry → mock. The settings row compares
/// against this (and the worker's Ready status) so the row always holds an id
/// that is actually in its choice list.
pub(crate) fn initial_provider_id(cfg: &close_core::config::Config) -> String {
    if let Some(name) = cfg.model.as_ref().and_then(|m| m.active_profile.as_deref()) {
        if cfg.profiles.iter().any(|p| p.name == name) {
            return name.to_string();
        }
    }
    if cfg.model.is_some() {
        return "user-model".to_string();
    }
    if let Some(p) = cfg.profiles.first() {
        return p.name.clone();
    }
    if let Some(p) = cfg.providers.first() {
        return p.id.clone();
    }
    "mock".to_string()
}

/// Provider ids the settings model row can cycle through: the legacy `[model]`
/// pseudo-id, every `[[profiles]]` name, then every `[[providers]]` id.
pub(crate) fn model_choices_for_config(cfg: &close_core::config::Config) -> Vec<String> {
    let mut choices: Vec<String> = Vec::new();
    if cfg.model.is_some() {
        choices.push("user-model".to_string());
    }
    for p in &cfg.profiles {
        if !p.name.is_empty() && !choices.contains(&p.name) {
            choices.push(p.name.clone());
        }
    }
    for p in &cfg.providers {
        if !p.id.is_empty() && !choices.contains(&p.id) {
            choices.push(p.id.clone());
        }
    }
    choices
}

type ProviderRegistryRef = std::sync::Arc<close_core::provider::ProviderRegistry>;

fn register_profile_provider(
    cfg: &close_core::config::Config,
    providers: &ProviderRegistryRef,
    pr: &close_core::config::ModelProfile,
) -> anyhow::Result<(String, String)> {
    use close_core::providers::build_provider_with;
    let id = pr.name.clone();
    let timeout = cfg.tools.timeout_secs.max(60) as u64;
    let thinking_wire = cfg.thinking_wire_for_profile(pr);
    let built = build_provider_with(Some(cfg), pr, id.clone(), timeout, 3, None, true, &thinking_wire)?;
    providers.register_boxed(built);
    Ok((id, pr.model.clone()))
}

fn register_legacy_model_provider(
    cfg: &close_core::config::Config,
    providers: &ProviderRegistryRef,
) -> anyhow::Result<(String, String)> {
    use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
    let Some(m) = &cfg.model else {
        anyhow::bail!("Provider 'user-model' not found in config");
    };
    // Neutral placeholders only: no vendor or official endpoint is assumed
    // when the user has not configured a model yet.
    let model_name = if m.model_name.is_empty() {
        "custom-model".to_string()
    } else {
        m.model_name.clone()
    };
    let p = OpenAIProvider::new(OpenAIConfig {
        id: "user-model".to_string(),
        base_url: m.base_url.clone(),
        api_key: if m.api_key.is_empty() { None } else { Some(m.api_key.clone()) },
        model: model_name.clone(),
        // v4.0.4: same [tools].timeout_secs budget the profile and GUI paths
        // use (the legacy [model] path used to hardcode 60 s).
        timeout_secs: cfg.tools.timeout_secs.max(60) as u64,
        max_retries: m.max_retries, extra_headers: Vec::new() })?;
    // The profile's declared dialect decides how thinking reaches the wire.
    // Without it the provider re-detects from URL + model id: right for a
    // first-party endpoint, wrong for an aggregator that serves the same id
    // behind a different thinking surface.
    let p = match active_profile(cfg) {
        Some(pr) if pr.model == model_name => {
            p.with_thinking_wire(cfg.thinking_wire_for_profile(pr))
        }
        _ => p,
    };
    providers.register(p);
    Ok(("user-model".to_string(), model_name))
}

fn register_provider_config(
    cfg: &close_core::config::Config,
    providers: &ProviderRegistryRef,
    pc: &close_core::config::ProviderConfig,
) -> anyhow::Result<(String, String)> {
    use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
    // v4.0.4: honor [tools].timeout_secs here too; from_provider_config hardcodes 600.
    let mut oc = OpenAIConfig::from_provider_config(pc);
    oc.timeout_secs = cfg.tools.timeout_secs.max(60) as u64;
    let p = OpenAIProvider::new(oc)?;
    providers.register(p);
    Ok((pc.id.clone(), pc.model.clone()))
}

/// Build and register the provider for a worker turn or a live model switch.
///
/// `wanted = None` resolves the starting provider (active profile → `[model]` →
/// first profile → first provider → mock); `Some(id)` switches to a profile
/// name, a `[[providers]]` id, or `user-model`. The old worker ignored
/// `[[profiles]]` entirely and could not rebuild `user-model`, so a config made
/// only by `close models add` answered as mock and choosing the model row
/// always failed.
fn register_worker_provider(
    cfg: &close_core::config::Config,
    providers: &ProviderRegistryRef,
    wanted: Option<&str>,
) -> anyhow::Result<(String, String)> {
    use close_core::provider::MockProvider;
    match wanted {
        Some(w) => {
            if w == "user-model" {
                if cfg.model.is_some() {
                    return register_legacy_model_provider(cfg, providers);
                }
                anyhow::bail!("Provider '{w}' not found in config");
            }
            if let Some(pr) = cfg.profiles.iter().find(|p| p.name == w) {
                return register_profile_provider(cfg, providers, pr);
            }
            if let Some(pc) = cfg.providers.iter().find(|p| p.id == w) {
                return register_provider_config(cfg, providers, pc);
            }
            anyhow::bail!("Provider '{w}' not found in config");
        }
        None => {
            if let Some(name) = cfg.model.as_ref().and_then(|m| m.active_profile.as_deref()) {
                if let Some(pr) = cfg.profiles.iter().find(|p| p.name == name) {
                    return register_profile_provider(cfg, providers, pr);
                }
            }
            if cfg.model.is_some() {
                return register_legacy_model_provider(cfg, providers);
            }
            if let Some(pr) = cfg.profiles.first() {
                return register_profile_provider(cfg, providers, pr);
            }
            if let Some(pc) = cfg.providers.first() {
                return register_provider_config(cfg, providers, pc);
            }
            providers.register(MockProvider::new("mock", "mock-model", "[Mock] No provider configured."));
            Ok(("mock".to_string(), "mock".to_string()))
        }
    }
}

/// Parse a narration wire event: `{"type":"narration","text":"..."}` (with
/// optional identity fields). Returns the non-empty text.
pub(crate) fn parse_narration_json(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if let Some(t) = v.get("type").and_then(|x| x.as_str()) {
        if t != "narration" {
            return None;
        }
    }
    let text = v.get("text")?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// v4.3.1: store one buffered reasoning segment as an assistant row carrying
/// the `reasoning` column (the GUI's shape), so history replay keeps the
/// per-step order between Thinking blocks and tool rows.
fn persist_reasoning_segment(
    db: &close_gui::db::Db,
    session: &str,
    buf: &parking_lot::Mutex<String>,
) {
    let text = {
        let mut b = buf.lock();
        std::mem::take(&mut *b)
    };
    if session.is_empty() || text.trim().is_empty() {
        return;
    }
    let ts = crate::parity::now_iso();
    if let Ok(id) = db.add_message(session, "assistant", "", None, &ts) {
        let _ = db.set_message_reasoning(id, &text);
    }
}

/// Bound the tool output stored in a TUI session row the same way the CLI
/// does, so a replay in the GUI shows the same head + truncation note.
fn persisted_tool_result(out: &str) -> String {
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

/// Build the agent runtime and run the ReAct loop for each user message.
fn agent_worker(
    rx: Receiver<UserInput>,
    tx: Sender<AgentEvent>,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::Arc;
    use close_core::agent::Agent;
    use close_core::config::Config;
    use close_core::provider::ProviderRegistry;

    // Build providers from config with the same precedence the CLI uses:
    // active profile → [model] → first [[profiles]] → first [[providers]] →
    // mock.
    let cfg = Config::load_user_config().unwrap_or_else(|_| Config::load_auto());

    // The sandbox tier is process-global and its cell defaults to `workspace`.
    // Every other Agent path (`ask` via `run_agent_in`, `fix`, the GUI) applies
    // the configured tier first; the TUI did not, so `[tools] sandbox = "danger"`
    // was read by `close sandbox show` and then ignored — writes stayed refused.
    apply_sandbox_policy(&cfg);
    // v3.1.2: long-term project memory feeds this worker's system prompt.
    let _ = close_core::memory_store::activate_for_thread();

    let providers = Arc::new(ProviderRegistry::new());

    let (provider_id, model_name) = match register_worker_provider(&cfg, &providers, None) {
        Ok(v) => v,
        Err(e) => {
            let _ = tx.send(AgentEvent::Error(format!("provider init failed: {e}")));
            providers.register(close_core::provider::MockProvider::new(
                "mock",
                "mock-model",
                "[Mock] No provider configured.",
            ));
            ("mock".to_string(), "mock".to_string())
        }
    };

    // v3.1.1 (G07): TUI == GUI. Same shared tool surface (built-ins, recall,
    // close_*, bridges, MCP, WASM plugins, bg_*) over the same SQLite store.
    let state = match close_cli::shared::open_headless_state() {
        Ok(s) => s,
        Err(e) => {
            let _ = tx.send(AgentEvent::Error(format!(
                "shared runtime unavailable: {e}; using a temporary database for this session"
            )));
            let dir = std::env::temp_dir().join(format!("close-tui-fallback-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let db = close_gui::db::Db::open_at(&dir.join("close.db"))
                .expect("temporary fallback database must open");
            close_cli::shared::state_from_db(db)
        }
    };
    let tools = close_cli::shared::build_registry(state.clone(), providers.clone());

    // v3.1.1 (F-G3-03): tool rows belong in the shared session database, just
    // like the CLI and GUI. The worker owns the same Db handle; the current
    // conversation id arrives via UserInput::Session before each turn.
    let db = state.db.clone();
    let session_cell: std::sync::Arc<parking_lot::Mutex<String>> =
        std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
    type ToolRowIds = parking_lot::Mutex<std::collections::HashMap<String, i64>>;
    let tool_rows: std::sync::Arc<ToolRowIds> =
        std::sync::Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new()));

    let tx_trace = tx.clone();
    let tx_delta = tx.clone();
    // v5.0.0: model self-narration. `[SAY] ...` lines are extracted from the
    // streamed text before it reaches the transcript; the rest is ordinary
    // Delta. SayGuard applies the per-turn cap and near-duplicate filter.
    let say_stream = std::sync::Arc::new(parking_lot::Mutex::new(
        close_core::narration::SayStream::new(),
    ));
    let say_guard = std::sync::Arc::new(parking_lot::Mutex::new(
        close_core::narration::SayGuard::default(),
    ));
    let say_stream_delta = say_stream.clone();
    let say_guard_delta = say_guard.clone();
    let tx_narration = tx.clone();
    // v5.1.0: visible text streamed in the current step, buffered so a tool
    // boundary can persist it BEFORE the tool row (history replay keeps prose
    // and tool rows interleaved in true arrival order, matching the GUI).
    let persist_buf: std::sync::Arc<parking_lot::Mutex<String>> =
        std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
    let persist_buf_start = persist_buf.clone();
    let tx_reasoning = tx.clone();
    // v4.3.1: the reasoning segment in flight. Flushed into the session at
    // every tool-call boundary and at turn end, so replay keeps each step's
    // thinking next to the tool call it produced.
    let reasoning_buf: std::sync::Arc<parking_lot::Mutex<String>> =
        std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
    // Every field the GUI sets, the terminal sets too. The remaining
    // `..Default::default()` is only for fields neither side sets.
    //
    // This was not cosmetic parity. `max_steps: 8` was a hard number while the
    // GUI passes the configured cap (`usize::MAX` when unset), so a long task
    // simply stopped in the terminal. `temperature`, `vision_enabled`,
    // `autonomy_level`, `paranoid_mode`, `trust_mode` and the two timeouts decide
    // what the model is asked and what it is allowed to do — the same config file
    // produced different behaviour depending on which client you opened.
    let ac = build_agent_config(&cfg, &provider_id);

    let mut agent = Agent::new(providers.clone(), tools.clone(), ac)
    .with_cancel(cancel_flag)
    // v4.0.0 (P1-2): the TUI installs the same fail-closed write-ahead
    // checkpoints as the GUI/CLI runtime, keyed to the session the worker is
    // currently showing. A checkpoint write failure prevents the request or
    // tool body from running.
    .with_before_request({
        let db = db.clone();
        let session_cell = session_cell.clone();
        move |step: u32| -> anyhow::Result<()> {
            let session = session_cell.lock().clone();
            if session.is_empty() {
                return Ok(());
            }
            let ts = crate::parity::now_iso();
            db.checkpoint_before_request(&session, step as u64, None, &ts)
                .map_err(|e| anyhow::anyhow!("session checkpoint failed: {e}"))
        }
    })
    .with_before_tool({
        let db = db.clone();
        let session_cell = session_cell.clone();
        move |call_id: &str, name: &str, args: &str| -> anyhow::Result<()> {
            let session = session_cell.lock().clone();
            if session.is_empty() {
                return Ok(());
            }
            let ts = crate::parity::now_iso();
            db.checkpoint_before_tool(&session, call_id, name, args, &ts)
                .map_err(|e| anyhow::anyhow!("tool checkpoint failed: {e}"))
        }
    })
    .with_tool_start({
        let db = db.clone();
        let session_cell = session_cell.clone();
        let rows = tool_rows.clone();
        let reasoning_buf = reasoning_buf.clone();
        let persist_buf = persist_buf.clone();
        let tx_start = tx.clone();
        move |call_id, name, args| {
            // v5.0.0: tell the UI a call STARTED before the session guard, so
            // a brand-new conversation also gets a live "Reading x" summary.
            let _ = tx_start.send(AgentEvent::ToolCallStarted {
                tool: name.to_string(),
                args: args.to_string(),
            });
            let session = session_cell.lock().clone();
            if session.is_empty() {
                return;
            }
            persist_reasoning_segment(&db, &session, &reasoning_buf);
            // v5.1.0: persist the assistant paragraph that streamed before this
            // call BEFORE inserting the tool row, so the session database keeps
            // text -> tool -> text order on replay.
            {
                let text = {
                    let mut b = persist_buf.lock();
                    std::mem::take(&mut *b)
                };
                let text = close_core::agent::strip_done_markers(text);
                if !text.trim().is_empty() {
                    let ts = crate::parity::now_iso();
                    let _ = db.add_message(&session, "assistant", &text, None, &ts);
                }
            }
            let meta = serde_json::json!([{
                "name": name,
                "status": "running",
                "call_id": call_id,
                "args": args,
            }]);
            let ts = crate::parity::now_iso();
            if let Ok(id) =
                db.add_message(&session, "tool", &format!("{name} running"), Some(&meta), &ts)
            {
                rows.lock().insert(call_id.to_string(), id);
            }
        }
    })
    .with_compaction_engine(std::sync::Arc::new(cfg.compaction_engine()))
    .with_tool_trace({
        let db = db.clone();
        let session_cell = session_cell.clone();
        let rows = tool_rows.clone();
        move |call_id, name, args, status, ms, result| {
        // v3.1.1: carry the SAME bounded result preview the GUI receives, so a
        // failed row prints "failed: <reason>" (and a successful row carries
        // the same derived counts) instead of a bare "failed".
        let _ = tx_trace.send(AgentEvent::ToolCall(
            name.to_string(),
            args.to_string(),
            status == "ok",
            ms,
            Some(close_gui::events::truncate_output(result)),
        ));
        // v3.1.1 (F-G3-03): persist the same metadata the CLI writes — the row
        // created by with_tool_start is updated in place so replay in the GUI
        // shows the tool card with args, status, result and error.
        let session = session_cell.lock().clone();
        if !session.is_empty() {
            let shown = persisted_tool_result(result);
            let err = if status == "ok" {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(shown.clone())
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
                    let ts = crate::parity::now_iso();
                    let _ = db.add_message(&session, "tool", &content, Some(&meta), &ts);
                }
            }
        }
        // The arguments are the model's claim; the ledger's result is what
        // was accepted. Follow the result so a refused completion cannot show
        // as done (or create a second in-progress row) in the terminal.
        if name == "todo_write" && status == "ok" {
            if let Some(items) = app::parse_todos_result(result) {
                let _ = tx_trace.send(AgentEvent::TodoList(items));
            }
        }
        }
    })
    // P-fix: stream model output live into the TUI.
    .with_text_delta(move |text| {
        let (visible, notes) = say_stream_delta.lock().push(text);
        if !visible.is_empty() {
            {
                let mut b = persist_buf.lock();
                if b.len() < 200_000 {
                    b.push_str(&visible);
                }
            }
            let _ = tx_delta.send(AgentEvent::Delta(visible));
        }
        for raw in notes {
            if let Some(note) = say_guard_delta.lock().admit(&raw) {
                let _ = tx_narration.send(AgentEvent::Narration(note));
            }
        }
    })
    // v4.3.0: stream the model's reasoning/thinking deltas too, in their own
    // block, instead of dropping them at the worker boundary.
    // v4.3.1: also buffer them per segment so the session stores the order.
    .with_reflection({
        let reasoning_buf = reasoning_buf.clone();
        move |text| {
            {
                let mut b = reasoning_buf.lock();
                if b.len() < 24_000 {
                    b.push_str(text);
                }
            }
            let _ = tx_reasoning.send(AgentEvent::ReasoningDelta(text.to_string()));
        }
    })
    // ask_user: the tool runs on THIS thread and blocks until an answer comes
    // back, so the router ships the question to the UI and parks on the reply
    // channel. With no router the tool failed every call with "no UI available
    // (headless/CLI mode)" — the terminal could not be asked anything.
    .with_ask({
        let tx_ask = tx.clone();
        move |req: close_core::tools::ask_user::AskRequest| {
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            tx_ask
                .send(AgentEvent::Ask {
                    question: req.question,
                    options: req.options,
                    reply: reply_tx,
                })
                .map_err(|_| anyhow::anyhow!("the terminal closed before the question was shown"))?;
            match reply_rx.recv() {
                Ok(Ok(answer)) => Ok(answer),
                Ok(Err(e)) => Err(anyhow::anyhow!(e)),
                Err(_) => Err(anyhow::anyhow!(
                    "the terminal closed before the question was answered"
                )),
            }
        }
    })
    // Approval: notify-only. The decision comes back through the global
    // `approval::resolve` from the UI thread, so nothing here blocks. Without
    // this every intercepted call returned Decision::Unavailable, i.e. the
    // terminal silently refused work the app would have asked about.
    .with_approval_router({
        let tx_appr = tx.clone();
        std::sync::Arc::new(move |view: &close_core::approval::ApprovalView| {
            let _ = tx_appr.send(AgentEvent::Approval(Box::new(view.clone())));
        })
    })
    // v3.2 (agent loop parity): surface loop phase/queue and retry notices on
    // the terminal status row, mirroring the GUI's loop-state chip.
    .with_event_sink({
        let tx_loop = tx.clone();
        let seen_narration_calls =
            std::sync::Arc::new(parking_lot::Mutex::new(std::collections::HashSet::<String>::new()));
        move |json: &str| {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
                return;
            };
            match v.get("type").and_then(|t| t.as_str()) {
                Some("loop_state") => {
                    let _ = tx_loop.send(AgentEvent::LoopState {
                        turn: v.get("turn").and_then(|x| x.as_u64()).unwrap_or(0),
                        step: v.get("step").and_then(|x| x.as_u64()).unwrap_or(0),
                        phase: v
                            .get("phase")
                            .and_then(|x| x.as_str())
                            .unwrap_or("idle")
                            .to_string(),
                        queued_turn: v.get("queued_turn").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
                        queued_step: v.get("queued_step").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
                    });
                }
                Some("retry_scheduled") => {
                    let _ = tx_loop.send(AgentEvent::Retry {
                        retry: v.get("retry").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                        max_retries: v.get("max_retries").and_then(|x| x.as_u64()).map(|x| x as u32),
                        delay_ms: v.get("delay_ms").and_then(|x| x.as_u64()).unwrap_or(0),
                        code: v
                            .get("code")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string(),
                        started: false,
                    });
                }
                Some("retry_started") => {
                    let _ = tx_loop.send(AgentEvent::Retry {
                        retry: v.get("retry").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                        max_retries: None,
                        delay_ms: 0,
                        code: String::new(),
                        started: true,
                    });
                }
                Some("narration") => {
                    // v5.0.0: model-authored narration side note. Dedupe by
                    // call_id when the transport supplies one; the App also
                    // dedupes by text and caps the count per turn.
                    let call_id = v.get("call_id").and_then(|x| x.as_str()).unwrap_or("");
                    if !call_id.is_empty() {
                        let mut seen = seen_narration_calls.lock();
                        if !seen.insert(call_id.to_string()) {
                            return;
                        }
                    }
                    if let Some(text) = parse_narration_json(json) {
                        let _ = tx_loop.send(AgentEvent::Narration(text));
                    }
                }
                _ => {}
            }
        }
    });
    // v5.3.0: the complete model/profile snapshot the status bar shows.
    let mut model_info = model_info_for(&cfg, &provider_id, &model_name);
    // Announce ready
    let _ = tx.send(AgentEvent::Status(format!(
        "Ready · {} · tools={}",
        model_info.status_fields(),
        tools.read().len()
    )));

    // Persistent conversation history → cross-turn context.
    // v5.3.0: the conversation belongs to the session, not to one model. Each
    // completed turn replaces this with the complete transcript (assistant
    // tool-call steps, tool results, final reply), and a live model switch
    // changes model parameters only.
    let mut history: Vec<close_core::provider::ChatMessage> = vec![
        close_core::provider::ChatMessage::system(agent.system_prompt()),
    ];
    let mut current_session = String::new();
    for input in rx {
        match input {
            // v3.1.1 (G07): keep the shared runtime's conversation pointer in
            // step with the one the screen is showing, so recall / bg_* /
            // close_* act on THIS conversation.
            UserInput::Session(id) => {
                current_session = id;
                *session_cell.lock() = current_session.clone();
                close_gui::close_ops::set_turn_session(&current_session);
                close_core::automation::set_current_session(&current_session);
                state.set_active_session(current_session.clone());
            }
            UserInput::Compact => {
                // v4.0.0 (P1-1): /compact goes through the CompactionEngine
                // manual transaction with the session's model provider (reference
                // summarizeWithLlm); offline/no-model degrades explicitly to
                // the deterministic summarizer. The persisted checkpoint is a
                // real fold (compaction/end shadow range), matching the memory
                // history replacement below.
                let result = compact_history_engine_with(
                    &mut history,
                    &cfg,
                    Some((&providers, &provider_id)),
                );
                if result.folded == 0 {
                    let _ = tx.send(AgentEvent::Status(result.note));
                } else {
                    if let Some(text) = result.summary.as_deref() {
                        if !current_session.is_empty() {
                            if let Err(e) = state.db.add_compaction_replacement(
                                &current_session,
                                text,
                                &crate::parity::now_iso(),
                            ) {
                                let _ = tx.send(AgentEvent::Status(format!(
                                    "Compacted; saving the checkpoint failed: {e}"
                                )));
                            }
                        }
                    }
                    let note = if result.degraded {
                        format!(
                            "{} [deterministic fallback: {}]",
                            result.note,
                            result.degraded_reason.as_deref().unwrap_or("no model available")
                        )
                    } else {
                        result.note
                    };
                    let _ = tx.send(AgentEvent::Note(note));
                }
            }
            UserInput::Tools(query) => {
                let reply = tools_reply(&tools.read(), query.as_deref());
                match reply {
                    Ok(text) => {
                        let _ = tx.send(AgentEvent::Note(text));
                    }
                    Err(msg) => {
                        let _ = tx.send(AgentEvent::Status(msg));
                    }
                }
            }
            UserInput::StopJob(id) => {
                let tool = tools.read().tool("bg_stop");
                match tool {
                    Some(t) => match t.run(serde_json::json!({ "job_id": id, "force": true })) {
                        Ok(out) => {
                            let _ = tx.send(AgentEvent::Note(format!("bg_stop: {out}")));
                        }
                        Err(e) => {
                            let _ = tx.send(AgentEvent::Error(format!(
                                "Could not stop job '{id}': {e}"
                            )));
                        }
                    },
                    None => {
                        let _ = tx.send(AgentEvent::Error(
                            "bg_stop is not registered on this runtime".to_string(),
                        ));
                    }
                }
            }
            // Plan/Build is a kernel-side read-only switch, not a prompt hint.
            UserInput::Plan(on) => {
                agent.set_read_only(on);
                let _ = tx.send(AgentEvent::Status(
                    if on { "Plan mode (read-only)" } else { "Build mode" }.to_string(),
                ));
            }
            // Live, without a restart: `build_agent_config` runs once when the
            // worker starts, so a config edit alone would apply to the NEXT
            // session while this one kept answering at the old depth.
            UserInput::Reasoning { on, effort, label } => {
                agent.set_reasoning(on);
                if let Some(e) = effort {
                    agent.set_reasoning_effort(e);
                }
                model_info.reasoning = on;
                if let Some(e) = effort {
                    model_info.effort = Some(e.as_str().to_string());
                }
                // Echo the label the UI composed, not a rebuilt one: that
                // string is the only place the persistence outcome is told.
                let _ = tx.send(AgentEvent::Status(label));
                let _ = tx.send(AgentEvent::ModelInfo(Box::new(model_info.clone())));
            }
            UserInput::Model(model) => {
                // Switch to a profile name, a [[providers]] id, or the legacy
                // `user-model` pseudo-id; the same ids the settings sheet lists.
                match register_worker_provider(&cfg, &providers, Some(&model)) {
                    Ok((pid, display)) => {
                        // v5.3.0: refresh every model/profile parameter on the
                        // live agent (window + ladder, wire, reasoning, media,
                        // sampling) while leaving the conversation history
                        // untouched: the transcript belongs to the session.
                        agent.apply_provider_config(&cfg, &pid);
                        let (window, _thresholds) = window_for_switch(&cfg, &model);
                        model_info = model_info_for(&cfg, &pid, &display);
                        model_info.context_window = window;
                        model_info.context_used = estimate_history_tokens(&history);
                        let _ = tx.send(AgentEvent::Status(format!(
                            "Model switched to '{pid}' · {}",
                            model_info.status_fields()
                        )));
                    }
                    Err(e) => {
                        let _ = tx.send(AgentEvent::Error(format!("switch failed: {e}")));
                    }
                }
            }
            // The session the user opened replaces the conversation the model
            // continues from. Without this the transcript looked resumed while
            // the agent remembered nothing — the screen and the context had
            // drifted apart.
            UserInput::Resume(resume) => {
                let turns = resume.turns.len();
                history = history_for(agent.system_prompt(), &resume);
                model_info.context_used = estimate_history_tokens(&history);
                let _ = tx.send(AgentEvent::Status(format!(
                    "Resumed · {turns} message(s) of context{}",
                    if resume.summaries.is_empty() {
                        String::new()
                    } else {
                        format!(", {} summary", resume.summaries.len())
                    }
                )));
                let _ = tx.send(AgentEvent::ModelInfo(Box::new(model_info.clone())));
            }
            UserInput::Steer(text) => {
                let _ = agent.steer(text);
                let _ = tx.send(AgentEvent::Status(
                    "Steer queued — delivered at the next step boundary".to_string(),
                ));
            }
            UserInput::Inject(text) => {
                let _ = agent.inject(text);
                let _ = tx.send(AgentEvent::Status(
                    "Context injected — waits for the next step wake".to_string(),
                ));
            }
            UserInput::Followup(text) => {
                let _ = agent.followup(text);
                let _ = tx.send(AgentEvent::Status(
                    "Followup queued — opens the next turn".to_string(),
                ));
            }
            UserInput::Say(user_msg) => {
                close_gui::close_ops::set_turn_session(&current_session);
                state.set_active_session(current_session.clone());
                // Fresh journal key per turn (parity with `server.rs:2904`).
                agent.set_task_id(uuid::Uuid::new_v4().to_string());
                let _ = tx.send(AgentEvent::Thinking);
                // Each turn gets a fresh narration stream + anti-spam guard.
                *say_stream.lock() = close_core::narration::SayStream::new();
                *say_guard.lock() = close_core::narration::SayGuard::default();
                persist_buf_start.lock().clear();
                let start = std::time::Instant::now();
                // v4.0.0 (P1-2): open the turn in the session event log before
                // any model request or tool body.
                if !current_session.is_empty() {
                    let _ = db.begin_turn(&current_session, &crate::parity::now_iso());
                }

                let outcome = agent.run_continued(history.clone(), &user_msg);
                // v5.1.0: the final paragraph is persisted by the screen at
                // Done/Cancelled/Error; only tool-boundary paragraphs are
                // flushed here. Drop the remaining buffer so it cannot leak
                // into the next turn.
                persist_buf_start.lock().clear();
                // v5.0.0: release whatever the narration stream still holds
                // (an unclosed final `[SAY]` line becomes a note, the rest is
                // visible text) before the terminal event is announced.
                {
                    let (visible, notes) = say_stream.lock().finish();
                    if !visible.is_empty() {
                        let _ = tx.send(AgentEvent::Delta(visible));
                    }
                    for raw in notes {
                        if let Some(note) = say_guard.lock().admit(&raw) {
                            let _ = tx.send(AgentEvent::Narration(note));
                        }
                    }
                }
                // v4.3.1: persist the reasoning segment that led to the final
                // answer before Done/Error/Cancelled is announced, mirroring
                // the tool-call boundary flush above.
                if !current_session.is_empty() {
                    persist_reasoning_segment(&db, &current_session, &reasoning_buf);
                }
                // Close any tool row this turn left "running" (crash/cancel/error
                // paths), exactly like the CLI does after run_continued.
                if !current_session.is_empty() {
                    let _ = db.finalize_running_tool_rows(&current_session, "cancelled");
                    let (reason, usage) = match &outcome {
                        Ok(out) if out.cancelled => ("cancelled", Some(serde_json::json!({
                            "prompt_tokens": out.total_prompt_tokens,
                            "completion_tokens": out.total_completion_tokens,
                            "cache_read_tokens": out.total_cache_read_tokens,
                        }))),
                        // v4.0.3: the settled terminal decides the status, as
                        // in the GUI runtime (runtime.rs). A turn cut by the
                        // wall clock (or another failure) is NOT "completed":
                        // recording it so hid the timeout behind a normal Done.
                        Ok(out)
                            if matches!(
                                out.terminal,
                                close_core::turn_outcome::Terminal::Failed { .. }
                            ) =>
                        {
                            ("failed", Some(serde_json::json!({
                                "prompt_tokens": out.total_prompt_tokens,
                                "completion_tokens": out.total_completion_tokens,
                                "cache_read_tokens": out.total_cache_read_tokens,
                            })))
                        }
                        Ok(out) => ("completed", Some(serde_json::json!({
                            "prompt_tokens": out.total_prompt_tokens,
                            "completion_tokens": out.total_completion_tokens,
                            "cache_read_tokens": out.total_cache_read_tokens,
                        }))),
                        Err(_) => ("error", None),
                    };
                    let _ = db.end_turn(&current_session, reason, usage, &crate::parity::now_iso());
                }

                match outcome {
                    Ok(mut out) => {
                        // v5.3.0: the outcome carries the complete turn transcript
                        // (assistant tool-call steps, tool results, final reply).
                        // Storing it — instead of only user + final assistant text —
                        // keeps tool history across turns and across model switches.
                        if !out.transcript.is_empty() {
                            history = std::mem::take(&mut out.transcript);
                        } else {
                            history.push(close_core::provider::ChatMessage::user(&user_msg));
                            if !out.cancelled || !out.answer.trim().is_empty() {
                                history.push(close_core::provider::ChatMessage::assistant(
                                    out.answer.clone(),
                                ));
                            }
                        }
                        // The status bar's context usage follows this turn's last
                        // provider-reported prompt size, or an estimate when the
                        // provider returned no usage.
                        model_info.context_used = out
                            .usage
                            .map(|u| u.prompt_tokens)
                            .filter(|n| *n > 0)
                            .unwrap_or_else(|| estimate_history_tokens(&history));
                        let _ = tx.send(AgentEvent::ModelInfo(Box::new(model_info.clone())));
                        if out.cancelled {
                            // v3.1.1 (F-G3-02): the screen stays open; the UI
                            // marks the row stopped and restores the composer.
                            let _ = tx.send(AgentEvent::Cancelled { answer: out.answer });
                        } else if let close_core::turn_outcome::Terminal::Failed {
                            stage,
                            cause,
                        } = &out.terminal
                        {
                            // v4.0.3: show WHY the turn failed (e.g. the wall
                            // clock) instead of rendering the partial text as a
                            // normal Done answer. The Error handler commits and
                            // persists the streamed partial text first.
                            let _ = tx.send(AgentEvent::Error(format!(
                                "Turn failed ({stage}): {cause}"
                            )));
                        } else {
                            let _ = tx.send(AgentEvent::Done {
                                answer: out.answer,
                                steps: out.steps,
                                tool_calls: out.tool_calls,
                                duration_ms: out.duration_ms,
                            });
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(AgentEvent::Error(e.to_string()));
                    }
                }
                let _ = start;
            }
        }
    }
}

/// One `/compact` round's result: what it folded and the note for the user.
#[derive(Debug)]
pub(crate) struct CompactResult {
    pub folded: usize,
    pub note: String,
    pub summary: Option<String>,
    /// "model" | "deterministic" | "none"
    pub summarizer: &'static str,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
}

/// Run one real compaction round over the worker's in-memory history.
/// Folds older messages into the core's checkpoint summary while keeping the
/// system prompt, the original user turn and the newest `keep_recent` messages.
pub(crate) fn compact_history(
    history: &mut Vec<close_core::provider::ChatMessage>,
    window: usize,
    keep_recent: usize,
) -> CompactResult {
    use close_core::agent::{compact_messages_with_report, CompactLevel, COMPACT_MARKER};
    use close_core::provider::Role;
    let (compacted, report) =
        compact_messages_with_report(history, window, keep_recent, CompactLevel::Auto);
    let folded = report.summarized + report.dropped + report.truncated;
    if folded == 0 {
        return CompactResult {
            folded: 0,
            note: "Nothing to compact yet — the conversation is still within the recent window"
                .to_string(),
            summary: None,
            summarizer: "none",
            degraded: false,
            degraded_reason: None,
        };
    }
    let summary = compacted
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::System && m.content.starts_with(COMPACT_MARKER))
        .map(|m| m.content.clone());
    *history = compacted.messages;
    CompactResult {
        folded,
        note: format!(
            "Context compacted: {} message(s) summarized, {} dropped, {} tool output(s) shortened; {} kept ({} -> {} est. tokens).",
            report.summarized,
            report.dropped,
            report.truncated,
            report.kept,
            report.tokens_before,
            report.tokens_after
        ),
        summary,
        summarizer: "deterministic",
        degraded: true,
        degraded_reason: Some("mechanical window compaction".into()),
    }
}

/// v3.1.2: engine-backed manual compaction for the TUI /compact command.
///
/// Runs one idle-session compact_now transaction through the shared
/// CompactionEngine (durable start/summary/replacement/end bracket, selected
/// span stability, shrink check) and keeps the legacy result shape the TUI
/// renders. Expected failures surface their ManualCompactionErrorCode text.
pub(crate) fn compact_history_engine(
    history: &mut Vec<close_core::provider::ChatMessage>,
    cfg: &close_core::config::Config,
) -> CompactResult {
    compact_history_engine_with(history, cfg, None)
}

/// v4.0.0 (P1-1): engine-backed manual compaction with the session's model
/// provider; degrades to the deterministic summarizer with a reason when no
/// provider is supplied/configured or the model call fails.
pub(crate) fn compact_history_engine_with(
    history: &mut Vec<close_core::provider::ChatMessage>,
    cfg: &close_core::config::Config,
    provider: Option<(&std::sync::Arc<close_core::provider::ProviderRegistry>, &str)>,
) -> CompactResult {
    use close_core::compaction_engine::{
        execute_compact_command, is_compact_checkpoint_text, CancelToken, CompactionCall,
        CompactionSession, ProviderSummarizer, ResilientSummarizer, SummaryModeState,
    };
    let engine = cfg.compaction_engine();
    let mut session = CompactionSession::new();
    session.sync_from_messages(history, &[]);
    let cancel = CancelToken::new();
    let tools: Vec<close_core::tool::ToolSpec> = Vec::new();
    let mode_state = SummaryModeState::default();
    let provider_summarizer = provider.map(|(reg, pid)| {
        ProviderSummarizer::new(std::sync::Arc::clone(reg), pid.to_string())
    });
    let model_ready = match (&provider_summarizer, provider) {
        (Some(_), Some((reg, pid))) => pid != "mock" && reg.get(pid).is_some(),
        _ => false,
    };
    let summarizer = match (&provider_summarizer, provider) {
        (Some(primary), Some((_, pid))) if model_ready => {
            let _ = pid;
            ResilientSummarizer::model(primary, &mode_state)
        }
        _ => ResilientSummarizer::unavailable(
            "no model provider available for TUI compaction; used the deterministic summarizer",
            &mode_state,
        ),
    };
    let call = CompactionCall::new(&summarizer, &cancel, &tools);
    let outcome = execute_compact_command(
        &engine,
        &mut session,
        &call,
        "",
        Some("tui-compact".to_string()),
    );
    let used_model = mode_state.used_model();
    let fallback_reason = mode_state.fallback_reason();
    match outcome.result.clone() {
        Some(res) => {
            *history = session.to_messages();
            let summary = history
                .iter()
                .rev()
                .find(|m| is_compact_checkpoint_text(&m.content))
                .map(|m| m.content.clone());
            CompactResult {
                folded: res.shadowed_seqs.len(),
                note: outcome.text,
                summary,
                summarizer: if used_model { "model" } else { "deterministic" },
                degraded: !used_model,
                degraded_reason: if used_model { None } else { fallback_reason },
            }
        }
        None => CompactResult {
            folded: 0,
            note: outcome.text,
            summary: None,
            summarizer: "none",
            degraded: false,
            degraded_reason: None,
        },
    }
}

/// Render `/tools` / `/tools <name>` from the shared registry.
pub(crate) fn tools_reply(
    reg: &close_core::tool::ToolRegistry,
    query: Option<&str>,
) -> Result<String, String> {
    match query {
        None => {
            let specs = reg.specs();
            let names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
            Ok(format!("Tools ({}): {}", names.len(), names.join(", ")))
        }
        Some(name) => {
            let name = name.trim();
            match reg.spec(name) {
                Some(spec) => {
                    let params =
                        serde_json::to_string_pretty(&spec.parameters).unwrap_or_default();
                    Ok(format!(
                        "Tool {}: {}\nParameters: {}",
                        spec.name, spec.description, params
                    ))
                }
                None => Err(format!(
                    "Unknown tool '{name}' — use /tools to list registered tools"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tier from config must actually reach the process-global policy, and
    /// an unknown value must still land on the SAFE default rather than tasting
    /// as "danger".
    #[test]
    fn the_tui_maps_the_configured_tier_onto_the_policy() {
        use close_core::config::Config;
        use close_core::sandbox::{self, SandboxMode};

        // The sandbox tier is process-global: serialise against the other
        // tests that set or read it (the settings persistence row, worker
        // boot), or a parallel run sees the other test's tier.
        let _lock = TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = sandbox::mode();
        let mut cfg = Config::default();
        for (value, want) in [
            ("danger", SandboxMode::Danger),
            ("workspace", SandboxMode::Workspace),
            ("read-only", SandboxMode::ReadOnly),
            ("not-a-tier", SandboxMode::Workspace),
        ] {
            cfg.tools.sandbox = value.to_string();
            apply_sandbox_policy(&cfg);
            assert_eq!(sandbox::mode(), want, "sandbox = {value:?}");
        }
        sandbox::set_mode(prev.as_str());
    }

    /// Deleting the call site would leave the test above green — it only proves
    /// the helper works. This one is tied to the real path: the worker must
    /// apply the tier, and must do it before the Agent is built.
    #[test]
    fn agent_worker_applies_the_tier_before_building_the_agent() {
        let src = include_str!("mod.rs");
        let worker = src.split("fn agent_worker").nth(1).expect("agent_worker exists");

        // Line-based, not `find`: a commented-out call still contains the
        // substring, so `find` would report green for `// apply_sandbox_policy`
        // (verified by injection). Require an uncommented line that *is* the call.
        let (call_line, _) = worker
            .lines()
            .enumerate()
            .find(|(_, l)| l.trim_start().starts_with("apply_sandbox_policy(&cfg);"))
            .expect("agent_worker must CALL apply_sandbox_policy(&cfg), not merely mention it");

        let agent_line = worker
            .lines()
            .position(|l| l.contains("Agent::new("))
            .expect("Agent::new in worker");
        assert!(
            call_line < agent_line,
            "the tier must be applied before the Agent is constructed"
        );
    }
}

/// The model profile the app resolves for this config.
///
/// This is the `active_profile` branch of the app's `resolve_session_profile`
/// (`runtime.rs:51`). The app checks a session-bound profile *first*
/// (`runtime.rs:50`); the terminal does not read that one. `[model].active_profile`
/// is the only source here, which is how the same `config.toml` used to make the
/// app think and the terminal answer from memory.
pub(crate) fn active_profile<'a>(
    cfg: &'a close_core::config::Config,
) -> Option<&'a close_core::config::ModelProfile> {
    let name = cfg.model.as_ref()?.active_profile.as_ref()?;
    cfg.profiles.iter().find(|p| &p.name == name)
}

/// `(reasoning, effort)` — the two fields every `ChatRequest` carries.
///
/// Mirrors `resolve_reasoning_with` (`runtime.rs:186`) and the loopback gate
/// (`runtime.rs:1198`). The gate matters twice over: the provider sends no
/// thinking knobs at all to a user-operated endpoint
/// (`openai_provider.rs:1992`), so claiming "thinking on" there would change
/// only what we report, never what the model does.
pub(crate) fn effective_reasoning(
    cfg: &close_core::config::Config,
) -> (bool, Option<close_core::config::ReasoningEffort>) {
    // v4.0.4: the resolver now lives in close-core so the TUI, the CLI ask /
    // headless engines, automation and the GUI all share one answer.
    cfg.effective_reasoning()
}

/// The one-line status for a thinking/effort change, including where it landed.
///
/// Extracted so the wording is testable without touching the user's config:
/// `saved == false` is the case that used to reach the screen as nothing at all.
pub(crate) fn reasoning_label(kind: &str, value: &str, saved: bool) -> String {
    format!(
        "{kind}: {value} · {}",
        if saved {
            "saved to the active profile"
        } else {
            "this session only - no active model profile to persist to"
        }
    )
}

/// The label for a `persist_thinking` RESULT, not just its boolean.
///
/// `persist_thinking` returns `Ok(false)` when there is no active profile
/// (session-only, as advertised) but `Err` when the config could not be read
/// or written. Collapsing both through `unwrap_or(false)` told a user whose
/// config was broken that they had no active model profile — the wrong cause.
pub(crate) fn reasoning_label_from(
    kind: &str,
    value: &str,
    saved: &anyhow::Result<bool>,
) -> String {
    match saved {
        Ok(v) => reasoning_label(kind, value, *v),
        Err(e) => format!("{kind}: {value} · this session only - could not save: {e:#}"),
    }
}

/// Map the user config onto the agent, field for field.
///
/// The terminal builds its agent once, so this function is the whole of the
/// "same config, same behaviour" claim. It exists as a function rather than an
/// inline literal so a test can hold it to that.
/// v5.2.1: the context window (and pressure ladder) of the provider a live
/// model switch selects. The terminal builds its agent once, so a switch must
/// refresh both or every model shares the window of the model it started on.
fn window_for_switch(
    cfg: &close_core::config::Config,
    wanted: &str,
) -> (usize, close_core::context_budget::Thresholds) {
    // The same selection view the live agent applies, so the status bar and the
    // agent can never resolve different windows for the same model.
    let view = cfg.for_provider(wanted);
    let window = view.context_window();
    let thresholds = view.context_thresholds();
    (window as usize, thresholds)
}

/// Endpoint URL for the selected provider id (profile name, `user-model`, or
/// a `[[providers]]` id).
pub(crate) fn endpoint_for_provider(cfg: &close_core::config::Config, provider_id: &str) -> String {
    if provider_id == "user-model" {
        cfg.model
            .as_ref()
            .map(|m| m.base_url.clone())
            .unwrap_or_default()
    } else if let Some(p) = cfg.profiles.iter().find(|p| p.name == provider_id) {
        p.base_url.clone()
    } else if let Some(pc) = cfg.providers.iter().find(|p| p.id == provider_id) {
        pc.base_url.clone()
    } else {
        String::new()
    }
}

/// Build the full model/profile snapshot for the status bar from the same
/// selection view the agent applies.
pub(crate) fn model_info_for(
    cfg: &close_core::config::Config,
    provider_id: &str,
    display: &str,
) -> app::ModelInfo {
    let view = cfg.for_provider(provider_id);
    let caps = view.effective_media_capabilities();
    let (reasoning, effort) = view.effective_reasoning();
    let mut media: Vec<&str> = Vec::new();
    if caps.vision {
        media.push("vision");
    }
    if caps.video {
        media.push("video");
    }
    if caps.audio {
        media.push("audio");
    }
    let m = cfg.model.as_ref();
    app::ModelInfo {
        model: display.to_string(),
        provider: provider_id.to_string(),
        endpoint: endpoint_for_provider(cfg, provider_id),
        context_window: view.context_window() as usize,
        context_used: 0,
        reasoning,
        effort: effort.map(|e| e.as_str().to_string()),
        wire_api: view.effective_wire_api(),
        max_tokens: m.and_then(|m| m.request_max_tokens()),
        temperature: m.map(|m| m.temperature),
        media: media.join(","),
    }
}

/// Estimate the current conversation size for the status bar when a provider
/// reports no usage numbers.
pub(crate) fn estimate_history_tokens(history: &[close_core::provider::ChatMessage]) -> u64 {
    history
        .iter()
        .map(|m| close_core::context_budget::estimate_tokens(&m.content) as u64)
        .sum()
}

fn build_agent_config(cfg: &close_core::config::Config, provider_id: &str) -> close_core::agent::AgentConfig {
    // v4.0.4: ONE shared Config→AgentConfig mapper (AgentConfig::apply_config)
    // for the GUI, TUI, headless, ask and automation. It covers max_tokens,
    // temperature, max_steps, reasoning/effort, media capabilities, autonomy /
    // trust / paranoid, confirm timeout, intercept / judge policy, context
    // thresholds, max_turn_secs, max_parallel_tool_calls and the retry policy.
    // The terminal only fills the per-run identity fields below.
    let mut ac = close_core::agent::AgentConfig::default();
    ac.apply_config(cfg);
    ac.provider_id = provider_id.to_string();
    // Replaced per turn below; a fresh id each time is what gives
    // `close undo` one entry per turn instead of one for the whole session.
    ac.task_id = uuid::Uuid::new_v4().to_string();
    ac
}

#[cfg(test)]
mod agent_config_tests {
    use super::*;
    use close_core::config::{Config, ModelConfig};

    /// The terminal must behave like the app for the same config file. Every
    /// field below used to be `..Default::default()`, which is how the same
    /// `config.toml` produced two different agents.
    #[test]
    fn the_agent_uses_the_settings_the_app_uses() {
        let mut cfg = Config::default();
        let mut m = ModelConfig::default();
        m.max_steps = Some(42);
        m.temperature = 0.3;
        m.vision_enabled = true;
        m.video_enabled = true;
        m.audio_enabled = true;
        m.paranoid_mode = true;
        m.trust_mode = true;
        m.confirm_timeout_secs = 7;
        cfg.model = Some(m);
        cfg.tools.approval_timeout_secs = 33;

        let ac = build_agent_config(&cfg, "deepseek");
        assert_eq!(ac.max_steps, 42, "the configured step cap was ignored");
        assert_eq!(ac.temperature, Some(0.3), "sampling was not passed through");
        assert!(ac.vision_enabled, "vision was dropped");
        assert!(ac.video_enabled, "video was dropped");
        assert!(ac.audio_enabled, "audio was dropped");
        assert!(ac.paranoid_mode, "paranoid mode was dropped");
        assert!(ac.trust_mode, "trust mode was dropped");
        assert_eq!(ac.confirm_timeout_secs, 7);
        assert_eq!(ac.approval_timeout_secs, 33);
        assert_eq!(ac.provider_id, "deepseek");
    }

    /// v4.0.2: the terminal resolves video/audio (and vision) through the same
    /// active-profile OR [model] rule the GUI runtime uses.
    #[test]
    fn terminal_media_capabilities_match_the_gui_or_rule() {
        let mut cfg = Config::default();
        let mut m = ModelConfig::default();
        m.active_profile = Some("p".into());
        m.audio_enabled = true;
        cfg.model = Some(m);
        cfg.profiles.push(close_core::config::ModelProfile {
            name: "p".into(),
            video: true,
            ..Default::default()
        });
        let ac = build_agent_config(&cfg, "p");
        assert!(!ac.vision_enabled);
        assert!(ac.video_enabled, "profile video must reach the terminal agent");
        assert!(ac.audio_enabled, "model audio must reach the terminal agent");
    }

    /// v3.1.1 (G04): the terminal builds from the same safe default as the GUI.
    /// A fresh config must be balanced (ask before risky actions), while an
    /// explicit full choice in the user's file is still honoured.
    #[test]
    fn a_fresh_config_is_balanced_and_explicit_full_is_preserved() {
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig::default());
        let ac = build_agent_config(&cfg, "p");
        assert_eq!(
            ac.autonomy_level,
            close_core::config::AutonomyLevel::Balanced,
            "a fresh TUI config must not run in full autonomy"
        );
        assert!(!ac.trust_mode);
        assert_eq!(ac.intercept, close_core::intercept::InterceptMode::Smart);

        let mut explicit = ModelConfig::default();
        explicit.autonomy_level = close_core::config::AutonomyLevel::Full;
        let mut cfg2 = Config::default();
        cfg2.model = Some(explicit);
        assert_eq!(
            build_agent_config(&cfg2, "p").autonomy_level,
            close_core::config::AutonomyLevel::Full,
            "an explicit saved choice must not be overwritten"
        );
    }

    /// Unset means unlimited, exactly as `runtime.rs` does it — not the old
    /// hard-coded 8, which cut long tasks off mid-run.
    #[test]
    fn an_unset_step_cap_is_unlimited() {
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig::default());
        let ac = build_agent_config(&cfg, "p");
        assert_eq!(ac.max_steps, usize::MAX);
    }

    /// v4.0.3: the reported "CLI stopped by itself" was a 30-minute turn
    /// deadline armed from `AgentConfig::default()` (1800 s) while
    /// `[tools] max_turn_secs = 0` (no limit) never reached the terminal
    /// agent. The same config must mean the same turn ceiling in the terminal
    /// as it does in the app — including 0 = no deadline and custom values.
    #[test]
    fn the_terminal_honours_the_configured_turn_wall_clock() {
        let mut cfg = Config::default();
        cfg.tools.max_turn_secs = 0;
        let ac = build_agent_config(&cfg, "p");
        assert_eq!(
            ac.max_turn_secs, 0,
            "max_turn_secs = 0 must reach the terminal agent as \"no deadline\" (the AgentConfig default is 1800)"
        );
        cfg.tools.max_turn_secs = 90;
        assert_eq!(
            build_agent_config(&cfg, "p").max_turn_secs,
            90,
            "a configured turn ceiling must reach the terminal agent"
        );
    }

    // ---- v1.1.16: the thinking toggle -------------------------------------
    //
    // Reported as "the model stopped thinking". The profile's `reasoning`/`effort` were
    // read by the app and never by the terminal, so the same config produced a
    // thinking app and a non-thinking terminal.

    use close_core::config::{ModelProfile, ReasoningEffort, ReasoningMode};

    fn profile(
        model: &str,
        base_url: &str,
        reasoning: ReasoningMode,
        effort: ReasoningEffort,
        thinking_wire: &str,
    ) -> ModelProfile {
        ModelProfile {
            name: "p".to_string(),
            vendor: String::new(),
            base_url: base_url.to_string(),
            api_key: String::new(),
            api_key_ref: None,
            model: model.to_string(),
            vision: false,
            reasoning,
            effort,
            context_window: 0,
            thinking_wire: thinking_wire.to_string(),
            wire_api: "openai".to_string(), ..Default::default() }
    }

    fn with_profile(pr: ModelProfile) -> Config {
        let mut cfg = Config::default();
        let mut m = ModelConfig::default();
        m.active_profile = Some("p".to_string());
        cfg.model = Some(m);
        cfg.profiles = vec![pr];
        cfg
    }

    /// `reasoning: "on"` on the active profile must reach the agent, with the
    /// profile's own effort tier — not the `None`/`false` defaults.
    #[test]
    fn the_thinking_toggle_comes_from_the_active_profile() {
        let cfg = with_profile(profile(
            "deepseek-flash",
            "https://api.deepseek.com",
            ReasoningMode::On,
            ReasoningEffort::High,
            "deepseek",
        ));
        let ac = build_agent_config(&cfg, "p");
        assert!(ac.reasoning, "the profile asked for thinking and lost it");
        assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::High));
    }

    /// `reasoning: "off"` must stay off even for a model that could think.
    #[test]
    fn an_off_profile_silences_thinking() {
        let cfg = with_profile(profile(
            "deepseek-reasoner",
            "https://api.deepseek.com",
            ReasoningMode::Off,
            ReasoningEffort::Max,
            "deepseek",
        ));
        let ac = build_agent_config(&cfg, "p");
        assert!(!ac.reasoning, "off must not be overridden by capability");
        assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::Max));
    }

    /// A user-operated endpoint (loopback / LAN / .local) keeps its own
    /// thinking defaults: the provider sends no thinking knobs there, so the
    /// flag would only change what we claim.
    #[test]
    fn a_user_operated_endpoint_never_claims_to_think() {
        for base in ["http://127.0.0.1:8080/v1", "http://localhost:11434/v1", "http://192.168.1.9/v1"] {
            let cfg = with_profile(profile(
                "deepseek-flash",
                base,
                ReasoningMode::On,
                ReasoningEffort::High,
                "deepseek",
            ));
            assert!(
                !build_agent_config(&cfg, "p").reasoning,
                "a self-hosted endpoint must not be told how to think: {base}"
            );
        }
    }

    /// `auto` is deliberately FAIL-OPEN on a cloud endpoint: an unknown relay
    /// gets `OpenAIReasoning` from `thinking::detect`, because a wrong guess is
    /// recovered by the provider's retry-without-thinking path. A user-operated
    /// endpoint is the opposite: no knobs are sent at all, so the flag is false.
    #[test]
    fn auto_fails_open_on_the_cloud_and_off_on_a_local_server() {
        let cloud = with_profile(profile(
            "some-relay-model",
            "https://relay.example.com/v1",
            ReasoningMode::Auto,
            ReasoningEffort::Medium,
            "",
        ));
        let ac = build_agent_config(&cloud, "p");
        assert!(ac.reasoning, "auto is fail-open on a cloud endpoint");
        assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::Medium));

        let local = with_profile(profile(
            "some-relay-model",
            "http://127.0.0.1:8080/v1",
            ReasoningMode::Auto,
            ReasoningEffort::Medium,
            "",
        ));
        assert!(!build_agent_config(&local, "p").reasoning);

        // The shape `~/.close-code/config.toml` actually has: an active
        // `deepseek-flash` profile with `reasoning = "auto"`, `effort = "high"`
        // and `thinking_wire = "deepseek"`.
        let deepseek = with_profile(profile(
            "deepseek-flash",
            "https://api.deepseek.com",
            ReasoningMode::Auto,
            ReasoningEffort::High,
            "deepseek",
        ));
        let ac = build_agent_config(&deepseek, "p");
        assert!(ac.reasoning, "the active profile must make the terminal think");
        assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::High));
    }

    /// The profile's declared `thinking_wire` is what tells the provider HOW to
    /// ask for thinking. It is passed at provider construction, which is a
    /// source-level contract: a commented-out call still contains the string.
    #[test]
    fn the_worker_gives_the_provider_the_profile_dialect() {
        let src = include_str!("mod.rs");
        assert!(
            src.lines().any(|l| l.trim_start().starts_with("p.with_thinking_wire(cfg.thinking_wire_for_profile(pr))")),
            "agent_worker must pass the declared thinking_wire to the provider"
        );
    }

    /// No profile at all: the tail of `resolve_session_profile` — `[model]`,
    /// capability detection, High default.
    #[test]
    fn without_a_profile_the_model_is_asked_about_itself() {
        let mut cfg = Config::default();
        let mut m = ModelConfig::default();
        m.model_name = "deepseek-reasoner".to_string();
        m.base_url = "https://api.deepseek.com".to_string();
        cfg.model = Some(m);
        let ac = build_agent_config(&cfg, "p");
        assert!(ac.reasoning, "a reasoner id without a profile must still think");
        assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::High));
    }

    /// v4.0.4: the reported "max_tokens is not mapped in the CLI at all". The terminal
    /// must map [model].max_tokens / temperature / max_steps and every
    /// [tools]/[model] runtime field the GUI maps, with zero kept verbatim.
    ///
    /// The output cap is asserted on the request the agent actually builds
    /// (not just a struct field) so the test compiles against the old tree and
    /// fails there on the missing wire value.
    struct CapProvider {
        seen: std::sync::Arc<std::sync::Mutex<Vec<Option<u32>>>>,
    }
    impl close_core::provider::ModelProvider for CapProvider {
        fn id(&self) -> &str {
            "cap"
        }
        fn model(&self) -> &str {
            "cap-model"
        }
        fn chat(
            &self,
            req: close_core::provider::ChatRequest,
        ) -> anyhow::Result<close_core::provider::ChatResponse> {
            self.seen.lock().unwrap().push(req.max_tokens);
            Ok(close_core::provider::ChatResponse::text("done [DONE]"))
        }
    }

    #[test]
    fn the_terminal_maps_max_tokens_and_every_configured_runtime_field() {
        let mut cfg = Config::default();
        let mut m = ModelConfig::default();
        m.context_window = Some(200_000);
        m.max_tokens = 24_576;
        m.temperature = 0.25;
        m.max_steps = Some(37);
        m.autonomy_level = close_core::config::AutonomyLevel::Full;
        m.trust_mode = true;
        m.paranoid_mode = true;
        m.confirm_timeout_secs = 12;
        m.max_retries = 4;
        cfg.model = Some(m);
        cfg.tools.max_turn_secs = 0;
        cfg.tools.max_parallel_tool_calls = 4;
        cfg.tools.approval_timeout_secs = 44;
        cfg.tools.judge_timeout_ms = 321;
        cfg.tools.judge_enabled = true;
        cfg.tools.context_warn_pct = 60;
        cfg.tools.context_compact_pct = 80;
        cfg.tools.context_reset_pct = 90;

        let ac = build_agent_config(&cfg, "cap");
        assert_eq!(ac.max_steps, 37, "configured max_steps was dropped");
        assert_eq!(ac.temperature, Some(0.25), "configured temperature was dropped");
        assert_eq!(ac.judge_timeout_ms, 321, "[tools].judge_timeout_ms was dropped");
        assert_eq!(ac.max_parallel_tool_calls, 4);
        assert_eq!(ac.max_turn_secs, 0, "0 = no deadline must not be replaced");
        assert_eq!(ac.approval_timeout_secs, 44);
        assert_eq!(ac.confirm_timeout_secs, 12);
        assert_eq!(ac.autonomy_level, close_core::config::AutonomyLevel::Full);
        assert!(ac.trust_mode, "configured trust_mode was dropped");
        assert!(ac.paranoid_mode, "configured paranoid_mode was dropped");
        assert_eq!(ac.context_thresholds.warn, 60);
        assert_eq!(ac.context_thresholds.compact, 80);
        assert_eq!(ac.context_thresholds.reset, 90);
        assert_eq!(ac.retry_policy.max_retries, 4, "configured retry policy was dropped");
        assert!(ac.judge_enabled);

        let providers = std::sync::Arc::new(close_core::provider::ProviderRegistry::new());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        providers.register(CapProvider { seen: seen.clone() });
        let tools = std::sync::Arc::new(parking_lot::RwLock::new(close_core::tool::ToolRegistry::new()));
        let agent = close_core::agent::Agent::new(providers, tools, ac);
        let _ = agent.run("hi").expect("turn runs");
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty(), "the agent must send a request");
        for got in seen.iter() {
            assert_eq!(
                *got,
                Some(24_576),
                "[model].max_tokens must reach the model request (was {got:?})"
            );
        }
    }

    /// v5.2.1: a live model switch refreshes the window from the chosen
    /// profile. Two profiles with different windows cannot share one, and an
    /// unset profile window falls back to its model, never to another model.
    #[test]
    fn a_model_switch_uses_the_selected_profiles_own_context_window() {
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig {
            active_profile: Some("alpha".into()),
            context_window: Some(999_999),
            ..Default::default()
        });
        cfg.profiles = vec![
            ModelProfile { name: "alpha".into(), model: "alpha-model".into(), context_window: 999_999, ..Default::default() },
            ModelProfile { name: "beta".into(), model: "beta-model".into(), context_window: 250_000, ..Default::default() },
            ModelProfile { name: "auto".into(), model: "unknown-model-xyz".into(), context_window: 0, ..Default::default() },
        ];
        let (w_alpha, _) = window_for_switch(&cfg, "alpha");
        let (w_beta, thresholds_beta) = window_for_switch(&cfg, "beta");
        let (w_auto, _) = window_for_switch(&cfg, "auto");
        assert_eq!(w_alpha, 999_999, "alpha keeps its own window");
        assert_eq!(w_beta, 250_000, "beta keeps its own window, never alpha's 999_999");
        assert_eq!(w_auto, 32_768, "an unset window resolves from the model, not another profile");
        assert!(
            thresholds_beta.warn >= 1
                && thresholds_beta.warn < thresholds_beta.compact
                && thresholds_beta.compact < thresholds_beta.reset
                && thresholds_beta.reset <= 100,
            "the pressure ladder follows beta's window, got {:?}",
            thresholds_beta
        );

        let mut ac = build_agent_config(&cfg, "alpha");
        assert_eq!(ac.context_window, 999_999, "the starting model uses its own window");
        ac.context_window = w_beta;
        ac.context_thresholds = thresholds_beta;
        assert_eq!(ac.context_window, 250_000, "switching refreshes the window");
    }
}

#[cfg(test)]
mod reasoning_label_tests {
    use super::*;

    /// Both outcomes must be told, and told differently. The whole defect was
    /// that "session only" reached the user as silence.
    #[test]
    fn the_label_says_where_the_change_landed() {
        let saved = reasoning_label("thinking", "auto", true);
        assert_eq!(saved, "thinking: auto \u{b7} saved to the active profile");

        let session = reasoning_label("effort", "max", false);
        assert_eq!(
            session,
            "effort: max \u{b7} this session only - no active model profile to persist to"
        );
        assert_ne!(saved, session);
    }

    /// The worker must echo the UI's line verbatim. Rebuilding it from
    /// `on`/`effort` is what dropped the persistence note, so the source is
    /// checked to keep the next edit from reintroducing a format string.
    #[test]
    fn the_worker_echoes_the_label_instead_of_rebuilding_it() {
        let src = include_str!("mod.rs");
        let at = src
            .find("UserInput::Reasoning { on, effort, label } => {")
            .expect("the Reasoning arm");
        let arm = &src[at..];
        let end = arm.find("UserInput::Model(model)").expect("next arm");
        let arm = &arm[..end];
        assert!(
            arm.contains("AgentEvent::Status(label)"),
            "the echo must be the caller's label:\n{arm}"
        );
        assert!(
            !arm.contains("thinking: {}"),
            "the arm must not format a status of its own:\n{arm}"
        );
    }

}

#[cfg(test)]
mod v311_clip1_regressions {
    use super::*;
    use std::time::Duration;

    struct HomeGuard {
        prev_home: Option<std::ffi::OsString>,
        prev_data: Option<std::ffi::OsString>,
    }

    impl HomeGuard {
        fn set(home: &std::path::Path) -> Self {
            let prev_home = std::env::var_os("CLOSE_CODE_HOME");
            let prev_data = std::env::var_os("CLOSE_CODE_DATA_DIR");
            std::env::set_var("CLOSE_CODE_HOME", home);
            std::env::set_var("CLOSE_CODE_DATA_DIR", home.join("data"));
            close_core::config::Config::invalidate_cache();
            Self { prev_home, prev_data }
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.prev_home {
                Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
                None => std::env::remove_var("CLOSE_CODE_HOME"),
            }
            match &self.prev_data {
                Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
                None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
            }
            close_core::config::Config::invalidate_cache();
        }
    }

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("close-tui-p1-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn profile(name: &str, model: &str) -> close_core::config::ModelProfile {
        close_core::config::ModelProfile {
            name: name.to_string(),
            vendor: "custom".to_string(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            api_key: "test-key".to_string(),
            api_key_ref: None,
            model: model.to_string(),
            vision: false,
            reasoning: close_core::config::ReasoningMode::Auto,
            effort: close_core::config::ReasoningEffort::High,
            context_window: 0,
            thinking_wire: String::new(),
            wire_api: "openai".to_string(), ..Default::default() }
    }

    /// Save `cfg` as the user config, start the real worker, send `actions`,
    /// and return the Ready event plus one reply event per action.
    fn worker_events(
        tag: &str,
        cfg: &close_core::config::Config,
        actions: Vec<UserInput>,
    ) -> Vec<AgentEvent> {
        let home = temp_home(tag);
        let _guard = HomeGuard::set(&home);
        cfg.save(&home.join("config.toml")).expect("save test config");
        let (tx_in, rx_in) = std::sync::mpsc::channel::<UserInput>();
        let (tx_out, rx_out) = std::sync::mpsc::channel::<AgentEvent>();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker = std::thread::spawn(move || agent_worker(rx_in, tx_out, cancel));

        let mut events = Vec::new();
        events.push(
            rx_out
                .recv_timeout(Duration::from_secs(15))
                .expect("worker must announce Ready"),
        );
        for action in actions {
            tx_in.send(action).expect("worker input channel");
            events.push(
                rx_out
                    .recv_timeout(Duration::from_secs(15))
                    .expect("worker must answer the switch"),
            );
        }
        drop(tx_in);
        let _ = worker.join();
        let _ = std::fs::remove_dir_all(&home);
        events
    }

    fn status_of(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Status(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    fn errors_of(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Error(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    /// A2 worker half: choosing `user-model` in the settings sheet sends
    /// `UserInput::Model("user-model")`; the worker must rebuild the legacy
    /// [model] provider instead of answering "Provider 'user-model' not found".
    #[test]
    fn worker_accepts_switching_to_the_legacy_user_model() {
        let _lock = super::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut cfg = close_core::config::Config::default();
        cfg.profiles = Vec::new();
        cfg.providers = Vec::new();
        let mut m = close_core::config::ModelConfig::default();
        m.provider = "custom".into();
        m.base_url = "http://127.0.0.1:9/v1".into();
        m.model_name = "configured-model".into();
        m.api_key = "test-key".into();
        cfg.model = Some(m);

        let events = worker_events("switch-user-model", &cfg, vec![UserInput::Model("user-model".into())]);
        let errors = errors_of(&events);
        let statuses = status_of(&events);
        assert!(
            errors.is_empty(),
            "switching to user-model must not error: {errors:?} / statuses {statuses:?}"
        );
        assert!(
            statuses.iter().any(|s| s.contains("Model switched to 'user-model'")),
            "the switch must be acknowledged: {statuses:?}"
        );
    }

    /// A11: a config made only of [[profiles]] (no [model], no [[providers]])
    /// must drive the TUI worker, not fall back to the mock provider.
    #[test]
    fn worker_uses_a_configured_profile_when_no_model_section_exists() {
        let _lock = super::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut cfg = close_core::config::Config::default();
        cfg.model = None;
        cfg.providers = Vec::new();
        cfg.profiles = vec![profile("work", "profile-model")];

        let events = worker_events(
            "profile-only",
            &cfg,
            vec![UserInput::Model("work".into())],
        );
        let statuses = status_of(&events);
        let ready = statuses.first().cloned().unwrap_or_default();
        assert!(
            ready.contains("model=profile-model") && ready.contains("provider=work"),
            "the worker must start on the configured profile, got Ready={ready:?}"
        );
        assert!(
            errors_of(&events).is_empty(),
            "switching to the profile must not error: {:?}",
            errors_of(&events)
        );
        assert!(
            statuses.iter().any(|s| s.contains("Model switched to 'work'")),
            "profile switch must be acknowledged: {statuses:?}"
        );
    }

    /// v5.3.0: a live switch between two profiles with different model name,
    /// provider, endpoint, context window, reasoning depth, wire API, media
    /// capabilities and sampling updates every status-bar field to the new
    /// profile and leaves no field from the previous model behind.
    #[test]
    fn worker_model_switch_syncs_every_status_field_and_clears_the_old_model() {
        let _lock = super::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut cfg = close_core::config::Config::default();
        let mut m = close_core::config::ModelConfig::default();
        m.temperature = 0.2;
        m.max_tokens = 8192;
        m.active_profile = Some("alpha".into());
        cfg.model = Some(m);
        cfg.providers = Vec::new();
        let mut alpha = profile("alpha", "alpha-model");
        alpha.base_url = "https://alpha.example.test/v1".into();
        alpha.reasoning = close_core::config::ReasoningMode::On;
        alpha.effort = close_core::config::ReasoningEffort::Low;
        alpha.context_window = 111_111;
        alpha.wire_api = "openai".into();
        alpha.vision = true;
        let mut beta = profile("beta", "beta-model");
        beta.base_url = "https://beta.example.test/v1".into();
        beta.reasoning = close_core::config::ReasoningMode::Off;
        beta.effort = close_core::config::ReasoningEffort::Max;
        beta.context_window = 222_222;
        beta.wire_api = "anthropic".into();
        beta.audio = true;
        cfg.profiles = vec![alpha, beta];

        let events = worker_events(
            "model-status-sync",
            &cfg,
            vec![UserInput::Model("beta".into()), UserInput::Model("alpha".into())],
        );
        assert!(errors_of(&events).is_empty(), "switch errors: {:?}", errors_of(&events));
        let statuses = status_of(&events);
        assert_eq!(statuses.len(), 3, "one Ready + one Status per switch: {statuses:?}");

        // Feed the real worker events through the real App state machine.
        let (tx, _rx) = std::sync::mpsc::channel::<UserInput>();
        let (_t, ev_rx) = std::sync::mpsc::channel::<AgentEvent>();
        let mut a = App::new(tx, ev_rx, crate::style::Style::resolve(false));
        a.apply_event(events[0].clone());
        // Ready reports alpha's full snapshot.
        let ready = a.model_info.clone().expect("Ready carries a model snapshot");
        assert_eq!(ready.model, "alpha-model");
        assert_eq!(ready.provider, "alpha");
        assert_eq!(ready.endpoint, "https://alpha.example.test/v1");
        assert_eq!(ready.context_window, 111_111);
        assert!(ready.reasoning);
        assert_eq!(ready.effort.as_deref(), Some("low"));
        assert_eq!(ready.wire_api, "openai");
        assert_eq!(ready.max_tokens, Some(8192));
        assert_eq!(ready.temperature, Some(0.2));
        assert_eq!(ready.media, "vision");

        a.apply_event(events[1].clone());
        let beta = a.model_info.clone().expect("switch carries a model snapshot");
        assert_eq!(beta.model, "beta-model");
        assert_eq!(beta.provider, "beta");
        assert_eq!(beta.endpoint, "https://beta.example.test/v1");
        assert_eq!(beta.context_window, 222_222);
        assert!(beta.context_used > 0, "existing history is measured against the new window");
        assert!(!beta.reasoning);
        assert_eq!(beta.effort.as_deref(), Some("max"));
        assert_eq!(beta.wire_api, "anthropic");
        assert_eq!(beta.max_tokens, Some(8192));
        assert_eq!(beta.temperature, Some(0.2));
        assert_eq!(beta.media, "audio");
        assert_eq!(a.model_name, "beta-model");
        assert_eq!(a.provider_id, "beta");
        let bar = crate::tui::render::status_meta(&a);
        for needle in [
            "beta-model",
            "beta @ https://beta.example.test/v1",
            "222,222",
            "reasoning off:max",
            "wire anthropic",
            "temp 0.20",
            "max 8,192",
            "media audio",
        ] {
            assert!(bar.contains(needle), "status bar missing {needle:?}: {bar}");
        }
        for stale in [
            "alpha-model",
            "alpha.example.test",
            "111,111",
            "reasoning on:low",
            "wire openai",
            "media vision",
        ] {
            assert!(!bar.contains(stale), "status bar kept old model value {stale:?}: {bar}");
        }

        a.apply_event(events[2].clone());
        let alpha_again = a.model_info.clone().expect("switch back carries a snapshot");
        assert_eq!(alpha_again.model, "alpha-model");
        assert_eq!(alpha_again.provider, "alpha");
        assert_eq!(alpha_again.endpoint, "https://alpha.example.test/v1");
        assert_eq!(alpha_again.context_window, 111_111);
        assert!(alpha_again.reasoning);
        assert_eq!(alpha_again.effort.as_deref(), Some("low"));
        assert_eq!(alpha_again.wire_api, "openai");
        assert_eq!(alpha_again.media, "vision");
        let bar = crate::tui::render::status_meta(&a);
        assert!(
            !bar.contains("beta-model") && !bar.contains("222,222"),
            "old beta values remain: {bar}"
        );
    }

    /// A9: teardown must disable bracketed paste and must not use `?` between
    /// restore steps (one failure used to skip the rest), and the helper must
    /// attempt every step.
    #[test]
    fn tui_teardown_disables_bracketed_paste_and_never_aborts_cleanup() {
        let src = include_str!("mod.rs");
        let teardown_start = src.find("// Teardown").expect("teardown section");
        let teardown_end = teardown_start
            + src[teardown_start..]
                .find("fn redirect_stderr_to_log")
                .expect("end of teardown section");
        let teardown = &src[teardown_start..teardown_end];
        assert!(
            !teardown.contains("?;"),
            "teardown must not abort the restore chain on the first error:\n{teardown}"
        );
        assert!(
            teardown.contains("teardown_terminal"),
            "teardown must go through the all-steps helper:\n{teardown}"
        );
        let helper_start = src
            .find("fn teardown_terminal")
            .expect("teardown_terminal helper must exist");
        let helper_end = helper_start
            + src[helper_start..]
                .find("\nfn ")
                .map(|n| n + 1)
                .unwrap_or(src.len() - helper_start);
        let helper = &src[helper_start..helper_end];
        assert!(
            helper.contains("crossterm::event::DisableBracketedPaste"),
            "teardown must send DisableBracketedPaste:\n{helper}"
        );
        assert!(
            helper.contains("restore_stderr(saved_stderr)"),
            "teardown must always restore stderr:\n{helper}"
        );
    }
}

#[cfg(test)]
mod g07_worker_helpers {
    use super::*;
    use close_core::provider::{ChatMessage, ProviderRegistry};
    use std::sync::Arc;

    fn shared_registry() -> Arc<parking_lot::RwLock<close_core::tool::ToolRegistry>> {
        let dir = std::env::temp_dir().join(format!(
            "close-g07-mod-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // v5.0.0: BUILDING THE REGISTRY LOADS CONFIG AND PLUGIN SERVICES. Without
        // these overrides this helper read the developer's real config (keychain
        // refs included) and left a cached config + an active service tree behind
        // for later tests in this binary; the next worker test then blocked on
        // keychain resolution while installing tools and missed its Ready timeout.
        // Isolate this build exactly like the other env-touching tests here.
        let _lock = super::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev_home = std::env::var_os("CLOSE_CODE_HOME");
        let prev_data = std::env::var_os("CLOSE_CODE_DATA_DIR");
        let prev_keyring = std::env::var_os("CLOSE_CODE_KEYRING");
        std::env::set_var("CLOSE_CODE_HOME", &dir);
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.join("data"));
        std::env::set_var("CLOSE_CODE_KEYRING", "memory");
        close_core::config::Config::invalidate_cache();
        let db = close_gui::db::Db::open_at(&dir.join("t.db")).expect("temp db");
        let state = close_cli::shared::state_from_db(db);
        let registry = close_cli::shared::build_registry(state, Arc::new(ProviderRegistry::new()));
        match prev_home { Some(v) => std::env::set_var("CLOSE_CODE_HOME", v), None => std::env::remove_var("CLOSE_CODE_HOME") }
        match prev_data { Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v), None => std::env::remove_var("CLOSE_CODE_DATA_DIR") }
        match prev_keyring { Some(v) => std::env::set_var("CLOSE_CODE_KEYRING", v), None => std::env::remove_var("CLOSE_CODE_KEYRING") }
        close_core::config::Config::invalidate_cache();
        registry
    }

    #[test]
    fn tools_reply_lists_the_shared_surface_and_describes_one_tool() {
        let reg = shared_registry();
        let all = tools_reply(&reg.read(), None).expect("list tools");
        for wanted in ["bg_start", "bg_read", "recall", "close_plan"] {
            assert!(all.contains(wanted), "missing {wanted}: {all}");
        }
        let one = tools_reply(&reg.read(), Some("bg_start")).expect("describe bg_start");
        assert!(one.contains("Start a background job"), "{one}");
        assert!(one.contains("Parameters:"), "{one}");
        let unknown = tools_reply(&reg.read(), Some("no_such_tool")).unwrap_err();
        assert!(unknown.contains("Unknown tool 'no_such_tool'"), "{unknown}");
        assert!(unknown.contains("/tools"), "{unknown}");
    }

    #[test]
    fn compact_history_folds_older_turns_and_reports_the_checkpoint() {
        let mut history = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("original constraint: keep the mapping"),
        ];
        for i in 0..12 {
            history.push(ChatMessage::assistant(format!("assistant step {i} with some detail")));
            history.push(ChatMessage::user(format!("user follow-up {i} with some detail")));
        }
        let before = history.len();
        let result = compact_history(&mut history, 1_200, 4);
        assert!(result.folded > 0, "expected older turns to fold: {result:?}");
        assert!(result.note.contains("Context compacted"), "{}", result.note);
        let summary = result.summary.expect("checkpoint summary");
        assert!(
            summary.starts_with(close_core::agent::COMPACT_MARKER),
            "summary must carry the [compacted] marker: {summary}"
        );
        assert!(
            history.len() < before,
            "history must shrink: {before} -> {}",
            history.len()
        );
        assert!(
            history.iter().any(|m| m.role == close_core::provider::Role::System),
            "system prompt/checkpoint must survive"
        );

        let mut empty: Vec<ChatMessage> = Vec::new();
        let none = compact_history(&mut empty, 1_200, 4);
        assert_eq!(none.folded, 0);
        assert!(none.note.contains("Nothing to compact yet"), "{}", none.note);
    }

    #[test]
    fn compact_history_engine_uses_manual_transaction_and_checkpoint_framing() {
        use close_core::compaction_engine::is_compact_checkpoint_text;
        let mut history = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("original constraint: keep the mapping"),
        ];
        for i in 0..12 {
            history.push(ChatMessage::assistant(format!("assistant step {i} with some detail")));
            history.push(ChatMessage::user(format!("user follow-up {i} with some detail")));
        }
        let before = history.len();
        let cfg = close_core::config::Config::default();
        let result = compact_history_engine(&mut history, &cfg);
        assert!(result.folded > 0, "expected an engine compaction: {result:?}");
        assert!(result.note.contains("Compacted"), "{}", result.note);
        let summary = result.summary.expect("checkpoint summary");
        assert!(
            is_compact_checkpoint_text(&summary),
            "manual compaction must produce the framed checkpoint: {summary}"
        );
        assert!(history.len() < before, "history must shrink: {before} -> {}", history.len());
        assert!(history.iter().any(|m| m.role == close_core::provider::Role::System));
        let mut tiny = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("only one message"),
        ];
        let none = compact_history_engine(&mut tiny, &cfg);
        assert_eq!(none.folded, 0);
        assert_eq!(none.note, "No compactable history yet.");
    }

    // v4.0.0 (P1-1): when a model provider is available the TUI /compact
    // summarizer runs through it; the deterministic fallback is only for the
    // no-model path and is labelled as such.
    #[test]
    fn compact_history_engine_uses_the_model_summarizer_when_available() {
        use close_core::compaction_engine::is_compact_checkpoint_text;
        let reg = std::sync::Arc::new(close_core::provider::ProviderRegistry::new());
        reg.register(close_core::provider::MockProvider::new(
            "sum-model",
            "sum-model-name",
            "MODEL_TUI_SUMMARY beta keeps the mapping",
        ));
        let mut history = vec![
            ChatMessage::system("system prompt"),
            ChatMessage::user("original constraint: keep the mapping"),
        ];
        for i in 0..12 {
            history.push(ChatMessage::assistant(format!("assistant step {i} with some detail")));
            history.push(ChatMessage::user(format!("user follow-up {i} with some detail")));
        }
        let before = history.len();
        let cfg = close_core::config::Config::default();
        let result = compact_history_engine_with(&mut history, &cfg, Some((&reg, "sum-model")));
        assert!(result.folded > 0, "expected an engine compaction: {result:?}");
        assert_eq!(result.summarizer, "model", "{result:?}");
        assert!(!result.degraded, "{result:?}");
        let summary = result.summary.expect("checkpoint summary");
        assert!(is_compact_checkpoint_text(&summary), "{summary}");
        assert!(
            summary.contains("MODEL_TUI_SUMMARY beta"),
            "checkpoint must carry the model text: {summary}"
        );
        assert!(history.len() < before, "history must shrink: {before} -> {}", history.len());
    }

    // v4.0.0 (P1-2): the TUI worker installs the same fail-closed checkpoints
    // and turn lifecycle events as the GUI/CLI runtime.
    #[test]
    fn agent_worker_installs_before_hooks_and_turn_events() {
        let src = include_str!("mod.rs");
        let worker = src.split("fn agent_worker").nth(1).expect("agent_worker exists");
        let worker = worker.split("enum AgentEvent").next().unwrap_or(worker);
        for needle in [".with_before_request(", ".with_before_tool("] {
            assert!(
                worker.lines().any(|l| l.trim_start().starts_with(needle)),
                "TUI agent_worker must install {needle}"
            );
        }
        assert!(
            worker.lines().any(|l| l.contains("db.begin_turn(&current_session")),
            "TUI Say handler must open a turn event"
        );
        assert!(
            worker.lines().any(|l| l.contains("db.end_turn(&current_session")),
            "TUI Say handler must close the turn event"
        );
        assert!(
            worker.lines().any(|l| l.contains("add_compaction_replacement")),
            "TUI /compact must persist a folding replacement event"
        );
    }
}
