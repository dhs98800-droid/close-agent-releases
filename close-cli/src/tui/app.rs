//! TUI application state and event loop

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::widgets::ListState;
use ratatui::{backend::Backend, Terminal};

use crate::style::Style;
use crate::tui::panels::{Picker, SettingKind, SettingRow, SettingsPanel};
use crate::tui::render::render_app;
use crate::tui::store::Store;
use crate::tui::{Resume, UserInput};

/// One row source of the transcript, in arrival order.
pub enum TimelineItem<'a> {
    Msg(&'a ChatMessage),
    Tool(&'a ToolLogEntry),
    /// v4.3.1: one reasoning segment, positioned by arrival order so each
    /// step's thinking sits beside the tool call it produced.
    Reasoning(&'a ReasoningLogEntry),
    /// v5.0.0: a model-authored side note (narration), rendered as a quiet
    /// annotation beside the tool/model message it explains.
    Narration(&'a str),
}

/// A reasoning (chain-of-thought) segment in the transcript, in arrival order.
#[derive(Debug, Clone)]
pub struct ReasoningLogEntry {
    pub text: String,
    pub seq: u64,
}

/// A model-authored narration side note in the transcript.
#[derive(Debug, Clone)]
pub struct NarrationEntry {
    pub text: String,
    pub call_id: Option<String>,
    pub seq: u64,
}

/// A chat message
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
    /// Arrival order, shared with `ToolLogEntry::seq`. The transcript is merged
    /// from two vectors, so without this the tool calls and the prose that
    /// produced them would render out of order.
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

/// A tool call log entry
#[derive(Debug, Clone)]
pub struct ToolLogEntry {
    pub tool: String,
    pub args: String,
    pub ok: bool,
    pub ms: u64,
    pub seq: u64,
    /// The call's outcome text (preview bounded like the GUI's), so a failed
    /// row can print the SAME "failed: <reason>" sentence the GUI prints instead
    /// of a bare "failed". None only for old callers/tests that carry no result.
    pub result: Option<String>,
}

/// The complete model/profile snapshot the terminal status bar shows.
///
/// One struct covers every visible setting so a model switch replaces the
/// whole snapshot: no field can keep a previous model's endpoint, window,
/// reasoning depth or wire. The worker derives it from the same
/// `Config::for_provider` view the live agent applies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelInfo {
    pub model: String,
    pub provider: String,
    pub endpoint: String,
    pub context_window: usize,
    pub context_used: u64,
    pub reasoning: bool,
    pub effort: Option<String>,
    pub wire_api: String,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    /// Comma-joined media flags (e.g. `vision,video`); empty means none.
    pub media: String,
}

impl ModelInfo {
    /// Context occupancy as a whole percentage (0 when the window is unknown).
    pub fn percent(&self) -> u64 {
        if self.context_window == 0 {
            return 0;
        }
        ((self.context_used as u128 * 100) / self.context_window as u128) as u64
    }

    /// Every field encoded as `key=value` fragments for a worker Status line.
    /// The App parses these back into a fresh snapshot on Ready / switch.
    pub fn status_fields(&self) -> String {
        format!(
            "model={} · provider={} · endpoint={} · window={} · used={} · reasoning={} · effort={} · wire={} · max_tokens={} · temp={} · media={}",
            self.model,
            self.provider,
            self.endpoint,
            self.context_window,
            self.context_used,
            if self.reasoning { "on" } else { "off" },
            self.effort.as_deref().unwrap_or("none"),
            self.wire_api,
            self.max_tokens.map(|n| n.to_string()).unwrap_or_else(|| "none".into()),
            self.temperature.map(|t| format!("{t}")).unwrap_or_else(|| "none".into()),
            if self.media.is_empty() { "none" } else { &self.media },
        )
    }
}

/// Value of one `key=value` fragment in a worker Status line, bounded by
/// ` · ` so `window=` never matches a suffix of another key.
fn status_value(s: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let mut from = 0;
    while let Some(rel) = s[from..].find(&needle) {
        let idx = from + rel;
        if idx == 0 || s[..idx].ends_with(" · ") {
            let rest = &s[idx + needle.len()..];
            let end = rest.find(" · ").unwrap_or(rest.len());
            return Some(rest[..end].trim().to_string());
        }
        from = idx + needle.len();
    }
    None
}

/// Events emitted by the agent worker thread
#[derive(Debug, Clone)]
pub enum AgentEvent {
    Thinking,
    Status(String),
    /// v5.3.0: a fresh model/profile snapshot (after a turn, or after a live
    /// reasoning change). Keeps the status bar in step without printing a
    /// transient status sentence.
    ModelInfo(Box<ModelInfo>),
    /// v5.0.0: a tool call STARTED (sent from `with_tool_start` before the
    /// session guard) so the block head can show live "Reading foo.rs".
    ToolCallStarted { tool: String, args: String },
    /// (tool, args, ok, duration_ms, result preview)
    ToolCall(String, String, bool, u64, Option<String>),
    /// v5.0.0: a model-authored narration side note, already sanitized and
    /// stripped from the answer stream.
    Narration(String),
    /// The ledger's ACCEPTED checklist for a `todo_write` call, parsed from
    /// the tool result. The arguments are only the model's claim; the result
    /// is what the ledger kept (a refused completion is NOT done). The GUI
    /// already follows the result; the terminal follows the same list.
    TodoList(Vec<TodoItem>),
    /// Streaming text delta from the model (P-fix: real-time output like a terminal coding agent)
    Delta(String),
    /// v4.3.0: streaming reasoning/thinking delta from the model. Rendered as a
    /// distinct dim block above the answer so the terminal shows the model's
    /// chain of thought the way the GUI does.
    ReasoningDelta(String),
    /// Final answer
    Done { answer: String, steps: usize, tool_calls: usize, duration_ms: u64 },
    Error(String),
    /// The model is blocked inside `ask_user`, waiting for an answer.
    ///
    /// `reply` is the only way out of that block. Dropping it (window closed,
    /// app quitting) makes the tool return an error the model can read, which
    /// is better than a thread parked forever on a question nobody saw.
    Ask {
        question: String,
        options: Vec<String>,
        reply: Sender<Result<String, String>>,
    },
    /// A high-risk call is waiting for y/n. The answer goes back through
    /// `close_core::approval::resolve`, so no channel rides along here.
    Approval(Box<close_core::approval::ApprovalView>),
    /// v3.1.1 (G07): a plain note from the worker (compaction, tool list, job
    /// output) shown in the transcript as a system row.
    Note(String),
    /// v3.1.1 (F-G3-02): the running turn was cancelled cooperatively (Ctrl+C
    /// / Stop). Unlike a normal Done, the row is marked stopped and the screen
    /// stays open for another turn ("press Ctrl+C again to quit").
    Cancelled { answer: String },
    /// v3.2 (agent loop parity): the turn/step state machine moved.
    LoopState {
        turn: u64,
        step: u64,
        phase: String,
        queued_turn: usize,
        queued_step: usize,
    },
    /// v5.3.1: Cruise Mode started another automatic round for this
    /// conversation. The worker sends it right before it runs the next
    /// round, so the screen can say so while it happens.
    CruiseContinued {
        /// 1-based round number in the current chain.
        round: u32,
        /// Configured round limit (0 = unlimited).
        max_rounds: u32,
        /// One English sentence: why this round was started.
        note: String,
        /// The neutral continuation prompt that was sent as an ordinary
        /// user turn.
        prompt: String,
        /// Tokens accounted in the chain so far.
        tokens_used: u64,
        /// Wall-clock time spent in the chain so far.
        elapsed_ms: u64,
    },
    /// v5.3.1: the Cruise chain paused (model stopped, user stop, guardrail
    /// or failure) while the mode stays on. `reason` is the English sentence
    /// shown to the user; `stop_reason` is the stable machine-readable reason.
    CruisePaused {
        reason: String,
        stop_reason: String,
        round: u32,
        tokens_used: u64,
        elapsed_ms: u64,
    },
    /// v5.3.1: the model finished its turn and the Cruise chain completed.
    /// The mode stays on as a session mode; no further round starts.
    CruiseCompleted {
        reason: String,
        stop_reason: String,
        round: u32,
        tokens_used: u64,
        elapsed_ms: u64,
    },
    /// v5.3.1: Cruise Mode was switched off (explicit /cruise off). `reason`
    /// is a short English sentence; `stop_reason` is the stable wire reason.
    CruiseOff {
        reason: String,
        stop_reason: String,
    },
    /// v3.2: model-request retry scheduled / started.
    Retry {
        retry: u32,
        max_retries: Option<u32>,
        delay_ms: u64,
        code: String,
        started: bool,
    },
}

/// TUI modes
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Normal,
    Insert,
    Help,
    /// `/` filter over the transcript. Typing narrows what is drawn; `Esc`
    /// clears the query and leaves.
    Filter,
    /// Session list — the terminal's sidebar.
    Sessions,
    /// Settings sheet.
    Settings,
    /// `ask_user` is blocking the agent thread until this is answered.
    Ask,
    /// A high-risk call is waiting for approve/deny.
    Approval,
    /// v3.1.2: the automation panel (schedules / goals / team tasks / workflows / webhooks).
    Automation,
    /// v5.3.1: the panel palette (`/panels`): walk it with j/k, open a panel
    /// with Enter. The desktop app opens its panels from a command palette;
    /// the terminal now opens them from the same kind of list.
    Panels,
    Quit,
}

/// One pending `ask_user` question.
///
/// Mirrors the reference TUI's `RequestUserInputOverlay`: a numbered option list with a
/// `›` cursor, or — when the tool offered no options — a free-text line. The
/// agent thread is blocked on `reply` for as long as this exists, so every
/// exit path must send something (an `Err` is a legitimate answer).
pub struct AskCard {
    pub question: String,
    pub options: Vec<String>,
    pub sel: usize,
    pub reply: Sender<Result<String, String>>,
}

impl AskCard {
    pub fn new(question: String, options: Vec<String>, reply: Sender<Result<String, String>>) -> Self {
        Self { question, options, sel: 0, reply }
    }

    pub fn move_up(&mut self) {
        if self.sel > 0 {
            self.sel -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.sel + 1 < self.options.len() {
            self.sel += 1;
        }
    }

    /// What a plain Enter sends: the highlighted option, or nothing (free text
    /// arrives through the cooked composer instead).
    pub fn chosen(&self) -> String {
        self.options.get(self.sel).cloned().unwrap_or_default()
    }

    pub fn answer(&mut self, value: Result<String, String>) {
        let _ = self.reply.send(value);
    }
}

/// One row of the `todo_write` checklist, kept for display only.
///
/// The authoritative list lives in the tool's process-wide state (the app
/// persists it to the session DB); the terminal only needs what it draws.
#[derive(Debug, Clone, PartialEq)]
pub struct TodoItem {
    pub content: String,
    /// `pending` | `in_progress` | `completed` | `cancelled`
    pub status: String,
}

/// What Enter does in the composer, for a given modifier set.
///
/// The GUI sends on Ctrl+Enter (the command key with Enter on macOS) and keeps
/// Enter / Shift+Enter as a newline in the textarea. The terminal has always
/// sent on plain Enter; Ctrl+Enter and the super key with Enter land in the
/// same send arm, while Alt+Enter and Shift+Enter insert a newline so both
/// front ends agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerEnter {
    Submit,
    Newline,
}

/// Fold the full-width forms a Chinese IME produces into ASCII for command
/// detection: full-width solidus -> `/`, full-width `help` -> `help`, full-width
/// `1` -> `1`, and the ideographic space to a normal space. Arguments are only
/// folded by this helper where ASCII syntax matters (commands), never in a free-text message.
pub fn normalize_fullwidth(s: &str) -> String {
    s.chars().map(normalize_fullwidth_char).collect()
}

fn normalize_fullwidth_char(c: char) -> char {
    match c {
        '\u{3000}' => ' ',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

/// Is this line a slash command rather than an ordinary message?
///
/// `/help` and `/model name` are commands. Non-ASCII text after the slash and
/// `/tmp/a.txt` are messages: they must reach the model, not "Unknown command".
/// Full-width slash/letters from an IME still count as commands.
pub fn is_slash_command_line(line: &str) -> bool {
    let norm = normalize_fullwidth(line.trim());
    let Some(rest) = norm.strip_prefix('/') else { return false };
    let token = rest.split_whitespace().next().unwrap_or("");
    let mut chars = token.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_alphabetic()
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Normalise line endings from a clipboard paste (Windows CRLF / CR -> LF) so
/// multi-line Chinese/English ties stay one message with correct cursor rows.
/// What a paste should become in the composer.
///
/// v5.3.1: the desktop app accepts a dropped file. A terminal gets the same
/// thing when the user pastes the path of a file: the path becomes an `@`
/// reference, so the file is inlined by the very mechanism the `@` command
/// uses, with the same policy check and the same size cap.
///
/// Anything else is pasted as text, with CRLF/CR normalised to LF.
pub fn pasted_text_to_insert(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.is_empty() && !trimmed.contains('\n') {
        let path = std::path::Path::new(trimmed);
        if path.is_file() {
            return format!("@{trimmed}");
        }
    }
    normalize_paste(text)
}
pub fn normalize_paste(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn composer_enter_action(modifiers: KeyModifiers) -> ComposerEnter {
    if modifiers.contains(KeyModifiers::ALT) || modifiers.contains(KeyModifiers::SHIFT) {
        ComposerEnter::Newline
    } else {
        ComposerEnter::Submit
    }
}

/// Read the LEDGER'S rendered checklist (`1. [>] text`) out of a todo_write
/// result. This is the accepted state — the arguments were only the claim.
/// Returns `None` when no checklist row is present.
pub fn parse_todos_result(result: &str) -> Option<Vec<TodoItem>> {
    let mut out = Vec::new();
    for line in result.lines() {
        let s = line.trim_start();
        let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            continue;
        }
        let rest = &s[digits.len()..];
        let rest = match rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
            Some(r) => r.trim_start(),
            None => continue,
        };
        let bytes = rest.as_bytes();
        if bytes.len() < 4 || bytes[0] != b'[' || bytes[2] != b']' || bytes[3] != b' ' {
            continue;
        }
        let status = match bytes[1] {
            b'x' | b'X' => "completed",
            b'>' => "in_progress",
            b'-' => "cancelled",
            b' ' => "pending",
            _ => continue,
        };
        let content = rest[4..].trim_end().to_string();
        if content.is_empty() {
            continue;
        }
        out.push(TodoItem { content, status: status.to_string() });
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Read `{"items":[{"content":…,"status":…}]}` out of a `todo_write` call.
///
/// Returns `None` when the payload is not a todo list, so a malformed call
/// leaves the previous panel alone instead of blanking it.
pub fn parse_todos(args: &str) -> Option<Vec<TodoItem>> {
    let v: serde_json::Value = serde_json::from_str(args).ok()?;
    let items = v.get("items")?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(|it| {
                Some(TodoItem {
                    content: it.get("content")?.as_str()?.to_string(),
                    status: it
                        .get("status")
                        .and_then(|s| s.as_str())
                        .unwrap_or("pending")
                        .to_string(),
                })
            })
            .collect(),
    )
}

/// Application state
pub struct App {
    pub mode: Mode,
    /// v5.0.0: the terminal UI is English-only. Kept as a field for source
    /// compatibility; App::new and run_tui always choose English.
    pub lang: close_cli::i18n::Lang,
    pub messages: Vec<ChatMessage>,
    pub tool_log: Vec<ToolLogEntry>,
    /// v4.3.1: reasoning segments in arrival order (interleaved with tools).
    pub reasoning_log: Vec<ReasoningLogEntry>,
    /// v5.0.0: narration side notes in arrival order.
    pub narration_log: Vec<NarrationEntry>,
    /// v5.0.0: per-turn activity blocks (folded summary + expanded sections).
    pub activity_blocks: Vec<crate::tui::activity::ActivityBlock>,
    /// v5.0.0: focused activity block index; `[`/`]` move it, `e` toggles it.
    pub focused_block: Option<usize>,
    /// v5.0.0: user fold choices keyed "<session_id>:<turn_start_seq>".
    /// None/absent follows the rules, Some(true) expands, Some(false) folds.
    pub fold_overrides: std::collections::HashMap<String, Option<bool>>,
    /// Last resize reported by the terminal (columns, rows). Rendering reads
    /// the live frame area; this keeps the size state for resize tests.
    pub term_size: (u16, u16),
    pub input: String,
    /// The composer lost the keyboard to a question/approval card while the
    /// user was mid-draft. Set on the way out, consumed by
    /// `hand_back_the_keyboard()` — an interruption is not a cancellation.
    pub draft_pending: bool,
    /// v5.3.1 (T12): what the composer draft on disk last looked like, so the
    /// event loop can save it only when it actually changed. A draft file
    /// rewrite per keystroke is harmless on an SSD but still waste; the
    /// compare makes the write happen on idle ticks and on the way out.
    pub last_saved_draft: String,
    /// v5.3.1 (T08): show credentials in full. Off by default: the
    /// transcript draws every credential with its tail covered, and the
    /// `/reveal` command flips this for the session.
    pub reveal_secrets: bool,
    pub status: String,
    /// Sticky message the footer keeps showing even after the next `Ready`
    /// event clears `status` — used for "Sessions unavailable: …", which was
    /// written and then immediately overwritten.
    pub notice: Option<String>,
    pub model_name: String,
    /// Provider id the worker is currently using (`user-model`, a profile name,
    /// a `[[providers]]` id, or `mock`). Kept in step with the worker's Ready /
    /// switch status so the settings row's value matches its choice list.
    pub provider_id: String,
    /// v5.3.0: full model/profile snapshot for the status bar. None until the
    /// worker reports one (tests that construct App directly keep the compact
    /// model/mode/tools bar).
    pub model_info: Option<ModelInfo>,
    pub tool_count: usize,
    pub token_count: u64,
    /// v3.0 R6-C: wall clock of the last finished turn, so the footer can show
    /// "3m 12s total" the way the GUI's turn receipt does.
    pub turn_ms: u64,
    /// scroll offsets
    pub chat_scroll: u16,
    pub log_scroll: u16,
    /// auto-follow bottom of chat
    pub follow_tail: bool,
    /// whether terminal is in raw mode (needed for IME-safe cooked input)
    pub raw_mode: bool,
    /// Set when `/` opened the composer: the cooked read starts from an empty
    /// line, so the slash has to be re-attached afterwards.
    pub pending_slash: bool,
    /// Plan mode (read-only agent) — Plan/Build toggle
    pub plan_mode: bool,
    /// ratatui list states for scrolling
    pub chat_state: ListState,
    pub log_state: ListState,
    /// undo snapshots (one per submitted user turn)
    pub undo_stack: Vec<crate::tui::undo::Snapshot>,
    /// States undone by `/undo`, newest last, so `/redo` can go back to them.
    /// Without it `/redo` popped the same stack as `/undo` and undid twice (CLI-006).
    pub redo_stack: Vec<crate::tui::undo::Snapshot>,
    /// channel to send turns and control messages to the agent worker
    pub to_agent: Sender<UserInput>,
    /// channel to receive agent events
    pub from_agent: Receiver<AgentEvent>,
    /// P-fix: in-progress assistant reply being streamed (a terminal coding agent style).
    pub streaming: String,
    /// whether a reply is currently streaming (so render shows it live)
    pub streaming_active: bool,
    /// v4.3.0: in-progress chain of thought for this turn (dim block above the answer).
    pub reasoning: String,
    /// whether reasoning deltas are currently arriving
    pub reasoning_active: bool,
    /// Monotonic arrival counter; see `ChatMessage::seq`.
    next_seq: u64,
    /// The palette, probed once before raw mode (an OSC reply cannot be read
    /// while crossterm owns the input queue).
    pub ui: Style,
    /// Spinner frame index, advanced by the event loop.
    pub spin: usize,
    /// When the current turn started, for `Working (3s)`.
    pub turn_started: Option<std::time::Instant>,
    /// The app's session database. `None` when it cannot be opened, in which
    /// case the TUI still runs — it just cannot list or resume conversations.
    pub store: Option<Store>,
    /// The row this conversation is stored under (None until the first turn).
    pub session_id: Option<String>,
    pub session_title: String,
    /// Session list overlay.
    pub picker: Picker,
    /// Settings overlay.
    pub settings: SettingsPanel,
    /// Provider ids the model row can cycle through.
    pub model_choices: Vec<String>,
    /// The pending `ask_user` question, if the model is waiting on one.
    pub ask: Option<AskCard>,
    /// The pending approval, if a high-risk call is waiting on one.
    pub approval: Option<Box<close_core::approval::ApprovalView>>,
    /// The live `todo_write` checklist (empty until the model writes one).
    pub todos: Vec<TodoItem>,
    /// First checklist row on screen. A plan of fifteen steps does not fit in
    /// the panel, and summarising the tail as "+N more" made the remaining
    /// steps unreadable — so the panel keeps its height and this index moves.
    pub todo_scroll: usize,
    /// A run of tool calls in one turn is drawn as a single receipt line. This
    /// is the fold: `space` (or `enter` with no plan) flips it.
    pub receipt_expanded: bool,
    /// The plan strip is one line (`Plan 3/7`) until `enter` expands it. While
    /// expanded it shows the steps and the task-list panel stays out of the
    /// way, so the same plan is never drawn twice.
    pub plan_expanded: bool,
    /// The `/` query, matched case-insensitively against messages and tool
    /// calls. Empty means "no filter", not "filter for nothing".
    pub filter: String,
    /// `tool_log.len()` when the current turn was submitted. The difference is
    /// what the status bar reports as running: this is the count of calls the
    /// turn has issued, because a tool only reports back when it is done.
    turn_tool_base: usize,
    /// v5.1.0: `messages.len()` right after this turn's user bubble was pushed.
    /// Cancellation/commit dedup is scoped to this turn so a previous turn's
    /// assistant text is never appended or persisted again.
    turn_message_base: usize,
    /// Scroll offset of the `?` / `/help` overlay (it lists keys + commands).
    pub help_scroll: usize,
    /// v3.1.1 (F-G3-02): cooperative cancel token shared with the agent worker.
    /// First Ctrl+C while a turn runs sets it and stays on screen; a second
    /// Ctrl+C (or Ctrl+C while idle) quits.
    pub cancel_flag: std::sync::Arc<AtomicBool>,
    /// Whether this turn already asked the worker to cancel. Reset when a new
    /// turn is submitted or the turn settles.
    pub cancel_requested: bool,
    /// v5.3.1: Cruise Mode switch. The screen flips it and the worker reads
    /// it at every round boundary, so both sides share one value. The
    /// on/off state is also persisted on the session row, so the mode
    /// follows the conversation across restarts.
    pub cruise_flag: std::sync::Arc<AtomicBool>,
    /// v5.3.1: shared paused bit with the worker, so /cruise pause is seen
    /// immediately even between two rounds.
    pub cruise_paused_flag: std::sync::Arc<AtomicBool>,
    /// v5.3.1: chain state shown by the status bar and `/cruise status`.
    /// `cruise_paused` is true while the mode is on but the chain waits for
    /// the user (model stop, user stop, failure or guardrail).
    pub cruise_paused: bool,
    /// Last automatic round number in the current chain.
    pub cruise_round: u32,
    /// Tokens accounted in the current chain.
    pub cruise_tokens_used: u64,
    /// Wall-clock time accounted in the current chain.
    pub cruise_elapsed_ms: u64,
    /// Stable wire reason of the last chain stop, when any.
    pub cruise_stop_reason: Option<String>,
    /// One English sentence explaining the last Cruise transition.
    pub cruise_note: Option<String>,
    /// Guardrails in force (from [tools] cruise_* settings).
    pub cruise_limits: close_core::cruise::CruiseLimits,
    /// v3.1.2: automation panel rows + selection + two-press delete confirmation.
    pub automation_rows: Vec<crate::tui::panels::AutomationRow>,
    pub automation_sel: usize,
    pub automation_confirm_delete: bool,
    /// v5.3.1: the panel palette (`/panels`). The terminal's map from a
    /// desktop panel to its command, as a list the user can walk and open.
    pub panels: crate::tui::panels::ListPicker,
    /// v5.3.1: true when no model is configured, so the empty state can say
    /// how to configure one.
    pub needs_setup: bool,
    /// v5.3.1: a transient error, shown next to the composer.
    ///
    /// The desktop app shows a failed command as a red toast under the input
    /// box for a few seconds. The terminal wrote the same failure into the
    /// transcript and into the dim status line, where it looked like any other
    /// status word and was wiped by the next event.
    pub toast: Option<Toast>,
}

/// A transient error line under the composer.
///
/// v5.3.1: it expires on its own, so a failure does not stay on screen
/// forever, and it never overwrites the sticky `notice` (a database that
/// could not be opened stays visible).
#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub text: String,
    pub at: std::time::Instant,
}

/// How long a toast stays on screen. The desktop app keeps its error toast for
/// six seconds; the terminal does the same.
pub const TOAST_TTL: Duration = Duration::from_secs(6);

impl App {
    pub fn new(to_agent: Sender<UserInput>, from_agent: Receiver<AgentEvent>, ui: Style) -> Self {
        Self {
            mode: Mode::Normal,
            lang: close_cli::i18n::Lang::En,
            messages: Vec::new(),
            tool_log: Vec::new(),
            reasoning_log: Vec::new(),
            narration_log: Vec::new(),
            activity_blocks: Vec::new(),
            focused_block: None,
            fold_overrides: std::collections::HashMap::new(),
            term_size: (0, 0),
            input: String::new(),
            status: "Starting...".to_string(),
            notice: None,
            model_name: "loading".to_string(),
            provider_id: String::new(),
            model_info: None,
            tool_count: 0,
            token_count: 0,
            turn_ms: 0,
            chat_scroll: 0,
            log_scroll: 0,
            follow_tail: true,
            raw_mode: true,
            pending_slash: false,
            draft_pending: false,
            last_saved_draft: String::new(),
            reveal_secrets: false,
            plan_mode: false,
            chat_state: ListState::default(),
            log_state: ListState::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            to_agent,
            from_agent,
            streaming: String::new(),
            streaming_active: false,
            reasoning: String::new(),
            reasoning_active: false,
            next_seq: 0,
            ui,
            spin: 0,
            turn_started: None,
            store: None,
            session_id: None,
            session_title: String::new(),
            picker: Picker::new(Vec::new()),
            settings: SettingsPanel::new(Vec::new()),
            panels: crate::tui::panels::ListPicker::new(Vec::new()),
            needs_setup: false,
            toast: None,
            model_choices: Vec::new(),
            ask: None,
            approval: None,
            todos: Vec::new(),
            todo_scroll: 0,
            receipt_expanded: false,
            plan_expanded: false,
            filter: String::new(),
            turn_tool_base: 0,
            turn_message_base: 0,
            help_scroll: 0,
            cancel_flag: std::sync::Arc::new(AtomicBool::new(false)),
            cruise_flag: std::sync::Arc::new(AtomicBool::new(false)),
            cruise_paused_flag: std::sync::Arc::new(AtomicBool::new(false)),
            cruise_paused: false,
            cruise_round: 0,
            cruise_tokens_used: 0,
            cruise_elapsed_ms: 0,
            cruise_stop_reason: None,
            cruise_note: None,
            cruise_limits: close_core::cruise::CruiseLimits::default(),
            cancel_requested: false,
            automation_rows: Vec::new(),
            automation_sel: 0,
            automation_confirm_delete: false,
        }
    }

    /// Stamp a block with its arrival order.
    fn next_seq(&mut self) -> u64 {
        let n = self.next_seq;
        self.next_seq += 1;
        n
    }

    /// v5.1.0: commit at most one in-flight streamed assistant paragraph.
    /// Used when a tool starts (so the text keeps its real place above the
    /// tool row) and when a tool call arrives without a prior start event.
    fn commit_streaming_text(&mut self) {
        if self.streaming_active || !self.streaming.is_empty() {
            let content = close_core::agent::strip_done_markers(std::mem::take(
                &mut self.streaming,
            ));
            self.streaming.clear();
            self.streaming_active = false;
            if !content.trim().is_empty() {
                let seq = self.next_seq();
                self.messages.push(ChatMessage {
                    role: MessageRole::Assistant,
                    content,
                    seq,
                });
            }
        }
    }

    /// Next seq without consuming it (used to key a turn before its first item).
    fn peek_seq(&self) -> u64 {
        self.next_seq
    }

    /// Record a resize reported by crossterm (columns in character cells on
    /// every platform, including Windows consoles). The next draw reflows the
    /// transcript against the new frame width.
    /// The width a command's transcript output should wrap to.
    ///
    /// `term_size` is (0, 0) until the first resize event reaches the app —
    /// which is the case in tests and during the first frame — so an
    /// uninitialised width falls back to the same 80 columns a pipe gets.
    pub fn output_width(&self) -> usize {
        let w = self.term_size.0 as usize;
        if w >= 40 {
            w.min(120)
        } else {
            80
        }
    }

    pub fn on_resize(&mut self, width: u16, height: u16) {
        self.term_size = (width, height);
    }

    /// The merged transcript: messages, tool calls, reasoning segments and
    /// narration notes in arrival order. All carry the same monotonic seq, so
    /// each step's Thinking block lands right above the tool call it triggered.
    pub fn timeline(&self) -> Vec<TimelineItem<'_>> {
        let mut out: Vec<TimelineItem<'_>> = Vec::with_capacity(
            self.messages.len()
                + self.tool_log.len()
                + self.reasoning_log.len()
                + self.narration_log.len(),
        );
        let (mut i, mut j, mut k, mut n) = (0usize, 0usize, 0usize, 0usize);
        loop {
            let m = self.messages.get(i).map(|x| (x.seq, 0u8));
            let t = self.tool_log.get(j).map(|x| (x.seq, 1u8));
            let r = self.reasoning_log.get(k).map(|x| (x.seq, 2u8));
            let nv = self.narration_log.get(n).map(|x| (x.seq, 3u8));
            let next = [m, t, r, nv].into_iter().flatten().min();
            match next {
                Some((_, 0)) => {
                    out.push(TimelineItem::Msg(&self.messages[i]));
                    i += 1;
                }
                Some((_, 1)) => {
                    out.push(TimelineItem::Tool(&self.tool_log[j]));
                    j += 1;
                }
                Some((_, 2)) => {
                    out.push(TimelineItem::Reasoning(&self.reasoning_log[k]));
                    k += 1;
                }
                Some((_, 3)) => {
                    out.push(TimelineItem::Narration(self.narration_log[n].text.as_str()));
                    n += 1;
                }
                _ => break,
            }
        }
        out
    }

    /// Tool calls issued by the turn that is still running.
    ///
    /// A tool event arrives when the call *returns*, so this is really "calls
    /// this turn has finished so far". There is no in-flight counter to read
    /// without teaching the worker a new event, and a number that only moves
    /// forward is still the honest answer to "is it working?".
    pub fn running_tools(&self) -> usize {
        if self.turn_started.is_none() {
            return 0;
        }
        self.tool_log.len().saturating_sub(self.turn_tool_base)
    }

    /// Fold or unfold every tool receipt in the transcript (global toggle,
    /// kept for Space/Enter and existing tests).
    pub fn toggle_receipts(&mut self) {
        self.receipt_expanded = !self.receipt_expanded;
        // v5.3.0: the global fold drives the task list too. Expanded, the
        // checklist shows every step; folded, it returns to the four-row
        // window that follows the live step. Enter/e still flips the task list
        // on its own.
        if !self.todos.is_empty() {
            self.plan_expanded = self.receipt_expanded;
            if !self.plan_expanded {
                self.follow_todo_progress();
            }
        }
    }

    /// Session id used for fold-override keys (empty for an unsaved turn).
    fn block_session_key(&self) -> String {
        self.session_id.clone().unwrap_or_default()
    }

    /// Return the latest running block, or start a new turn block at `seq`.
    fn current_or_new_block(&mut self, seq: u64) -> usize {
        let session = self.block_session_key();
        if let Some(last) = self.activity_blocks.last() {
            if last.status == crate::tui::activity::TurnStatus::Running && last.session_id == session {
                return self.activity_blocks.len() - 1;
            }
        }
        let block = crate::tui::activity::ActivityBlock::new(&session, seq);
        self.activity_blocks.push(block);
        let idx = self.activity_blocks.len() - 1;
        self.sync_block_fold(idx);
        idx
    }

    /// Re-evaluate one block's fold state from its user override and rules.
    fn sync_block_fold(&mut self, idx: usize) {
        let Some(block) = self.activity_blocks.get(idx) else { return };
        let key = block.key.clone();
        let user = self.fold_overrides.get(&key).copied().flatten();
        let elapsed = if block.status == crate::tui::activity::TurnStatus::Running {
            self.turn_started.map(|t| t.elapsed().as_millis() as u64).unwrap_or(0)
        } else {
            0
        };
        if let Some(b) = self.activity_blocks.get_mut(idx) {
            b.apply_rules(user, elapsed);
        }
    }

    fn sync_last_block(&mut self) {
        if let Some(idx) = self.activity_blocks.len().checked_sub(1) {
            self.sync_block_fold(idx);
        }
    }

    /// Move block focus to the previous activity block (`[`).
    pub fn focus_prev_block(&mut self) {
        let n = self.activity_blocks.len();
        if n == 0 {
            return;
        }
        self.focused_block = Some(match self.focused_block {
            None => n - 1,
            Some(0) => 0,
            Some(i) => (i - 1).min(n - 1),
        });
    }

    /// Move block focus to the next activity block (`]`).
    pub fn focus_next_block(&mut self) {
        let n = self.activity_blocks.len();
        if n == 0 {
            return;
        }
        self.focused_block = Some(match self.focused_block {
            None => 0,
            Some(i) => (i + 1).min(n - 1),
        });
    }

    /// Toggle the focused block's fold (the only writer of `fold_overrides`).
    /// With no focus, the latest block is used. User choice always wins over
    /// the automatic rules.
    pub fn toggle_block_fold(&mut self, idx: usize) {
        if idx >= self.activity_blocks.len() {
            return;
        }
        let key = self.activity_blocks[idx].key.clone();
        let open_now = self.receipt_expanded || !self.activity_blocks[idx].fold.folded;
        let next_open = !open_now;
        self.receipt_expanded = false;
        self.fold_overrides.insert(key, Some(next_open));
        if let Some(b) = self.activity_blocks.get_mut(idx) {
            b.apply_rules(Some(next_open), 0);
        }
    }

    /// `e`: toggle the focused block, or the latest one when none is focused.
    pub fn toggle_focused_block(&mut self) {
        let idx = self.focused_block.or_else(|| self.activity_blocks.len().checked_sub(1));
        if let Some(i) = idx {
            self.toggle_block_fold(i);
        }
    }

    /// Rebuild activity blocks from a replayed transcript (session open).
    fn rebuild_activity_blocks(&mut self) {
        enum Ev {
            User(u64),
            Tool(u64, String, String, bool, Option<String>),
            Think(u64),
        }
        let mut evs: Vec<Ev> = Vec::new();
        for item in self.timeline() {
            match item {
                TimelineItem::Msg(m) if m.role == MessageRole::User => evs.push(Ev::User(m.seq)),
                TimelineItem::Tool(t) => evs.push(Ev::Tool(t.seq, t.tool.clone(), t.args.clone(), t.ok, t.result.clone())),
                TimelineItem::Reasoning(r) if !r.text.trim().is_empty() => evs.push(Ev::Think(r.seq)),
                _ => {}
            }
        }
        let session = self.block_session_key();
        let mut blocks: Vec<crate::tui::activity::ActivityBlock> = Vec::new();
        let mut cur: Option<usize> = None;
        for ev in evs {
            match ev {
                Ev::User(seq) => {
                    blocks.push(crate::tui::activity::ActivityBlock::new(&session, seq));
                    cur = Some(blocks.len() - 1);
                }
                Ev::Tool(seq, tool, args, ok, res) => {
                    let i = match cur {
                        Some(i) => i,
                        None => {
                            blocks.push(crate::tui::activity::ActivityBlock::new(&session, seq));
                            cur = Some(blocks.len() - 1);
                            blocks.len() - 1
                        }
                    };
                    blocks[i].tool_finished(&tool, &args, ok, res.as_deref());
                }
                Ev::Think(seq) => {
                    let i = match cur {
                        Some(i) => i,
                        None => {
                            blocks.push(crate::tui::activity::ActivityBlock::new(&session, seq));
                            cur = Some(blocks.len() - 1);
                            blocks.len() - 1
                        }
                    };
                    blocks[i].record_think_seg();
                    blocks[i].live = None;
                }
            }
        }
        for b in &mut blocks {
            b.status = crate::tui::activity::TurnStatus::Completed;
            b.live = None;
        }
        self.activity_blocks = blocks;
        for i in 0..self.activity_blocks.len() {
            self.sync_block_fold(i);
        }
    }

    /// Fold or expand the task list (Enter / e). No list, nothing to toggle.
    ///
    /// Expanded shows every step and stays expanded across updates until the
    /// user (or the global fold) collapses it; folding recomputes the four-row
    /// window so it lands on the live step.
    pub fn toggle_plan(&mut self) {
        if !self.todos.is_empty() {
            self.plan_expanded = !self.plan_expanded;
            if !self.plan_expanded {
                self.follow_todo_progress();
            }
        }
    }

    /// Put the folded four-row window on the step the model is working on.
    ///
    /// The focus row is the first `in_progress` item, else the first unfinished
    /// one, else the last row. The window ends at the focus (so the newest
    /// progress is on the bottom row) and is clamped to the list bounds. Called
    /// on every `todo_write` update, so the list scrolls itself as the model
    /// advances.
    pub fn follow_todo_progress(&mut self) {
        let total = self.todos.len();
        if total == 0 {
            self.todo_scroll = 0;
            return;
        }
        let rows = crate::tui::render::todo_rows_visible();
        if total <= rows || self.plan_expanded {
            if !self.plan_expanded {
                self.todo_scroll = 0;
            }
            return;
        }
        let focus = self
            .todos
            .iter()
            .position(|t| t.status == "in_progress")
            .or_else(|| {
                self.todos
                    .iter()
                    .position(|t| t.status != "completed" && t.status != "cancelled")
            })
            .unwrap_or_else(|| total.saturating_sub(1));
        let first = (focus + 1).saturating_sub(rows).min(total - rows);
        self.todo_scroll = first;
    }

    /// `esc`: put both folds back and drop user expand overrides so blocks
    /// follow the rules again. Returns whether anything was open.
    pub fn collapse_panels(&mut self) -> bool {
        let had = self.receipt_expanded
            || self.plan_expanded
            || self.focused_block.is_some()
            || self.fold_overrides.values().any(|v| *v == Some(true));
        self.receipt_expanded = false;
        self.plan_expanded = false;
        if !self.todos.is_empty() {
            self.follow_todo_progress();
        }
        self.focused_block = None;
        self.fold_overrides.clear();
        for i in 0..self.activity_blocks.len() {
            if let Some(b) = self.activity_blocks.get_mut(i) {
                b.fold.source = crate::tui::activity::FoldSource::Default;
                b.fold.latched = false;
                b.fold.reason = None;
            }
            self.sync_block_fold(i);
        }
        had
    }

    /// Drain pending agent events (non-blocking)
    pub fn drain_events(&mut self) {
        while let Ok(evt) = self.from_agent.try_recv() {
            self.apply_event(evt);
        }
    }

    /// Apply one event to the state.
    ///
    /// Split out of `drain_events` so tests can drive a single event without a
    /// channel: the whole state machine is reachable this way, which is the
    /// only way to test an overlay that exists to unblock another thread.
    pub fn apply_event(&mut self, evt: AgentEvent) {
        {
            match evt {
                AgentEvent::Thinking => {
                    self.status = "Thinking...".to_string();
                    if self.turn_started.is_none() {
                        self.turn_started = Some(std::time::Instant::now());
                    }
                }
                AgentEvent::Status(s) => {
                    // Parse "tools=N" from ready status to update the counter
                    if let Some(n) = crate::tui::status_fields::number(&s, "tools") {
                        self.tool_count = n as usize;
                    }
                    // The ready line also carries `model=…`. It used to be
                    // dropped here, so the header read `model: loading` for the
                    // whole session — the most obviously unfinished string in
                    // the frame.
                    //
                    // v5.3.0: the value is a *field*, not a word. The old
                    // reader stopped at the first space, so a model whose
                    // display name contains one — "llama 3 8b" — was shown
                    // on the status bar as "llama".
                    if let Some(name) = crate::tui::status_fields::field(&s, "model") {
                        self.model_name = name.to_string();
                    }
                    if let Some(id) = crate::tui::status_fields::field(&s, "provider") {
                        self.provider_id = id.to_string();
                    }
                    // v5.3.0: Ready / switch lines carry the complete profile
                    // snapshot. Rebuild the whole ModelInfo from this line so no
                    // field can keep the previous model's value.
                    if status_value(&s, "window").is_some() {
                        let mut info = self.model_info.clone().unwrap_or_default();
                        info.model = self.model_name.clone();
                        info.provider = self.provider_id.clone();
                        if let Some(v) = status_value(&s, "endpoint") {
                            info.endpoint = v;
                        }
                        if let Some(v) = status_value(&s, "window") {
                            if let Ok(n) = v.parse::<usize>() {
                                info.context_window = n;
                            }
                        }
                        if let Some(v) = status_value(&s, "used") {
                            if let Ok(n) = v.parse::<u64>() {
                                info.context_used = n;
                            }
                        }
                        if let Some(v) = status_value(&s, "reasoning") {
                            info.reasoning = v == "on";
                        }
                        info.effort = status_value(&s, "effort").and_then(|v| {
                            if v == "none" || v.is_empty() { None } else { Some(v) }
                        });
                        info.wire_api = status_value(&s, "wire").unwrap_or_default();
                        info.max_tokens = status_value(&s, "max_tokens").and_then(|v| {
                            if v == "none" { None } else { v.parse::<u32>().ok() }
                        });
                        info.temperature = status_value(&s, "temp").and_then(|v| {
                            if v == "none" { None } else { v.parse::<f64>().ok() }
                        });
                        info.media = status_value(&s, "media")
                            .map(|v| if v == "none" { String::new() } else { v })
                            .unwrap_or_default();
                        self.model_info = Some(info);
                    }
                    // The ready line is a one-shot report, and every field in
                    // it is already on the meta row (`model · build · N tools`).
                    // Keeping it made two adjacent lines say the same thing, so
                    // it is consumed here and leaves the status row empty.
                    self.status = if s.starts_with("Ready") {
                        String::new()
                    } else {
                        s
                    };
                }
                AgentEvent::ModelInfo(info) => {
                    if !info.model.is_empty() {
                        self.model_name = info.model.clone();
                    }
                    if !info.provider.is_empty() {
                        self.provider_id = info.provider.clone();
                    }
                    self.model_info = Some(*info);
                }
                AgentEvent::LoopState { turn, step, phase, queued_turn, queued_step } => {
                    // v3.2: surface the durable loop phase + inbox queue depth
                    // on the same status row every other lifecycle line uses.
                    let queue = if queued_turn + queued_step > 0 {
                        format!(" · queue {queued_turn}/{queued_step}")
                    } else {
                        String::new()
                    };
                    if phase.contains("stuck") || phase.contains("stalled") || phase.contains("blocked") {
                        let idx = self.current_or_new_block(self.peek_seq());
                        if let Some(b) = self.activity_blocks.get_mut(idx) {
                            b.note_anomaly();
                            b.live = Some(crate::tui::activity::LiveActivity::new("stalled", ""));
                        }
                        self.sync_block_fold(idx);
                    }
                    self.status = format!("Loop · turn {turn} step {step} · {phase}{queue}");
                }
                AgentEvent::Retry { retry, max_retries, delay_ms, code, started } => {
                    let idx = self.current_or_new_block(self.peek_seq());
                    if let Some(b) = self.activity_blocks.get_mut(idx) {
                        if !started {
                            b.note_anomaly();
                        }
                        b.live = Some(crate::tui::activity::LiveActivity::new("retry", &retry.to_string()));
                    }
                    self.sync_block_fold(idx);
                    self.status = if started {
                        format!("Retrying #{retry}…")
                    } else {
                        format!(
                            "Retry {retry}{} · {code} · {delay_ms}ms",
                            max_retries.map(|m| format!("/{m}")).unwrap_or_default()
                        )
                    };
                }
                AgentEvent::ToolCallStarted { tool, args } => {
                    // v5.1.0: the text the model streamed before this call belongs
                    // ABOVE the call. Commit it now, at true arrival time, instead
                    // of waiting for ToolCall (which would put a running tool's
                    // summary/live line above text that was already on screen).
                    self.reasoning_active = false;
                    self.commit_streaming_text();
                    let idx = self.current_or_new_block(self.peek_seq());
                    let live_text = {
                        let b = &mut self.activity_blocks[idx];
                        b.tool_started(&tool, &args);
                        b.live.as_ref().map(|l| l.text()).unwrap_or_default()
                    };
                    self.sync_block_fold(idx);
                    if self.turn_started.is_none() {
                        self.turn_started = Some(std::time::Instant::now());
                    }
                    self.status = live_text;
                }
                AgentEvent::Narration(text) => {
                    // Quiet side note: single line, <=160 chars, at most 3 per
                    // turn, deduped by text, never counted in activity stats.
                    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if one.is_empty() {
                        return;
                    }
                    let clipped = if one.chars().count() > 160 {
                        let mut s: String = one.chars().take(159).collect();
                        s.push('…');
                        s
                    } else {
                        one
                    };
                    let turn_start = self.activity_blocks.last().map(|b| b.started_seq).unwrap_or(0);
                    let in_turn: Vec<&NarrationEntry> = self
                        .narration_log
                        .iter()
                        .filter(|n| n.seq >= turn_start)
                        .collect();
                    if in_turn.len() >= 3 || in_turn.iter().any(|n| n.text == clipped) {
                        return;
                    }
                    let seq = self.next_seq();
                    self.narration_log.push(NarrationEntry {
                        text: clipped.clone(),
                        call_id: None,
                        seq,
                    });
                    let payload = serde_json::json!({"text": clipped, "call_id": serde_json::Value::Null}).to_string();
                    self.persist("system", &format!("[narration] {payload}"));
                }
                AgentEvent::ReasoningDelta(text) => {
                    // v4.3.1: each reasoning run is its own timeline entry with
                    // its own seq. A new run starts after a tool call or answer
                    // text; the entry sits exactly where the thinking happened.
                    let new_seg = !self.reasoning_active;
                    let mut seg_seq = None;
                    if new_seg {
                        self.reasoning_active = true;
                        self.reasoning.clear();
                        let seq = self.next_seq();
                        seg_seq = Some(seq);
                        self.reasoning_log.push(ReasoningLogEntry {
                            text: String::new(),
                            seq,
                        });
                    }
                    if self.turn_started.is_none() {
                        self.turn_started = Some(std::time::Instant::now());
                    }
                    self.reasoning.push_str(&text);
                    if let Some(last) = self.reasoning_log.last_mut() {
                        last.text.push_str(&text);
                    }
                    let block_seq = seg_seq.unwrap_or_else(|| self.peek_seq());
                    let idx = self.current_or_new_block(block_seq);
                    if let Some(b) = self.activity_blocks.get_mut(idx) {
                        if new_seg {
                            b.record_think_seg();
                        } else {
                            b.live = Some(crate::tui::activity::LiveActivity::new("think", ""));
                        }
                    }
                    self.sync_block_fold(idx);
                    self.status = "Thinking...".to_string();
                }
                AgentEvent::Delta(text) => {
                    // Answer text starts after any thinking: close the open
                    // reasoning segment so a later round gets a new entry.
                    self.reasoning_active = false;
                    // P-fix: append streaming text; keep a live assistant bubble.
                    if !self.streaming_active {
                        self.streaming_active = true;
                        self.streaming.clear();
                    }
                    self.streaming.push_str(&text);
                    if let Some(b) = self.activity_blocks.last_mut() {
                        if b.status == crate::tui::activity::TurnStatus::Running {
                            b.live = Some(crate::tui::activity::LiveActivity::new("answer", ""));
                        }
                    }
                    self.status = "Streaming...".to_string();
                }
                AgentEvent::ToolCall(tool, args, ok, ms, result) => {
                    // A tool call closes the reasoning segment that led to it,
                    // so the next ThinkingDelta opens a fresh block after the
                    // tool row instead of growing the first one.
                    self.reasoning_active = false;
                    // A tool call ends any in-flight text reply (normally the
                    // ToolCallStarted event already committed it). Strip the
                    // model's `[DONE]` control marker here too.
                    self.commit_streaming_text();
                    self.status = format!("[{}] {} {}", if ok { "OK" } else { "FAIL" }, tool, ms);
                    // The checklist is state, not history: every call replaces
                    // it (the model sends the whole list each time). A payload
                    // that does not parse leaves the last good list alone.
                    if tool == "todo_write" {
                        if let Some(items) = parse_todos(&args) {
                            self.todos = items;
                            // An explicit empty list is the model saying the
                            // plan is gone: the panel hides and the fold state
                            // goes with it. Any other list is a new plan, and
                            // the four-row window jumps to the live step.
                            if self.todos.is_empty() {
                                self.plan_expanded = false;
                            }
                            self.follow_todo_progress();
                        }
                    }
                    let seq = self.next_seq();
                    let bi = self.current_or_new_block(seq);
                    if let Some(b) = self.activity_blocks.get_mut(bi) {
                        b.tool_finished(&tool, &args, ok, result.as_deref());
                    }
                    self.sync_block_fold(bi);
                    self.tool_log.push(ToolLogEntry { tool, args, ok, ms, seq, result });
                }
                AgentEvent::Done { answer, steps, tool_calls, duration_ms } => {
                    self.turn_ms = duration_ms;
                    // Commit any streamed text; if the provider returned a final
                    // answer we didn't stream (non-streaming fallback), use it.
                    // v5.1.0: persist exactly what THIS event committed. Text
                    // streamed before a tool call was already persisted (and
                    // saved to history in order) at that tool boundary, so
                    // writing the last assistant row again here duplicated it
                    // in history.
                    let mut newly_committed: Option<String> = None;
                    if self.streaming_active || !self.streaming.is_empty() {
                        // The live stream is what the user just watched, but it
                        // still carries the model's `[DONE]` control marker: the
                        // non-streaming path strips it, so the stream must too,
                        // or the transcript ends with a marker the user should
                        // never see.
                        let text = close_core::agent::strip_done_markers(std::mem::take(
                            &mut self.streaming,
                        ));
                        self.streaming.clear();
                        self.streaming_active = false;
                        if !text.trim().is_empty() {
                            let seq = self.next_seq();
                            self.messages.push(ChatMessage {
                                role: MessageRole::Assistant,
                                content: text.clone(),
                                seq,
                            });
                            newly_committed = Some(text);
                        }
                    } else if !answer.trim().is_empty() {
                        // Non-streaming provider fallback. `answer` is cumulative
                        // across steps; skip it when this turn's assistant rows
                        // already contain it (otherwise every earlier paragraph
                        // would appear a second time).
                        let mut acc = String::new();
                        for m in self.messages.iter().skip(self.turn_message_base) {
                            if m.role == MessageRole::Assistant {
                                acc.push_str(&m.content);
                            }
                        }
                        let covered = !acc.is_empty()
                            && (acc == answer || acc.contains(answer.trim()));
                        if !covered {
                            let seq = self.next_seq();
                            self.messages.push(ChatMessage {
                                role: MessageRole::Assistant,
                                content: answer.clone(),
                                seq,
                            });
                            newly_committed = Some(answer.clone());
                        }
                    }
                    let tokens_est = steps as u64 * 100 + tool_calls as u64 * 50 + duration_ms / 1000;
                    self.token_count += tokens_est;
                    self.reasoning_active = false;
                    self.turn_started = None;
                    self.cancel_requested = false;
                    self.cancel_flag.store(false, Ordering::SeqCst);
                    // v5.3.0 (B-01): the checklist outlives the turn. It is the
                    // task's record of what it did, so the user can still read
                    // it once the answer lands (folded: four rows following
                    // the last live step; Enter/e: the whole list). Only an
                    // explicit empty todo_write list or a new session clears
                    // it — the turn ending is not a reason to erase progress.
                    // The answer is what makes the stored conversation worth
                    // reopening; without it the sidebar shows questions only.
                    if let Some(text) = newly_committed {
                        self.persist("assistant", &text);
                        // A Plan-mode answer IS the plan. The app stores it
                        // when a Plan turn finishes (`runtime.rs:1914`) and
                        // `close plan` reads it back; skipping this made the
                        // command permanently empty for terminal work.
                        if self.plan_mode && !text.trim().is_empty() {
                            self.persist_plan(&text);
                        }
                    }
                    if let Some(idx) = self.activity_blocks.len().checked_sub(1) {
                        if self.activity_blocks[idx].status == crate::tui::activity::TurnStatus::Running {
                            self.activity_blocks[idx].finish(crate::tui::activity::TurnStatus::Completed);
                            self.sync_block_fold(idx);
                        }
                    }
                    self.status = format!("Done · {} steps · {} tools · {}ms", steps, tool_calls, duration_ms);
                }
                AgentEvent::Error(e) => {
                    // A turn that failed mid-stream still showed text to the
                    // user. Commit that partial reply as its own assistant row
                    // (and store it) and clear the live stream: leaving
                    // `streaming_active` set made the NEXT turn's first Delta
                    // skip `streaming.clear()` and glue both answers together.
                    if self.streaming_active || !self.streaming.is_empty() {
                        let text = close_core::agent::strip_done_markers(std::mem::take(
                            &mut self.streaming,
                        ));
                        self.streaming.clear();
                        self.streaming_active = false;
                        if !text.trim().is_empty() {
                            let seq = self.next_seq();
                            self.messages.push(ChatMessage {
                                role: MessageRole::Assistant,
                                content: text.clone(),
                                seq,
                            });
                            self.persist("assistant", &text);
                        }
                    }
                    let seq = self.next_seq();
                    self.messages.push(ChatMessage {
                        role: MessageRole::System,
                        content: format!("Error: {}", e),
                        seq,
                    });
                    self.reasoning_active = false;
                    self.turn_started = None;
                    // v5.3.0 (B-01): a failed turn keeps its checklist too, so
                    // the steps that ran before the failure stay readable.
                    self.cancel_requested = false;
                    self.cancel_flag.store(false, Ordering::SeqCst);
                    if let Some(idx) = self.activity_blocks.len().checked_sub(1) {
                        if self.activity_blocks[idx].status == crate::tui::activity::TurnStatus::Running {
                            self.activity_blocks[idx].finish(crate::tui::activity::TurnStatus::Failed);
                            self.sync_block_fold(idx);
                        }
                    }
                    self.status = "Error".to_string();
                    // v5.3.1: the failure also lands under the composer, in
                    // the error colour. A dim status word that the next
                    // event wipes is not a report.
                    self.set_toast(format!("Error: {e}"));
                }
                // The agent thread is parked inside the tool call until one of
                // these is answered; the overlay is the only thing on screen
                // that can unblock it, so it takes the keyboard immediately.
                AgentEvent::Ask { question, options, reply } => {
                    self.ask = Some(AskCard::new(question, options, reply));
                    self.mode = Mode::Ask;
                    if self.turn_started.is_none() {
                        self.turn_started = Some(std::time::Instant::now());
                    }
                    self.status = "Waiting for your answer".to_string();
                }
                AgentEvent::Approval(view) => {
                    if let Some(b) = self.activity_blocks.last_mut() {
                        if b.status == crate::tui::activity::TurnStatus::Running {
                            b.live = Some(crate::tui::activity::LiveActivity::new("approval", &view.tool));
                        }
                    }
                    self.approval = Some(view);
                    self.mode = Mode::Approval;
                    self.status = "Approve or deny".to_string();
                }
                AgentEvent::TodoList(items) => {
                    // The accepted list from the tool result replaces the
                    // arguments' claim written by ToolCall. Keep the folded
                    // four-row window on the live step as progress arrives.
                    self.todos = items;
                    if self.todos.is_empty() {
                        self.plan_expanded = false;
                    }
                    self.follow_todo_progress();
                }
                AgentEvent::Note(text) => {
                    let lower = text.to_ascii_lowercase();
                    if lower.contains("stuck") || lower.contains("stalled") || lower.contains("retry") {
                        if let Some(b) = self.activity_blocks.last_mut() {
                            b.note_anomaly();
                            b.live = Some(crate::tui::activity::LiveActivity::new("stalled", ""));
                        }
                        self.sync_last_block();
                    }
                    self.push_system(text);
                    self.status = "Note".to_string();
                }
                // v5.3.1: Cruise Mode moved on. The worker sends this right
                // before it runs the next automatic round, with the reason
                // the round was started, so the screen says why it continues.
                AgentEvent::CruiseContinued {
                    round,
                    max_rounds,
                    note,
                    tokens_used,
                    elapsed_ms,
                    ..
                } => {
                    // v5.3.1: ignore stale chain events after an explicit off
                    // (the off may race an event already in flight).
                    if self.cruise_on() {
                        self.cruise_paused = false;
                        self.cruise_paused_flag.store(false, Ordering::SeqCst);
                        self.cruise_round = round;
                        self.cruise_tokens_used = tokens_used;
                        self.cruise_elapsed_ms = elapsed_ms;
                        self.cruise_stop_reason = None;
                        let text = if note.trim().is_empty() {
                            if max_rounds > 0 {
                                format!("Cruise round {round}/{max_rounds}: continuing the task")
                            } else {
                                format!("Cruise round {round}: continuing the task")
                            }
                        } else {
                            note.clone()
                        };
                        self.cruise_note = Some(text.clone());
                        self.status = text.clone();
                        self.push_system(text);
                    }
                }
                // v5.3.1: the chain paused while the mode stays on. The
                // sentence says why (model stop, user stop, guardrail).
                AgentEvent::CruisePaused {
                    reason,
                    stop_reason,
                    round,
                    tokens_used,
                    elapsed_ms,
                } => {
                    if self.cruise_on() {
                        self.cruise_paused = true;
                        self.cruise_paused_flag.store(true, Ordering::SeqCst);
                        self.cruise_round = round;
                        self.cruise_tokens_used = tokens_used;
                        self.cruise_elapsed_ms = elapsed_ms;
                        self.cruise_stop_reason = Some(stop_reason);
                        let text = if reason.trim().is_empty() {
                            "Cruise paused: waiting for you.".to_string()
                        } else {
                            reason.clone()
                        };
                        self.cruise_note = Some(text.clone());
                        self.status = text.clone();
                        self.push_system(text);
                    }
                }
                // v5.3.1: the model finished its turn; the chain completed and
                // the mode stays on as a session mode.
                AgentEvent::CruiseCompleted {
                    reason,
                    stop_reason,
                    round,
                    tokens_used,
                    elapsed_ms,
                } => {
                    if self.cruise_on() {
                        self.cruise_paused = false;
                        self.cruise_paused_flag.store(false, Ordering::SeqCst);
                        self.cruise_round = round;
                        self.cruise_tokens_used = tokens_used;
                        self.cruise_elapsed_ms = elapsed_ms;
                        self.cruise_stop_reason = Some(stop_reason);
                        let text = if reason.trim().is_empty() {
                            "Cruise stopped: the model finished its turn.".to_string()
                        } else {
                            reason.clone()
                        };
                        self.cruise_note = Some(text.clone());
                        self.status = text.clone();
                        self.push_system(text);
                    }
                }
                // v5.3.1: Cruise Mode was switched off.
                AgentEvent::CruiseOff {
                    reason,
                    stop_reason,
                } => {
                    self.cruise_flag.store(false, Ordering::SeqCst);
                    self.cruise_paused = false;
                    self.cruise_paused_flag.store(false, Ordering::SeqCst);
                    self.cruise_stop_reason = if stop_reason.is_empty() {
                        None
                    } else {
                        Some(stop_reason)
                    };
                    let text = if reason.trim().is_empty() {
                        "Cruise Mode off".to_string()
                    } else {
                        reason.clone()
                    };
                    self.cruise_note = Some(text.clone());
                    self.status = text.clone();
                    self.push_system(text);
                }
                AgentEvent::Cancelled { answer } => {
                    // v5.1.0: commit the interrupted turn EXACTLY once.
                    //
                    // The worker's `answer` is the whole turn's cumulative text
                    // (every step concatenated); earlier steps were already
                    // committed as assistant messages when their tool call
                    // started. Re-pushing it here duplicated the last paragraph
                    // (or, when nothing streamed, even the PREVIOUS turn's
                    // answer, because the old code looked up the last assistant
                    // anywhere in the transcript). Only uncommitted text may be
                    // committed now:
                    //   1. the live stream buffer, if any;
                    //   2. otherwise `answer` only for a non-streaming provider
                    //      when this turn has no assistant message yet.
                    let stopped = "[interrupted before the turn finished]";
                    let streamed = if self.streaming_active || !self.streaming.is_empty() {
                        let t = close_core::agent::strip_done_markers(std::mem::take(
                            &mut self.streaming,
                        ));
                        self.streaming.clear();
                        self.streaming_active = false;
                        t
                    } else {
                        String::new()
                    };
                    let turn_has_assistant = self
                        .messages
                        .iter()
                        .skip(self.turn_message_base)
                        .any(|m| {
                            m.role == MessageRole::Assistant && !m.content.trim().is_empty()
                        });
                    let fresh = if !streamed.trim().is_empty() {
                        streamed
                    } else if !turn_has_assistant && !answer.trim().is_empty() {
                        close_core::agent::strip_done_markers(answer.clone())
                    } else {
                        String::new()
                    };
                    // The committed content is either the fresh partial text
                    // plus the stopped marker, or — when an earlier step's
                    // paragraph is already on screen and persisted — just the
                    // stopped marker as its own row. Earlier text is never
                    // re-emitted; history replay appends the same rows in the
                    // same order, so live and replay match.
                    let content = if !fresh.trim().is_empty() {
                        if fresh.contains(stopped) {
                            fresh.trim().to_string()
                        } else {
                            format!("{}\n\n{}", fresh.trim_end(), stopped)
                        }
                    } else {
                        stopped.to_string()
                    };
                    let seq = self.next_seq();
                    self.messages.push(ChatMessage {
                        role: MessageRole::Assistant,
                        content: content.clone(),
                        seq,
                    });
                    self.persist("assistant", &content);
                    self.reasoning_active = false;
                    self.turn_started = None;
                    // v5.3.0 (B-01): a stopped turn keeps its checklist too —
                    // knowing which steps finished and which did not is the
                    // reason the user stopped it.
                    self.cancel_requested = false;
                    self.cancel_flag.store(false, Ordering::SeqCst);
                    if let Some(idx) = self.activity_blocks.len().checked_sub(1) {
                        if self.activity_blocks[idx].status == crate::tui::activity::TurnStatus::Running {
                            self.activity_blocks[idx].finish(crate::tui::activity::TurnStatus::Cancelled);
                            self.sync_block_fold(idx);
                        }
                    }
                    self.status = close_cli::i18n::t(self.lang, "tui.status.stopped").to_string();
                }
            }
        }
    }

    /// Append a dim system row to the transcript (used by slash-command output
    /// and worker notes). Not persisted: it is a view of the command result, not
    /// part of the conversation the model sees.
    pub fn push_system(&mut self, text: String) {
        let seq = self.next_seq();
        self.messages.push(ChatMessage {
            role: MessageRole::System,
            content: text,
            seq,
        });
        self.follow_tail = true;
    }

    /// The completion hint shown above the composer while typing `/`.
    pub fn slash_suggestion(&self) -> Option<String> {
        if self.mode != Mode::Insert {
            return None;
        }
        let hits = crate::tui::commands::suggestions(&self.input);
        if hits.is_empty() {
            return None;
        }
        let shown: Vec<String> = hits.iter().take(6).map(|c| format!("/{}", c.name)).collect();
        let more = if hits.len() > 6 {
            format!(" +{}", hits.len() - 6)
        } else {
            String::new()
        };
        Some(format!("Tab completes: {}{}", shown.join(" · "), more))
    }

    /// Send an explicit message string
    pub fn submit_with(&mut self, msg: &str) {
        // v5.3.0: a plain "stop" in the composer is a stop gesture, not a
        // message. Sending it to the model would open a NEW turn and spend
        // more tokens on the way to stopping.
        if crate::tui::stop::is_stop_intent(msg) {
            self.stop_from_composer(msg);
            return;
        }
        // Snapshot the working tree BEFORE the agent acts, so /undo can revert.
        self.undo_stack.push(crate::tui::undo::snapshot("."));
        if self.undo_stack.len() > 20 {
            self.undo_stack.remove(0);
        }
        // Everything already logged belongs to an earlier turn; only what
        // arrives from here on counts as this turn's running work.
        self.turn_tool_base = self.tool_log.len();
        let seq = self.next_seq();
        self.messages.push(ChatMessage {
            role: MessageRole::User,
            content: msg.to_string(),
            seq,
        });
        self.turn_message_base = self.messages.len();
        self.input.clear();
        self.reasoning.clear();
        self.reasoning_active = false;
        self.reasoning_log.clear();
        self.status = "Sending...".to_string();
        // A fresh turn starts with a clear cancel token, so the previous
        // turn's Stop cannot cancel this one.
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.cancel_requested = false;
        // A real user message starts a new Cruise chain under an enabled mode:
        // the paused bit of the previous chain must not stop the new round.
        if self.cruise_on() && self.cruise_paused {
            self.cruise_paused = false;
            self.cruise_paused_flag.store(false, Ordering::SeqCst);
            self.cruise_stop_reason = None;
            self.cruise_note = None;
        }
        // The process-wide Stop flag is sticky (the registry keeps it set
        // until something clears it), and a stop gesture sets it. Without
        // this reset the NEXT turn's long-running tools would abort at once.
        close_core::process_registry::reset_cancel();
        self.turn_started = Some(std::time::Instant::now());
        // Stored before the answer arrives: if the app is killed mid-turn the
        // question is still in the sidebar, which is what the GUI does.
        if let Some(id) = self.ensure_session(msg) {
            self.persist("user", msg);
            // v3.1.1 (G07): the worker's shared tool runtime must act on THIS
            // conversation (recall / bg_* / close_* resolve their session).
            let _ = self.to_agent.send(UserInput::Session(id));
        }
        // A new turn opens a fresh activity block keyed by the user message seq.
        self.activity_blocks.push(crate::tui::activity::ActivityBlock::new(
            &self.block_session_key(),
            seq,
        ));
        let _ = self.to_agent.send(UserInput::Say(msg.to_string()));
        self.follow_tail = true;
        self.chat_scroll = 0;
    }

    /// v5.3.1: switch Cruise Mode on or off for this conversation.
    ///
    /// The flag is shared with the worker, so the next round boundary sees
    /// it at once. The session row keeps the state, so the mode follows the
    /// conversation and survives a restart. Switching it off cancels the
    /// running round at the call site (Esc / Ctrl+C / /stop / /cruise off) and
    /// forgets the chain record; switching it on starts from an idle chain.
    pub fn set_cruise(&mut self, on: bool) {
        self.cruise_flag.store(on, Ordering::SeqCst);
        self.cruise_paused_flag.store(false, Ordering::SeqCst);
        self.cruise_paused = false;
        self.cruise_round = 0;
        self.cruise_tokens_used = 0;
        self.cruise_elapsed_ms = 0;
        self.cruise_stop_reason = None;
        self.cruise_note = None;
        if let Some(session) = self.session_id.clone() {
            if let Some(store) = self.store.as_ref() {
                if let Err(e) = store.set_session_cruise(&session, on) {
                    self.status = format!("Could not save the Cruise setting: {e}");
                    return;
                }
                let _ = store.clear_cruise_chain(&session);
            }
        }
        let _ = self.to_agent.send(super::UserInput::Cruise(if on {
            super::CruiseInput::On
        } else {
            super::CruiseInput::Off
        }));
        let note = if on {
            "Cruise Mode on - keeps working across rounds; stops when the model finishes, waits for you, you stop it, or a guardrail pauses it".to_string()
        } else {
            "Cruise Mode off".to_string()
        };
        self.cruise_note = Some(note.clone());
        self.status = note;
    }

    /// v5.3.1: whether Cruise Mode is on right now.
    pub fn cruise_on(&self) -> bool {
        self.cruise_flag.load(Ordering::SeqCst)
    }

    /// v5.3.1: record a paused chain (state, reason, note) while the mode stays
    /// on. Existing counters are preserved; the worker writes the final
    /// authoritative record when its boundary settles.
    fn record_cruise_pause(
        &mut self,
        reason: close_core::cruise::CruiseStopReason,
        note: &str,
    ) {
        self.cruise_paused = true;
        self.cruise_paused_flag.store(true, Ordering::SeqCst);
        self.cruise_stop_reason = Some(reason.as_wire().to_string());
        self.cruise_note = Some(note.to_string());
        if let (Some(store), Some(session)) = (self.store.as_ref(), self.session_id.as_ref()) {
            let mut rec = store.cruise_chain(session).unwrap_or_default();
            rec.state = close_core::cruise::CruiseChainState::Paused;
            rec.stop_reason = Some(reason);
            rec.note = note.to_string();
            let _ = store.save_cruise_chain(session, &rec);
        }
    }

    /// v5.3.1: pause the chain from the screen. A round in flight is
    /// cancelled with the shared stop path; an idle paused chain just keeps
    /// its state. The mode stays on so the chain can be resumed.
    pub fn pause_cruise(&mut self) {
        if !self.cruise_on() {
            self.status = "Cruise Mode is off - nothing to pause.".to_string();
            return;
        }
        if self.cruise_paused {
            self.status = "Cruise is already paused. Use /cruise resume to continue.".to_string();
            return;
        }
        if self.turn_started.is_some() && !self.cancel_requested {
            self.stop_current_task();
            return;
        }
        // No round is running (for example between two rounds): tell the
        // worker immediately so it cannot start the next round.
        let _ = self
            .to_agent
            .send(super::UserInput::Cruise(super::CruiseInput::Pause));
        let note = "Cruise paused: you stopped the turn. Send a message or /cruise resume to continue.";
        self.record_cruise_pause(close_core::cruise::CruiseStopReason::Cancelled, note);
        self.push_system(note.to_string());
        self.status = note.to_string();
    }

    /// v5.3.1: resume a paused chain with a fresh guard and the neutral
    /// continuation prompt. Errors are explained instead of silently ignored.
    pub fn resume_cruise(&mut self) {
        if !self.cruise_on() {
            self.status = "Cruise Mode is off - use /cruise on first.".to_string();
            return;
        }
        if !self.cruise_paused {
            self.status = "Cruise is not paused - nothing to resume.".to_string();
            return;
        }
        self.cruise_paused = false;
        self.cruise_paused_flag.store(false, Ordering::SeqCst);
        // Same reset as a fresh submit: a Stop that has not yet been
        // acknowledged by the screen must not cancel the resumed round.
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.cancel_requested = false;
        close_core::process_registry::reset_cancel();
        self.cruise_stop_reason = None;
        self.cruise_note = None;
        if let (Some(store), Some(session)) = (self.store.as_ref(), self.session_id.as_ref()) {
            if let Some(mut rec) = store.cruise_chain(session) {
                rec.state = close_core::cruise::CruiseChainState::Running;
                rec.stop_reason = None;
                rec.guard = close_core::cruise::CruiseGuard::new();
                rec.note = String::new();
                let _ = store.save_cruise_chain(session, &rec);
            }
        }
        // A resume starts a fresh chain: the guard counters restart and the
        // worker opens a round with the neutral continuation prompt.
        self.cruise_round = 0;
        self.cruise_tokens_used = 0;
        self.cruise_elapsed_ms = 0;
        let _ = self.to_agent.send(super::UserInput::Cruise(super::CruiseInput::Resume));
        let note = "Cruise resumed: continuing the task".to_string();
        self.cruise_note = Some(note.clone());
        self.status = note.clone();
        self.push_system(note);
    }

    /// v5.3.1: one-line state and counters for the status display and
    /// `/cruise status`.
    pub fn cruise_status_lines(&self) -> Vec<String> {
        let mode = if !self.cruise_on() {
            "off".to_string()
        } else if self.cruise_paused {
            format!(
                "on (paused: {})",
                self.cruise_stop_reason.as_deref().unwrap_or("unknown")
            )
        } else {
            "on (running)".to_string()
        };
        let lim = self.cruise_limits;
        let rounds = if lim.max_rounds == 0 {
            "unlimited".to_string()
        } else {
            lim.max_rounds.to_string()
        };
        let budget = if lim.token_budget == 0 {
            "unlimited".to_string()
        } else {
            lim.token_budget.to_string()
        };
        let mut lines = vec![
            format!("Cruise Mode: {mode}"),
            format!(
                "Chain: round {} of {} - {} / {} tokens - {}s elapsed",
                self.cruise_round,
                rounds,
                self.cruise_tokens_used,
                budget,
                self.cruise_elapsed_ms / 1000
            ),
            format!("Limits: {}", lim.describe()),
        ];
        if let Some(note) = &self.cruise_note {
            if !note.trim().is_empty() {
                lines.push(format!("Last: {note}"));
            }
        }
        lines
    }

    pub fn stop_current_task(&mut self) {
        let session = self.session_id.clone().unwrap_or_default();
        let report = crate::tui::stop::stop_all(
            &session,
            Some(&self.cancel_flag),
            "stopped from the terminal",
        );
        self.cancel_requested = true;
        // v5.3.1: with Cruise on, Stop pauses the chain instead of turning
        // the mode off: Esc, Ctrl+C and /stop all land here, cancel the round
        // in flight, and leave a resumable paused chain with a clear reason.
        // The session row keeps Cruise on; only /cruise off disables it.
        if self.cruise_on() {
            let _ = self
                .to_agent
                .send(super::UserInput::Cruise(super::CruiseInput::Pause));
            let note = "Cruise paused: you stopped the turn. Send a message or /cruise resume to continue.";
            self.record_cruise_pause(close_core::cruise::CruiseStopReason::Cancelled, note);
            self.push_system(note.to_string());
            self.status = note.to_string();
            if !report.note.is_empty() {
                self.push_system(report.note);
            }
            return;
        }
        self.status = close_cli::i18n::t(self.lang, "tui.status.stopped").to_string();
        if !report.note.is_empty() {
            self.push_system(report.note);
        }
    }

    /// Show what the user typed and stop, without opening a new turn.
    fn stop_from_composer(&mut self, msg: &str) {
        let seq = self.next_seq();
        self.messages.push(ChatMessage {
            role: MessageRole::User,
            content: msg.to_string(),
            seq,
        });
        self.stop_current_task();
        self.follow_tail = true;
    }

    /// Append a block as if the agent had just produced it. Test-only: the real
    /// path is `drain_events`, which needs a live agent thread.
    #[cfg(test)]
    pub fn push_msg_for_test(&mut self, role: MessageRole, content: &str) {
        let seq = self.next_seq();
        self.messages.push(ChatMessage { role, content: content.to_string(), seq });
    }

    #[cfg(test)]
    pub fn push_tool_for_test(&mut self, tool: &str, args: &str, ok: bool, ms: u64) {
        let seq = self.next_seq();
        let bi = self.current_or_new_block(seq);
        if let Some(b) = self.activity_blocks.get_mut(bi) {
            b.tool_finished(tool, args, ok, None);
        }
        self.sync_block_fold(bi);
        self.tool_log.push(ToolLogEntry {
            tool: tool.to_string(),
            args: args.to_string(),
            ok,
            ms,
            seq,
            result: None,
        });
    }

    /// Expand `@query` references in a message into inline file content.
    /// Fuzzy-matches the current working directory recursively; content is
    /// injected for matching files, else a hint is shown.
    ///
    /// v5.3.1 (T09): `@session:<id>` mentions are replaced by a bounded,
    /// read-only snapshot of that local conversation (see
    /// `close_core::session_reference`). An unknown id is left alone and the
    /// message goes through unchanged.
    pub fn expand_refs(&mut self, msg: &str) -> String {
        let (expanded, count) = crate::tui::refs::expand_refs(msg, ".", 4000);
        let mut referenced = 0usize;
        let final_text = if expanded.contains(close_core::session_reference::MENTION_PREFIX) {
            match self.store.as_ref() {
                Some(store) => {
                    let sessions = store.list();
                    let (out, n) = close_core::session_reference::expand_mentions(
                        &expanded,
                        &close_core::session_reference::ReferenceOptions::default(),
                        |id| {
                            let row = sessions.iter().find(|s| s.id == id)?;
                            let rows = store.messages(id);
                            let messages: Vec<(String, String)> = rows
                                .into_iter()
                                .filter(|r| r.role == "user" || r.role == "assistant")
                                .map(|r| (r.role, r.content))
                                .collect();
                            Some((row.title.clone(), messages))
                        },
                    );
                    referenced = n;
                    out
                }
                None => expanded,
            }
        } else {
            expanded
        };
        if count > 0 || referenced > 0 {
            let mut parts = Vec::new();
            if count > 0 {
                parts.push(format!("{count} file reference(s)"));
            }
            if referenced > 0 {
                parts.push(format!("{referenced} session reference(s)"));
            }
            self.status = format!("Injected {}", parts.join(" and "));
        } else if msg.contains('@') {
            self.status = "No file or session matched the @ reference".to_string();
        }
        final_text
    }

    /// T09: complete the `@session:` mention being typed from the local
    /// conversation list. Returns true when the draft changed.
    pub fn complete_mention(&mut self) -> bool {
        let Some(at) = self.input.rfind('@') else { return false };
        let before = self.input[..at].chars().next_back();
        if let Some(c) = before {
            if c.is_alphanumeric() || c == '_' {
                return false;
            }
        }
        let token = &self.input[at + 1..];
        if token.chars().any(|c| c.is_whitespace()) {
            return false;
        }
        let query = token
            .strip_prefix("session:")
            .or_else(|| {
                if "session:".starts_with(token) { Some("") } else { None }
            });
        let Some(query) = query else { return false };
        let Some(store) = self.store.as_ref() else { return false };
        let q = query.to_ascii_lowercase();
        let Some(row) = store
            .list()
            .into_iter()
            .find(|s| s.id.to_ascii_lowercase().starts_with(&q))
        else {
            return false;
        };
        let mention = format!("@session:{}", row.id);
        self.input.truncate(at);
        self.input.push_str(&mention);
        self.status = format!(
            "Referenced session '{}' — it is sent as a read-only snapshot when you press Enter",
            row.title
        );
        true
    }

    // ---- sessions (the app's database, shared with the sidebar) ----

    /// Attach the session database. `run_tui` calls this once; tests call it
    /// with a temporary file so they never touch the live database.
    pub fn attach_store(&mut self, store: Store) {
        self.store = Some(store);
    }

    /// Show a transient error under the composer.
    ///
    /// v5.3.1: a failed command used to land in the dim status line, where the
    /// next event wiped it and the user saw nothing at all. The desktop app
    /// shows the same failure as a red toast under the input box.
    pub fn set_toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            at: std::time::Instant::now(),
        });
    }

    /// The toast to draw, if it has not expired yet.
    pub fn toast_text(&self) -> Option<&str> {
        let t = self.toast.as_ref()?;
        if t.at.elapsed() > TOAST_TTL {
            return None;
        }
        Some(t.text.as_str())
    }

    /// Record a message the footer must keep showing.
    ///
    /// `status` is a transient line: the worker's first `Ready` event clears it.
    /// A failure that happens before the worker starts (the app database could
    /// not be opened) would therefore be invisible — measured, not guessed.
    pub fn set_notice(&mut self, msg: String) {
        self.notice = Some(msg);
    }

    /// Create the row for this conversation on first use and return its id.
    ///
    /// The title is the first line of the first message, which is what the
    /// sidebar shows, so a conversation started in the terminal is legible in
    /// the app without renaming it.
    // ---- composer draft on disk (v5.3.1, T12) ----

    /// The key the composer draft is stored under: the open conversation, or
    /// the "no conversation yet" slot. A draft belongs to the conversation it
    /// was typed in, not to a global scratch space.
    pub fn draft_key(&self) -> String {
        self.session_id
            .clone()
            .unwrap_or_else(|| crate::tui::draft::UNASSIGNED.to_string())
    }

    /// Write the composer draft to the local data root when it changed.
    ///
    /// Errors are logged, never fatal: a full disk or an unwritable directory
    /// must not take the whole TUI down over a convenience file (draft I4).
    pub fn persist_draft(&mut self) {
        self.persist_draft_in(&crate::tui::draft::drafts_dir());
    }

    /// [`App::persist_draft`] against a caller-chosen directory (tests).
    pub fn persist_draft_in(&mut self, dir: &std::path::Path) {
        if self.input == self.last_saved_draft {
            return;
        }
        match crate::tui::draft::save_in(dir, &self.draft_key(), &self.input) {
            Ok(()) => self.last_saved_draft = self.input.clone(),
            Err(e) => tracing::warn!("draft: {e}"),
        }
    }

    /// Put a stored draft back into the composer (startup, session switch).
    ///
    /// Returns whether a draft was restored, so the caller can fold a note
    /// into its own status message. A malformed draft file is reported through
    /// `notice` (sticky) and yields an empty composer: losing the draft is
    /// better than blocking the app, but the user must hear about it.
    pub fn restore_draft(&mut self, session: Option<&str>) -> bool {
        self.restore_draft_in(&crate::tui::draft::drafts_dir(), session)
    }

    /// [`App::restore_draft`] against a caller-chosen directory (tests).
    pub fn restore_draft_in(&mut self, dir: &std::path::Path, session: Option<&str>) -> bool {
        let key = session
            .map(|s| s.to_string())
            .unwrap_or_else(|| crate::tui::draft::UNASSIGNED.to_string());
        self.input.clear();
        self.last_saved_draft.clear();
        match crate::tui::draft::load_in(dir, &key) {
            Ok(Some(text)) => {
                self.input = text;
                self.last_saved_draft = self.input.clone();
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.set_notice(format!("Draft restore failed: {e}"));
                false
            }
        }
    }

    fn ensure_session(&mut self, first_message: &str) -> Option<String> {
        if let Some(id) = &self.session_id {
            return Some(id.clone());
        }
        let store = self.store.as_ref()?;
        let title = crate::tui::store::title_for(first_message);
        match store.create(&title) {
            Ok(id) => {
                self.session_title = title;
                self.session_id = Some(id.clone());
                // v5.3.1: a mode switched on before the first message belongs
                // to the new conversation, so the row starts with it.
                if let Some(store) = self.store.as_ref() {
                    let _ = store.set_session_cruise(&id, self.cruise_on());
                }
                Some(id)
            }
            Err(e) => {
                self.status = format!("Session create failed: {e}");
                None
            }
        }
    }

    /// Append one message to the stored conversation. Failures are reported
    /// once in the status row rather than silently dropping the turn.
    fn persist(&mut self, role: &str, content: &str) {
        let Some(id) = self.session_id.clone() else { return };
        let Some(store) = self.store.as_ref() else { return };
        if let Err(e) = store.append(&id, role, content) {
            self.status = format!("Session append failed: {e}");
        }
    }

    /// Store the Plan-mode answer as the conversation's plan.
    fn persist_plan(&mut self, content: &str) {
        let Some(id) = self.session_id.clone() else { return };
        let Some(store) = self.store.as_ref() else { return };
        if let Err(e) = store.save_plan(&id, content) {
            self.status = format!("Plan save failed: {e}");
        }
    }

    /// Open the session list.
    pub fn open_picker(&mut self) {
        let rows = self.store.as_ref().map(|s| s.list()).unwrap_or_default();
        let empty = rows.is_empty();
        self.picker = Picker::new(rows);
        self.mode = Mode::Sessions;
        if empty {
            self.status = "No conversations yet — send a message first".to_string();
        }
    }

    /// Load a stored conversation and hand the worker the same history.
    ///
    /// Both halves matter: filling the transcript is what the user sees, and
    /// the `Resume` is what the model continues from. Restoring only the first
    /// half is how `/load` used to look right and behave wrong.
    pub fn open_session(&mut self, id: &str) {
        // T12: the draft typed so far belongs to the conversation we are
        // leaving; put it on disk before the switch, then read the target
        // conversation's own draft back.
        self.persist_draft();
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        // v5.3.1: read the persisted Cruise Mode state now, while the store
        // borrow is the only one alive; it is applied to the screen further
        // down, after the transcript has been rebuilt.
        let cruise_on = store.session_cruise(id);
        let cruise_chain = store.cruise_chain(id);
        let rows = store.messages(id);
        let title = store
            .list()
            .into_iter()
            .find(|r| r.id == id)
            .map(|r| r.title)
            .unwrap_or_else(|| id.to_string());
        let turns = crate::tui::store::resume_history(&rows);
        let summaries = crate::tui::store::summaries(&rows);

        self.messages.clear();
        self.tool_log.clear();
        self.streaming.clear();
        self.streaming_active = false;
        self.turn_message_base = 0;
        self.reasoning.clear();
        self.reasoning_active = false;
        self.reasoning_log.clear();
        self.narration_log.clear();
        self.activity_blocks.clear();
        self.focused_block = None;
        // Replay seqs are deterministic so fold-override keys stay stable
        // when the same session is reopened later in this process.
        self.next_seq = 0;
        for r in &rows {
            if r.role == "system" {
                if let Some(rest) = r.content.strip_prefix("[narration]") {
                    let (text, call_id) = parse_narration_row(rest);
                    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !text.is_empty()
                        && !self.narration_log.iter().any(|n| n.text == text)
                    {
                        let seq = self.next_seq();
                        self.narration_log.push(NarrationEntry { text, call_id, seq });
                    }
                    continue;
                }
            }
            // v4.3.1: replay in stored order. A reasoning segment persisted on
            // an assistant row (the GUI's shape) is its own Thinking block
            // before that row's text; tool rows replay as tool entries so the
            // interleaving matches what was live.
            if let Some(thought) = r.reasoning.as_deref() {
                if !thought.trim().is_empty() {
                    let seq = self.next_seq();
                    self.reasoning_log.push(ReasoningLogEntry {
                        text: thought.to_string(),
                        seq,
                    });
                }
            }
            if r.role == "tool" {
                if let Some(meta) = r.tool_calls.as_ref().and_then(|v| v.as_array()).and_then(|a| a.first()) {
                    let tool = meta.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if !tool.is_empty() {
                        let args = match meta.get("args") {
                            Some(serde_json::Value::String(s)) => s.clone(),
                            Some(v) => v.to_string(),
                            None => String::new(),
                        };
                        let ok = meta.get("status").and_then(|v| v.as_str()) == Some("ok");
                        let result = meta.get("result").and_then(|v| v.as_str()).map(|s| s.to_string());
                        let seq = self.next_seq();
                        self.tool_log.push(ToolLogEntry { tool, args, ok, ms: 0, seq, result });
                    }
                }
                continue;
            }
            let role = match r.role.as_str() {
                "user" => MessageRole::User,
                "assistant" => {
                    if r.content.trim().is_empty() && r.reasoning.is_some() {
                        continue;
                    }
                    MessageRole::Assistant
                }
                _ => MessageRole::System,
            };
            let seq = self.next_seq();
            self.messages.push(ChatMessage { role, content: r.content.clone(), seq });
        }
        self.session_id = Some(id.to_string());
        self.session_title = title;
        // v5.3.1: the conversation's Cruise Mode state is persisted, so
        // reopening the conversation restores the mode it was left in, its
        // paused chain (with the reason and counters) and the last stop note.
        self.cruise_flag.store(cruise_on, Ordering::SeqCst);
        self.cruise_paused_flag.store(false, Ordering::SeqCst);
        self.cruise_paused = false;
        self.cruise_round = 0;
        self.cruise_tokens_used = 0;
        self.cruise_elapsed_ms = 0;
        self.cruise_stop_reason = None;
        self.cruise_note = None;
        self.rebuild_activity_blocks();
        let mut restored_note: Option<String> = None;
        if cruise_on {
            if let Some(mut rec) = cruise_chain {
                self.cruise_round = rec.guard.continuations;
                self.cruise_tokens_used = rec.guard.tokens_used;
                self.cruise_elapsed_ms = rec.guard.elapsed_ms;
                match rec.state {
                    close_core::cruise::CruiseChainState::Running => {
                        // The process ended before the chain finished: recover as
                        // paused instead of auto-continuing after a crash.
                        let reason = close_core::cruise::CruiseStopReason::Interrupted;
                        let note = reason.note();
                        rec.state = close_core::cruise::CruiseChainState::Paused;
                        rec.stop_reason = Some(reason);
                        rec.note = note.clone();
                        self.cruise_paused = true;
                        self.cruise_paused_flag.store(true, Ordering::SeqCst);
                        self.cruise_stop_reason = Some(reason.as_wire().to_string());
                        self.cruise_note = Some(note.clone());
                        if let Some(store) = self.store.as_ref() {
                            let _ = store.save_cruise_chain(id, &rec);
                        }
                        restored_note = Some(note);
                    }
                    close_core::cruise::CruiseChainState::Paused => {
                        let note = if rec.note.trim().is_empty() {
                            rec.stop_reason
                                .map(|r| r.note())
                                .unwrap_or_else(|| "Cruise paused.".to_string())
                        } else {
                            rec.note.clone()
                        };
                        self.cruise_paused = true;
                        self.cruise_paused_flag.store(true, Ordering::SeqCst);
                        self.cruise_stop_reason = rec.stop_reason.map(|r| r.as_wire().to_string());
                        self.cruise_note = Some(note.clone());
                        restored_note = Some(note);
                    }
                    close_core::cruise::CruiseChainState::Idle => {
                        if !rec.note.trim().is_empty() {
                            self.cruise_note = Some(rec.note.clone());
                            restored_note = Some(rec.note.clone());
                        }
                    }
                }
            }
        }
        let _ = self.to_agent.send(UserInput::Session(id.to_string()));
        let _ = self.to_agent.send(UserInput::Resume(Resume { turns, summaries }));
        self.follow_tail = true;
        self.chat_scroll = 0;
        self.mode = Mode::Normal;
        let restored = self.restore_draft(Some(id));
        self.status = format!(
            "Opened '{}' · {} message(s){}",
            self.session_title,
            rows.len(),
            if restored { " · draft restored" } else { "" }
        );
        self.status = format!("Opened '{}' · {} message(s)", self.session_title, rows.len());
        if let Some(note) = restored_note {
            self.push_system(note);
        }
    }

    /// Start a fresh conversation: clear the screen *and* the worker's history,
    /// so the model does not keep answering from the previous session.
    pub fn new_session(&mut self) {
        self.messages.clear();
        self.tool_log.clear();
        self.turn_message_base = 0;
        self.reasoning_log.clear();
        self.narration_log.clear();
        self.activity_blocks.clear();
        self.focused_block = None;
        self.next_seq = 0;
        self.reasoning.clear();
        self.reasoning_active = false;
        self.streaming.clear();
        self.streaming_active = false;
        // The checklist belongs to the task that produced it; a fresh
        // conversation must not inherit the previous one's progress.
        self.todos.clear();
        self.plan_expanded = false;
        self.todo_scroll = 0;
        self.session_id = None;
        self.session_title.clear();
        // v5.3.1: a fresh conversation starts without Cruise. The mode is
        // per conversation, so it does not leak from the previous one.
        self.cruise_flag.store(false, Ordering::SeqCst);
        self.cruise_paused_flag.store(false, Ordering::SeqCst);
        self.cruise_paused = false;
        self.cruise_round = 0;
        self.cruise_tokens_used = 0;
        self.cruise_elapsed_ms = 0;
        self.cruise_stop_reason = None;
        self.cruise_note = None;
        let _ = self.to_agent.send(UserInput::Session(String::new()));
        let _ = self.to_agent.send(UserInput::Resume(Resume::default()));
        self.follow_tail = true;
        self.chat_scroll = 0;
        // T12: what was typed belongs to the closed conversation; the fresh
        // one starts with whatever was saved in the unassigned slot.
        self.persist_draft();
        let restored = self.restore_draft(None);
        self.status = if restored {
            "New conversation · draft restored".to_string()
        } else {
            "New conversation".to_string()
        };
    }

    /// Delete the row the picker has selected.
    fn delete_selected(&mut self) {
        let Some(row) = self.picker.selected().cloned() else { return };
        // Where the cursor was, so it can land on the row that takes the
        // deleted one's place. Rebuilding the picker resets the index to 0, and
        // deleting the fifth of thirty conversations used to bounce the reader
        // back to the top of the list.
        let at = self.picker.sel;
        let same = self.session_id.as_deref() == Some(row.id.as_str());
        let Some(store) = self.store.as_ref() else { return };
        match store.delete(&row.id) {
            Ok(()) => {
                // Re-read the list before touching any other state: `store`
                // borrows `self` immutably, so the refresh has to happen first.
                let rows = store.list();
                let remaining = rows.len();
                self.status = format!("Deleted '{}'", row.title);
                if same {
                    self.new_session();
                }
                self.picker = Picker::new(rows);
                // The neighbour: the next row, or the new last one when the
                // deleted row was the tail.
                self.picker.sel = at.min(remaining.saturating_sub(1));
                self.mode = Mode::Sessions;
            }
            Err(e) => self.status = format!("Delete failed: {e}"),
        }
    }

    // ---- settings ----

    /// Move the folded checklist window by `delta` rows.
    ///
    /// The folded panel never grows beyond four rows; this index decides which
    /// window you see and is clamped so it cannot scroll past the end. The
    /// expanded panel shows the whole list, so there is nothing to scroll.
    pub fn scroll_todos(&mut self, delta: isize) {
        let rows = if self.plan_expanded {
            self.todos.len()
        } else {
            crate::tui::render::todo_rows_visible()
        };
        if self.todos.len() <= rows {
            self.todo_scroll = 0;
            return;
        }
        let max = self.todos.len() - rows;
        let next = self.todo_scroll as isize + delta;
        self.todo_scroll = next.clamp(0, max as isize) as usize;
    }

    /// Open the settings sheet. Values come from the same config the worker
    /// reads; the editable rows are the ones a terminal can change honestly
    /// (model, sandbox tier, plan/build). Providers, allowlists and appearance
    /// stay in the app — saying so is better than a row that lies.
    pub fn open_settings(&mut self) {
        let cfg = close_core::config::Config::load_user_config()
            .unwrap_or_else(|_| close_core::config::Config::default());
        let choices = crate::tui::model_choices_for_config(&cfg);
        self.model_choices = choices;
        // The row's value must be one of the ids the cycle sends, not the
        // model's display name. Comparing a name like `deepseek-chat` against
        // ids like `user-model` missed every choice and always sent the first
        // one; the worker then rejected `user-model` (CLI-P1).
        if self.provider_id.is_empty() {
            self.provider_id = crate::tui::initial_provider_id(&cfg);
        }
        let current_id = self.provider_id.clone();

        let rows = vec![
            SettingRow {
                key: "model".to_string(),
                value: current_id,
                kind: SettingKind::Model,
            },
            SettingRow {
                key: "sandbox".to_string(),
                value: close_core::sandbox::mode().as_str().to_string(),
                kind: SettingKind::Sandbox,
            },
            SettingRow {
                key: "mode".to_string(),
                value: if self.plan_mode { "plan (read-only)" } else { "build" }.to_string(),
                kind: SettingKind::PlanMode,
            },
            // v1.1.17: the two knobs whose absence made the terminal answer
            // from memory while the app was thinking. Shown here because
            // "why is it not thinking" is answered by looking at one screen.
            SettingRow {
                key: "thinking".to_string(),
                value: crate::parity::thinking_pair(&cfg).0,
                kind: SettingKind::Reasoning,
            },
            SettingRow {
                key: "effort".to_string(),
                value: crate::parity::thinking_pair(&cfg).1,
                kind: SettingKind::Effort,
            },
            SettingRow {
                key: "wire".to_string(),
                value: cfg
                    .model
                    .as_ref()
                    .map(|m| m.wire_api.clone())
                    .filter(|w| !w.is_empty())
                    .unwrap_or_else(|| "auto".to_string()),
                kind: SettingKind::ReadOnly,
            },
            SettingRow {
                key: "context".to_string(),
                value: cfg.context_window().to_string(),
                kind: SettingKind::ReadOnly,
            },
            SettingRow {
                key: "intercept".to_string(),
                value: if cfg.tools.intercept.trim().is_empty() {
                    "auto".to_string()
                } else {
                    cfg.tools.intercept.trim().to_ascii_lowercase()
                },
                kind: SettingKind::ReadOnly,
            },
            SettingRow {
                key: "session".to_string(),
                value: if self.session_title.is_empty() {
                    "—".to_string()
                } else {
                    self.session_title.clone()
                },
                kind: SettingKind::ReadOnly,
            },
        ];
        self.settings = SettingsPanel::new(rows);
        self.mode = Mode::Settings;
    }

    /// Act on the selected settings row.
    pub fn cycle_setting(&mut self) {
        let Some(row) = self.settings.selected() else { return };
        let key = row.key.clone();
        let kind = row.kind;
        let current = row.value.clone();
        let read_only = matches!(kind, SettingKind::ReadOnly);
        if read_only {
            self.status = format!(
                "{key}: read-only here — change it with `close settings set {key} <value>` (same config.toml the GUI writes)"
            );
            return;
        }
        match kind {
            SettingKind::ReadOnly => {}
            SettingKind::PlanMode => {
                self.plan_mode = !self.plan_mode;
                let _ = self.to_agent.send(UserInput::Plan(self.plan_mode));
                let v = if self.plan_mode { "plan (read-only)" } else { "build" }.to_string();
                self.settings.set_value("mode", v.clone());
                self.status = format!("mode: {v}");
            }
            SettingKind::Sandbox => {
                // v5.3.0: process-wide AND persisted to the same [tools] sandbox
                // key the GUI and `close settings set` write, so quitting the
                // terminal no longer resets the tier on the next start.
                let next = match current.as_str() {
                    "danger" => close_core::sandbox::SandboxMode::Workspace,
                    "workspace" => close_core::sandbox::SandboxMode::ReadOnly,
                    _ => close_core::sandbox::SandboxMode::Danger,
                };
                close_core::sandbox::set_mode(next.as_str());
                let v = close_core::sandbox::mode().as_str().to_string();
                self.settings.set_value("sandbox", v.clone());
                self.status = match crate::parity::persist_sandbox(&v) {
                    Ok(()) => format!("sandbox: {v} · saved to config.toml"),
                    Err(e) => format!("sandbox: {v} · this session only - could not save: {e:#}"),
                };
            }
            SettingKind::Reasoning => {
                let cfg = close_core::config::Config::load_user_config()
                    .unwrap_or_else(|_| close_core::config::Config::default());
                let current = crate::tui::active_profile(&cfg)
                    .map(|p| p.reasoning)
                    .unwrap_or(close_core::config::ReasoningMode::Auto);
                let next = match current {
                    close_core::config::ReasoningMode::Auto => {
                        close_core::config::ReasoningMode::On
                    }
                    close_core::config::ReasoningMode::On => {
                        close_core::config::ReasoningMode::Off
                    }
                    close_core::config::ReasoningMode::Off => {
                        close_core::config::ReasoningMode::Auto
                    }
                };
                let (on, effort) = crate::tui::effective_reasoning(&cfg);
                // `Off` is authoritative; `Auto` falls back to the probe.
                let live = match next {
                    close_core::config::ReasoningMode::On => true,
                    close_core::config::ReasoningMode::Off => false,
                    close_core::config::ReasoningMode::Auto => on,
                };
                let saved = crate::parity::persist_thinking(Some(next), None);
                let label = crate::tui::reasoning_label_from("thinking", next.as_str(), &saved);
                let _ = self.to_agent.send(UserInput::Reasoning {
                    on: live,
                    effort,
                    label: label.clone(),
                });
                self.settings.set_value("thinking", crate::parity::thinking_pair(
                    &close_core::config::Config::load_user_config()
                        .unwrap_or_else(|_| close_core::config::Config::default()),
                ).0);
                self.status = label;
            }
            SettingKind::Effort => {
                let cfg = close_core::config::Config::load_user_config()
                    .unwrap_or_else(|_| close_core::config::Config::default());
                let current = crate::tui::active_profile(&cfg)
                    .map(|p| p.effort)
                    .unwrap_or(close_core::config::ReasoningEffort::High);
                let all = close_core::config::ReasoningEffort::all();
                let idx = all.iter().position(|e| *e == current).map(|i| (i + 1) % all.len()).unwrap_or(0);
                let next = all[idx];
                let (on, _) = crate::tui::effective_reasoning(&cfg);
                let saved = crate::parity::persist_thinking(None, Some(next));
                let label = crate::tui::reasoning_label_from("effort", next.as_str(), &saved);
                let _ = self.to_agent.send(UserInput::Reasoning {
                    on,
                    effort: Some(next),
                    label: label.clone(),
                });
                self.settings.set_value("effort", next.as_str().to_string());
                self.status = label;
            }
            SettingKind::Model => {
                if self.model_choices.is_empty() {
                    self.status = "No configured provider to switch to".to_string();
                    return;
                }
                let idx = self
                    .model_choices
                    .iter()
                    .position(|c| *c == current)
                    .map(|i| (i + 1) % self.model_choices.len())
                    .unwrap_or(0);
                let id = self.model_choices[idx].clone();
                let _ = self.to_agent.send(UserInput::Model(id.clone()));
                self.settings.set_value("model", id.clone());
                self.provider_id = id.clone();
                self.status = format!("model: {id}");
            }
        }
    }

    /// Handle a slash command. Returns false if the app should quit.
    ///
    /// The command names/aliases/usage come from `tui::commands` — one table
    /// shared by /help, Tab completion and the "did you mean" hint. Every entry
    /// in that table has a real handler here; unknown input names the nearest
    /// command instead of failing silently.
    pub fn handle_command(&mut self, line: &str) -> bool {
        // v3.1.1: accept full-width slash/letters/space from a Chinese IME, so
        // a full-width slash before `help` reaches the same command as `/help`.
        let normalized = normalize_fullwidth(line.trim());
        let (raw_cmd, rest) = match normalized.split_once(' ') {
            Some((c, r)) => (c, r.trim()),
            None => (normalized.as_str(), ""),
        };
        let Some(spec) = crate::tui::commands::find(raw_cmd) else {
            let suggestion = crate::tui::commands::closest(raw_cmd)
                .map(|c| format!(" Did you mean /{}?", c.name))
                .unwrap_or_default();
            self.status = format!(
                "Unknown command: {raw_cmd}.{suggestion} Type /help for the command list."
            );
            return true;
        };
        match spec.name {
            "quit" => return false,
            // v5.3.0: the explicit stop command. It does what the first
            // Ctrl+C does, and says what it stopped.
            "stop" => {
                self.stop_current_task();
            }
            // v5.3.1: Cruise Mode. `/cruise` toggles it; `/cruise on` and
            // `/cruise off` set it. Switching it off is a stop gesture: the
            // round in flight is cancelled and no further round starts.
            "cruise" => {
                let arg = rest.trim().to_ascii_lowercase();
                match arg.as_str() {
                    // No argument toggles the mode, like /plan.
                    "" => {
                        if self.cruise_on() {
                            if self.turn_started.is_some() && !self.cancel_requested {
                                self.stop_current_task();
                            }
                            self.set_cruise(false);
                        } else {
                            self.set_cruise(true);
                        }
                    }
                    "on" | "true" | "1" => {
                        if !self.cruise_on() {
                            self.set_cruise(true);
                        } else if self.cruise_paused {
                            self.status = "Cruise Mode is already on (paused) - use /cruise resume to continue or /cruise off to disable.".to_string();
                        } else {
                            self.status = "Cruise Mode is already on.".to_string();
                        }
                    }
                    "off" | "false" | "0" => {
                        if self.turn_started.is_some() && !self.cancel_requested {
                            self.stop_current_task();
                        }
                        self.set_cruise(false);
                    }
                    "pause" => self.pause_cruise(),
                    "resume" => self.resume_cruise(),
                    "status" => {
                        let lines = self.cruise_status_lines();
                        self.push_system(lines.join("\n"));
                        self.status = format!(
                            "Cruise Mode: {}",
                            if !self.cruise_on() {
                                "off"
                            } else if self.cruise_paused {
                                "paused"
                            } else {
                                "on"
                            }
                        );
                    }
                    other => {
                        self.status = format!(
                            "usage: /cruise [on|off|pause|resume|status] (got '{other}')"
                        );
                    }
                }
            }
            "automation" => {
                self.open_automation();
            }
            // v5.3.0 (desktop parity): the three desktop panels the terminal
            // could not show at all. Each renders as transcript text so it
            // scrolls, can be copied, and stays in the conversation.
            "atelier" => {
                let lines = crate::tui::gui_panels::atelier_lines(self.output_width());
                self.push_system(crate::tui::gui_panels::block(&lines));
                self.status = format!(
                    "Atelier missions: {} · close mission show <id> for one",
                    close_core::atelier::mission_cards().len()
                );
            }
            "language" => {
                self.cmd_language(rest);
            }
            "config" => {
                let cfg = close_core::config::Config::load_user_config()
                    .unwrap_or_else(|_| close_core::config::Config::default());
                // T08: /config obeys the same /reveal toggle as the transcript.
                let pairs = crate::parity::settings_pairs_with(&cfg, self.reveal_secrets);
                let lines = crate::tui::gui_panels::config_lines(&pairs, self.output_width());
                self.push_system(crate::tui::gui_panels::block(&lines));
                self.status = format!(
                    "Settings: {} keys · close settings set <key> <value> writes config.toml",
                    pairs.len()
                );
            }
            "panels" => {
                // v5.3.1: the panel map became a list the user can walk and
                // open. The desktop app opens its panels from a command
                // palette; the terminal now opens them from the same kind of
                // list, and `/panels map` still prints the whole table.
                if rest.trim() == "map" {
                    let lines = crate::tui::gui_panels::panels_lines();
                    self.push_system(crate::tui::gui_panels::block(&lines));
                    self.status = "Panels: where each desktop panel lives here".to_string();
                } else {
                    self.open_panels();
                }
            }
            "models" => self.cmd_models(rest),
            "copy" => self.cmd_copy(rest),
            "archive" => self.cmd_archive(rest),
            "clear" => {
                self.messages.clear();
                self.tool_log.clear();
                self.reasoning_log.clear();
                self.reasoning.clear();
                self.reasoning_active = false;
                self.status = "Screen cleared (the stored conversation is untouched)".to_string();
            }
            "help" => {
                if rest.is_empty() {
                    self.help_scroll = 0;
                    self.mode = Mode::Help;
                } else if let Some(cmd) = crate::tui::commands::find(rest) {
                    self.push_system(crate::tui::commands::help_for(cmd));
                    self.status = format!("help: /{}", cmd.name);
                } else {
                    self.status = format!(
                        "No such command: {rest} — type /help for the command list"
                    );
                }
            }
            "tools" => {
                if rest.is_empty() {
                    let _ = self.to_agent.send(UserInput::Tools(None));
                    self.status = format!(
                        "Listing {} registered tool(s) on the shared surface...",
                        self.tool_count
                    );
                } else {
                    let _ = self.to_agent.send(UserInput::Tools(Some(rest.to_string())));
                    self.status = format!("Looking up tool '{rest}'...");
                }
            }
            "new" => {
                self.new_session();
            }
            "save" => {
                self.status = match &self.session_id {
                    Some(id) => format!("Saved automatically · session {id}"),
                    None => "Nothing to save yet — send a message first".to_string(),
                };
            }
            "sessions" => {
                self.open_picker();
            }
            "load" => {
                if rest.is_empty() {
                    self.open_picker();
                } else {
                    // A number is a 1-based position in the sidebar list. 0,
                    // an overflowed number and an index past the end must say
                    // "no such conversation", not fall back to the first row
                    // (parse().unwrap_or(0) made /load 0 open row 1). A
                    // non-number is a session id, and only an id that really
                    // exists is opened — otherwise the old path swapped the
                    // screen for an empty phantom conversation.
                    let id = if rest.chars().all(|c| c.is_ascii_digit()) {
                        rest.parse::<usize>()
                            .ok()
                            .and_then(|n| n.checked_sub(1))
                            .and_then(|i| {
                                self.picker
                                    .rows
                                    .get(i)
                                    .map(|r| r.id.clone())
                                    .or_else(|| {
                                        self.store
                                            .as_ref()
                                            .and_then(|s| s.list().into_iter().nth(i))
                                            .map(|r| r.id)
                                    })
                            })
                    } else {
                        self.store.as_ref().and_then(|s| {
                            s.list()
                                .into_iter()
                                .find(|r| r.id == rest)
                                .map(|r| r.id)
                        })
                    };
                    match id {
                        Some(id) => self.open_session(&id),
                        None => {
                            self.status =
                                "No such conversation — /sessions lists them".to_string()
                        }
                    }
                }
            }
            "rename" => {
                if rest.is_empty() {
                    self.status = "Usage: /rename <title>".to_string();
                } else if let (Some(id), Some(store)) = (self.session_id.clone(), self.store.as_ref()) {
                    match store.rename(&id, rest) {
                        Ok(()) => {
                            self.session_title = rest.to_string();
                            self.status = format!("Renamed to '{rest}'");
                        }
                        Err(e) => self.status = format!("Rename failed: {e}"),
                    }
                } else {
                    self.status = "No conversation to rename yet".to_string();
                }
            }
            "delete" => {
                self.status = "Pick a conversation in /sessions, then press d twice".to_string();
                self.open_picker();
            }
            "settings" => {
                self.open_settings();
            }
            "model" => {
                if rest.is_empty() {
                    self.open_settings();
                } else {
                    let cfg = close_core::config::Config::load_user_config()
                        .unwrap_or_else(|_| close_core::config::Config::default());
                    let choices = crate::tui::model_choices_for_config(&cfg);
                    if !choices.is_empty() && !choices.iter().any(|c| c == rest) {
                        self.status = format!(
                            "Unknown model/provider '{rest}'. Configured: {} (use /settings to pick)",
                            choices.join(", ")
                        );
                    } else {
                        self.status = format!("Switching model to '{}'...", rest);
                        self.provider_id = rest.to_string();
                        let _ = self.to_agent.send(UserInput::Model(rest.to_string()));
                        // v5.3.1: the desktop app remembers the profile it
                        // switched to (POST /api/profile/active writes
                        // `[model] active_profile`). The terminal switched
                        // the provider for this process only, so the next
                        // start went back to whatever config.toml said.
                        if cfg.profiles.iter().any(|p| p.name == rest) {
                            self.remember_active_profile(rest);
                        }
                    }
                }
            }
            "provider" => self.cmd_provider(rest),
            "think" => {
                let cfg = close_core::config::Config::load_user_config()
                    .unwrap_or_else(|_| close_core::config::Config::default());
                if rest.is_empty() {
                    let (summary, depth) = crate::parity::thinking_pair(&cfg);
                    self.status = format!("thinking: {summary} · effort {depth}");
                } else {
                    match close_core::config::ReasoningMode::parse(rest) {
                        Some(mode) => {
                            let (on, effort) = crate::tui::effective_reasoning(&cfg);
                            let live = match mode {
                                close_core::config::ReasoningMode::On => true,
                                close_core::config::ReasoningMode::Off => false,
                                close_core::config::ReasoningMode::Auto => on,
                            };
                            let saved = crate::parity::persist_thinking(Some(mode), None);
                            let label =
                                crate::tui::reasoning_label_from("thinking", mode.as_str(), &saved);
                            let _ = self.to_agent.send(UserInput::Reasoning {
                                on: live,
                                effort,
                                label: label.clone(),
                            });
                            self.status = label;
                        }
                        None => {
                            self.status =
                                "usage: /think on | off | auto".to_string();
                        }
                    }
                }
            }
            "effort" => {
                let cfg = close_core::config::Config::load_user_config()
                    .unwrap_or_else(|_| close_core::config::Config::default());
                if rest.is_empty() {
                    let (_, depth) = crate::parity::thinking_pair(&cfg);
                    self.status = format!(
                        "effort: {depth} · usage: /effort low | medium | high | max"
                    );
                } else {
                    match close_core::config::ReasoningEffort::parse(rest) {
                        Some(e) => {
                            let (on, _) = crate::tui::effective_reasoning(&cfg);
                            let saved = crate::parity::persist_thinking(None, Some(e));
                            let label = crate::tui::reasoning_label_from("effort", e.as_str(), &saved);
                            let _ = self.to_agent.send(UserInput::Reasoning {
                                on,
                                effort: Some(e),
                                label: label.clone(),
                            });
                            self.status = label;
                        }
                        None => {
                            self.status =
                                "effort must be low | medium | high | max".to_string();
                        }
                    }
                }
            }
            "reveal" => self.cmd_reveal(),
            "plan" => self.cmd_plan(rest),
            "history" => self.cmd_history(rest),
            "search" => self.cmd_search(rest),
            "compact" => {
                if self.messages.is_empty() && self.session_id.is_none() {
                    self.status = "Nothing to compact yet — send a message first".to_string();
                } else {
                    let _ = self.to_agent.send(UserInput::Compact);
                    self.status = "Compacting older context...".to_string();
                }
            }
            // v3.2 (agent loop parity): followup / steer / inject queues.
            "steer" => {
                let text = rest.trim();
                if text.is_empty() {
                    self.status = "usage: /steer <text>".to_string();
                } else {
                    let _ = self.to_agent.send(UserInput::Steer(text.to_string()));
                    self.status = "Steer queued — delivered at the next step boundary".to_string();
                }
            }
            "inject" | "in" => {
                let text = rest.trim();
                if text.is_empty() {
                    self.status = "usage: /inject <text>".to_string();
                } else {
                    let _ = self.to_agent.send(UserInput::Inject(text.to_string()));
                    self.status = "Context injected — waits for the next step wake".to_string();
                }
            }
            "followup" | "follow" => {
                let text = rest.trim();
                if text.is_empty() {
                    self.status = "usage: /followup <text>".to_string();
                } else {
                    let _ = self.to_agent.send(UserInput::Followup(text.to_string()));
                    self.status = "Followup queued — opens the next turn".to_string();
                }
            }
            "changes" => self.cmd_changes(rest),
            "jobs" => self.cmd_jobs(rest),
            "export" => self.cmd_export(rest),
            "workspace" => self.cmd_workspace(),
            "worktree" | "wt" => self.cmd_worktree(rest),
            "mcp" => self.cmd_mcp(),
            "allowlist" => self.cmd_allowlist(),
            "usage" => self.cmd_usage(),
            "doctor" => self.cmd_doctor(),
            "undo" => {
                if let Some(snap) = self.undo_stack.pop() {
                    let changed = crate::tui::undo::diff(&snap);
                    if changed.is_empty() {
                        self.status = "Nothing changed by the last turn — nothing to undo".to_string();
                        self.undo_stack.push(snap);
                    } else {
                        self.redo_stack.push(crate::tui::undo::snapshot("."));
                        if self.redo_stack.len() > 20 {
                            self.redo_stack.remove(0);
                        }
                        let report = crate::tui::undo::restore(&snap);
                        if let Some(last) = self.messages.last_mut() {
                            if last.role == MessageRole::Assistant {
                                self.messages.pop();
                            }
                        }
                        self.status = format!("Undone — {}", report.summary());
                    }
                } else {
                    self.status = "Nothing to undo".to_string();
                }
            }
            "redo" => {
                if let Some(snap) = self.redo_stack.pop() {
                    self.undo_stack.push(crate::tui::undo::snapshot("."));
                    if self.undo_stack.len() > 20 {
                        self.undo_stack.remove(0);
                    }
                    let report = crate::tui::undo::restore(&snap);
                    self.status = format!("Redone — {}", report.summary());
                } else {
                    self.status = "Nothing to redo".to_string();
                }
            }
            other => {
                self.status = format!(
                    "Command /{other} is listed in /help but has no handler — this is a bug"
                );
            }
        }
        true
    }


    /// v5.3.1: /language - view, export, import, enable or reset the display
    /// dictionary. Uses the same store and schema as `close lang` and the GUI
    /// settings (docs/i18n.md); changes apply immediately without a restart.
    fn cmd_language(&mut self, rest: &str) {
        use close_cli::i18n::{self, Lang};
        let lang = Lang::En;
        let mut parts = rest.split_whitespace();
        let action = parts.next().unwrap_or("status");
        let usage = i18n::t(lang, "lang.usage");
        match action {
            "status" => {
                let st = i18n::current_status();
                let mut lines = vec![i18n::t(lang, "lang.title")];
                let source = match st.source.as_str() {
                    "env" => i18n::t(lang, "lang.source.env"),
                    "active" => i18n::t(lang, "lang.source.active"),
                    _ => i18n::t(lang, "lang.source.builtin"),
                };
                lines.push(format!(
                    "  {}",
                    i18n::tf(
                        lang,
                        "lang.current",
                        &[
                            ("name", &st.name),
                            ("locale", &st.locale),
                            ("source", &source),
                            ("keys", &st.keys.to_string()),
                        ],
                    )
                ));
                if let Some(path) = &st.path {
                    lines.push(format!("  path: {path}"));
                }
                lines.push(format!("  {}", i18n::tf(lang, "lang.dir", &[("dir", &st.dir)])));
                if st.installed.is_empty() {
                    lines.push(format!("  {}", i18n::t(lang, "lang.none")));
                } else {
                    lines.push(format!("  {}", i18n::t(lang, "lang.installed")));
                    for item in &st.installed {
                        lines.push(format!(
                            "    {} ({}, {} keys)",
                            item.name, item.locale, item.keys
                        ));
                    }
                }
                if let Some(err) = &st.error {
                    lines.push(format!(
                        "  {}",
                        i18n::tf(lang, "lang.error", &[("error", err)])
                    ));
                }
                self.push_system(lines.join("\n"));
                self.status = format!("Language: {} ({} keys)", st.name, st.keys);
            }
            "list" => {
                let st = i18n::current_status();
                let mut lines = Vec::new();
                if st.installed.is_empty() {
                    lines.push(i18n::tf(lang, "lang.listEmpty", &[("dir", &st.dir)]));
                } else {
                    lines.push(i18n::t(lang, "lang.installed"));
                    for item in &st.installed {
                        lines.push(format!(
                            "  {} ({}, {} keys)",
                            item.name, item.locale, item.keys
                        ));
                    }
                }
                self.push_system(lines.join("\n"));
                self.status = format!("Language: {} installed dictionary(ies)", st.installed.len());
            }
            "export" => match parts.next() {
                Some(path) => {
                    let p = std::path::Path::new(path);
                    if let Some(parent) = p.parent() {
                        if !parent.as_os_str().is_empty() {
                            if let Err(e) = std::fs::create_dir_all(parent) {
                                self.status = format!("Export failed: {e}");
                                return;
                            }
                        }
                    }
                    match std::fs::write(p, i18n::builtin_dictionary_json()) {
                        Ok(()) => {
                            self.status = i18n::tf(lang, "lang.exported", &[("path", path)]);
                        }
                        Err(e) => self.status = format!("Export failed: {e}"),
                    }
                }
                None => {
                    self.push_system(i18n::builtin_dictionary_json().to_string());
                    self.status = "Language: exported the English dictionary to the transcript".to_string();
                }
            },
            "import" => {
                let Some(file) = parts.next() else {
                    self.status = usage;
                    return;
                };
                let name = parts.next();
                match close_core::i18n::import_file(std::path::Path::new(file), name, true) {
                    Ok(dict) => {
                        i18n::reload();
                        let display = name.map(str::to_string).unwrap_or_else(|| {
                            std::path::Path::new(file)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("dictionary")
                                .trim_end_matches(".json")
                                .to_string()
                        });
                        let msg = i18n::tf(
                            lang,
                            "lang.imported",
                            &[
                                ("name", &display),
                                ("keys", &dict.strings.len().to_string()),
                                ("active", " and enabled"),
                            ],
                        );
                        self.push_system(msg);
                        self.status = i18n::tf(lang, "lang.activated", &[("name", &display)]);
                    }
                    Err(e) => {
                        self.status = format!("Import failed: {e}");
                    }
                }
            }
            "use" => {
                let Some(spec) = parts.next() else {
                    self.status = usage;
                    return;
                };
                match close_core::i18n::use_name_or_file(spec) {
                    Ok(name) => {
                        i18n::reload();
                        let msg = i18n::tf(lang, "lang.activated", &[("name", &name)]);
                        self.push_system(msg.clone());
                        self.status = msg;
                    }
                    Err(e) => {
                        self.status = format!("Language: {e}");
                    }
                }
            }
            "reset" => match close_core::i18n::reset() {
                Ok(()) => {
                    i18n::reload();
                    let msg = i18n::t(lang, "lang.reset");
                    self.push_system(msg.clone());
                    self.status = msg;
                }
                Err(e) => self.status = format!("Reset failed: {e}"),
            },
            other => {
                self.status = i18n::tf(lang, "lang.badArgs", &[("action", other), ("usage", &usage)]);
            }
        }
    }

    fn cmd_provider(&mut self, rest: &str) {
        let cfg = close_core::config::Config::load_user_config()
            .unwrap_or_else(|_| close_core::config::Config::default());
        let choices = crate::tui::model_choices_for_config(&cfg);
        if rest.is_empty() {
            if choices.is_empty() {
                self.status = "No providers configured — add one with `close models add` or in the app's Settings".to_string();
                self.push_system(
                    "Providers: none configured.\nUse `close models add ...` or the app's Settings to add a model profile."
                        .to_string(),
                );
            } else {
                let active = if self.provider_id.is_empty() {
                    crate::tui::initial_provider_id(&cfg)
                } else {
                    self.provider_id.clone()
                };
                let lines: Vec<String> = choices
                    .iter()
                    .map(|id| format!("{} {}", if *id == active { "›" } else { " " }, id))
                    .collect();
                self.push_system(format!(
                    "Providers ({}):\n{}\nSwitch with /provider <id>.",
                    choices.len(),
                    lines.join("\n")
                ));
                self.status = format!(
                    "providers: {} configured · active {}",
                    choices.len(),
                    active
                );
            }
        } else if !choices.is_empty() && !choices.iter().any(|c| c == rest) {
            self.status = format!(
                "Unknown provider '{rest}'. Configured: {} (use /provider to list)",
                choices.join(", ")
            );
        } else {
            let _ = self.to_agent.send(UserInput::Model(rest.to_string()));
            self.provider_id = rest.to_string();
            self.status = format!("Switching provider to '{rest}'...");
        }
    }

    fn cmd_plan(&mut self, rest: &str) {
        match rest {
            "" => {
                let plan = self.session_id.clone().and_then(|id| {
                    self.store.as_ref().and_then(|s| s.active_plan(&id))
                });
                let mode = if self.plan_mode { "plan (read-only)" } else { "build" };
                let body = match plan {
                    Some(p) if !p.trim().is_empty() => p,
                    _ => "(no stored plan for this conversation yet)".to_string(),
                };
                self.push_system(format!("Mode: {mode}\nStored plan:\n{body}"));
                self.status = format!("plan mode: {mode}");
            }
            "on" | "plan" => {
                self.plan_mode = true;
                let _ = self.to_agent.send(UserInput::Plan(true));
                self.status = "Plan mode (read-only) — press Tab to Build".to_string();
            }
            "off" | "build" | "do" => {
                self.plan_mode = false;
                let _ = self.to_agent.send(UserInput::Plan(false));
                self.status = "Build mode — press Tab to Plan".to_string();
            }
            other => {
                self.status = format!(
                    "usage: /plan on | off (no argument shows the stored plan) — got '{other}'"
                );
            }
        }
    }

    fn cmd_history(&mut self, rest: &str) {
        let n = if rest.is_empty() {
            10
        } else {
            match rest.parse::<usize>() {
                Ok(v) if (1..=100).contains(&v) => v,
                _ => {
                    self.status = "usage: /history [1-100] (default 10)".to_string();
                    return;
                }
            }
        };
        let Some(id) = self.session_id.clone() else {
            self.status = "No conversation yet — send a message first".to_string();
            return;
        };
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        let rows = store.messages(&id);
        let total = rows.len();
        let title = self.session_title.clone();
        if total == 0 {
            self.push_system(format!("History · {title}\n(no stored messages yet)"));
            self.status = "history: 0 message(s)".to_string();
            return;
        }
        let shown: Vec<_> = rows.iter().rev().take(n).collect::<Vec<_>>().into_iter().rev().collect();
        let lines: Vec<String> = shown
            .iter()
            .map(|r| {
                let text = r.content.split_whitespace().collect::<Vec<_>>().join(" ");
                let clipped = if text.chars().count() > 120 {
                    format!("{}…", text.chars().take(119).collect::<String>())
                } else {
                    text
                };
                format!(
                    "[{}] {} · {}",
                    r.role,
                    r.created_at.chars().take(19).collect::<String>(),
                    clipped
                )
            })
            .collect();
        self.push_system(format!(
            "History · {title} ({total} message(s), last {})\n{}",
            shown.len(),
            lines.join("\n")
        ));
        self.status = format!("history: {} message(s)", total);
    }

    /// Re-read the profile/provider ids the model row offers.
    ///
    /// v5.3.1: after a profile is added, changed or removed the settings
    /// sheet must show the new list, not the one that was there when the
    /// terminal started.
    fn refresh_model_choices(&mut self) {
        let cfg = close_core::config::Config::load_user_config()
            .unwrap_or_else(|_| close_core::config::Config::default());
        self.model_choices = crate::tui::model_choices_for_config(&cfg);
    }

    /// Open the panel palette.
    ///
    /// v5.3.1: `/panels` used to print a table and stop. The desktop app
    /// opens its panels from a palette; the terminal now opens them from a
    /// list the user walks with j/k and opens with Enter.
    fn open_panels(&mut self) {
        let rows = crate::tui::gui_panels::panel_entries()
            .into_iter()
            .map(|e| crate::tui::panels::ListRow {
                id: e.panel.to_string(),
                label: e.panel.to_string(),
                detail: e.commands.to_string(),
            })
            .collect();
        self.panels = crate::tui::panels::ListPicker::new(rows);
        self.mode = Mode::Panels;
        self.status = format!("Panels: {} entries — Enter opens, Esc closes", self.panels.rows.len());
    }

    /// Run the command the selected panel row points at.
    fn open_selected_panel(&mut self) {
        let Some(entry) = crate::tui::gui_panels::panel_entries()
            .into_iter()
            .find(|e| e.panel == self.panels.selected().map(|r| r.id.as_str()).unwrap_or(""))
        else {
            self.mode = Mode::Normal;
            return;
        };
        match entry.runnable {
            Some(command) => {
                self.mode = Mode::Normal;
                let _ = self.handle_command(command);
            }
            None => {
                self.status = format!("{}: only in the app — {}", entry.panel, entry.commands);
            }
        }
    }

    /// Remember the profile the user just switched to.
    ///
    /// v5.3.1: without this the choice was lost at the next start of the
    /// terminal, while the desktop app remembered it. A failure to write is
    /// reported, never swallowed.
    fn remember_active_profile(&mut self, name: &str) {
        match crate::parity::persist_active_profile(name) {
            Ok(true) => {
                self.status = format!("Switched to '{name}' and saved it to config.toml");
            }
            Ok(false) => {}
            Err(e) => {
                self.set_toast(format!(
                    "Switched to '{name}', but config.toml could not be updated: {e}"
                ));
            }
        }
    }
    /// `/models` — the terminal's model sheet.
    ///
    /// v5.3.1: the terminal could SWITCH a model but never ADD or EDIT one,
    /// so a model whose endpoint or window was wrong had to be fixed in the
    /// desktop app or by hand in `config.toml`. The desktop app's model sheet
    /// is a form; a terminal form is a command with arguments, and the two
    /// write the same file through the same helpers.
    fn cmd_models(&mut self, rest: &str) {
        let cfg = close_core::config::Config::load_user_config()
            .unwrap_or_else(|_| close_core::config::Config::default());
        let mut parts = rest.split_whitespace();
        let sub = parts.next().unwrap_or("").to_string();
        match sub.as_str() {
            "" | "list" | "ls" => {
                let lines = crate::parity::profile_lines(&cfg);
                let mut out = Vec::new();
                if lines.is_empty() {
                    out.push("No model profiles are configured yet.".to_string());
                } else {
                    out.push("Model profiles:".to_string());
                    for l in &lines {
                        out.push(format!("  {l}"));
                    }
                }
                out.push(String::new());
                out.push(crate::tui::model_config::HELP.to_string());
                self.push_system(out.join("\n"));
                self.status = format!("models: {} profile(s)", cfg.profiles.len());
            }
            "add" => {
                let args: Vec<&str> = parts.collect();
                let name = args.first().copied().unwrap_or("");
                let base_url = args.get(1).copied().unwrap_or("");
                let api_key = args.get(2).copied().unwrap_or("");
                let model = args.get(3).copied().unwrap_or("");
                let window = args.get(4).and_then(|w| w.parse::<u64>().ok());
                match crate::parity::add_profile(name, base_url, api_key, model, window) {
                    Ok(msg) => {
                        self.status = msg.clone();
                        self.refresh_model_choices();
                    }
                    Err(e) => self.set_toast(format!("{e}")),
                }
            }
            "set" | "edit" => {
                let args: Vec<&str> = parts.collect();
                let name = args.first().copied().unwrap_or("");
                let field = args.get(1).copied().unwrap_or("");
                let value = args.get(2).copied().unwrap_or("");
                match crate::parity::set_profile_field(name, field, value) {
                    Ok(msg) => {
                        self.status = format!("{name}: {msg}");
                        self.refresh_model_choices();
                    }
                    Err(e) => self.set_toast(format!("{e}")),
                }
            }
            "remove" | "rm" | "delete" => {
                let name = parts.next().unwrap_or("");
                match crate::parity::remove_profile(name) {
                    Ok(msg) => {
                        self.status = msg.clone();
                        self.refresh_model_choices();
                    }
                    Err(e) => self.set_toast(format!("{e}")),
                }
            }
            "use" | "switch" => {
                let name = parts.next().unwrap_or("");
                if name.is_empty() {
                    self.set_toast("usage: /models use <profile>");
                    return;
                }
                if !cfg.profiles.iter().any(|p| p.name == name) {
                    self.set_toast(format!("no profile named '{name}'"));
                    return;
                }
                self.status = format!("Switching model to '{name}'...");
                self.provider_id = name.to_string();
                let _ = self.to_agent.send(UserInput::Model(name.to_string()));
                self.remember_active_profile(name);
            }
            other => {
                self.set_toast(format!("unknown /models subcommand '{other}'"));
            }
        }
    }

    /// `/copy` — put text on the system clipboard.
    ///
    /// v5.3.1: the desktop app copies with the browser clipboard API; a
    /// terminal asks the emulator with OSC 52. `/copy` copies the last
    /// answer, `/copy <n>` the n-th message of this conversation.
    fn cmd_copy(&mut self, rest: &str) {
        let wanted = rest.trim();
        let text = if wanted.is_empty() {
            self.messages
                .iter()
                .rev()
                .find(|m| m.role == MessageRole::Assistant && !m.content.trim().is_empty())
                .map(|m| m.content.clone())
        } else {
            match wanted.parse::<usize>() {
                Ok(n) if n >= 1 => self.messages.get(n - 1).map(|m| m.content.clone()),
                Ok(_) => None,
                Err(_) => None,
            }
        };
        let Some(text) = text else {
            self.set_toast(if wanted.is_empty() {
                "Nothing to copy yet — this conversation has no answer".to_string()
            } else {
                format!("no message number {wanted}")
            });
            return;
        };
        match crate::tui::clipboard::copy_to_clipboard(&text) {
            Ok(_) => {
                self.status = format!("Copied {} character(s) to the clipboard", text.chars().count());
            }
            Err(e) => self.set_toast(format!("Copy failed: {e}")),
        }
    }

    /// `/archive` — archive or unarchive this conversation.
    ///
    /// v5.3.1: the desktop app can archive a conversation and bring it back;
    /// the terminal could only delete one. Archiving is the same row in the
    /// same database, so both front ends see it.
    fn cmd_archive(&mut self, rest: &str) {
        let Some(id) = self.session_id.clone() else {
            self.set_toast("No conversation to archive yet — send a message first".to_string());
            return;
        };
        let Some(store) = self.store.as_ref() else {
            self.set_toast("Session store unavailable".to_string());
            return;
        };
        let archived = match rest.trim().to_ascii_lowercase().as_str() {
            "" | "on" | "true" | "archive" => true,
            "off" | "false" | "unarchive" => false,
            other => {
                self.set_toast(format!("usage: /archive [on|off] (got '{other}')"));
                return;
            }
        };
        match store.set_archived(&id, archived) {
            Ok(()) => {
                self.status = if archived {
                    format!("Archived conversation {id}")
                } else {
                    format!("Unarchived conversation {id}")
                };
            }
            Err(e) => self.set_toast(format!("Archive failed: {e}")),
        }
    }
    fn cmd_search(&mut self, rest: &str) {
        let query = rest.trim();
        if query.is_empty() {
            self.status = "usage: /search <query>".to_string();
            return;
        }
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        match store.search(query) {
            Ok((sessions, hits)) => {
                if sessions.is_empty() && hits.is_empty() {
                    self.push_system(format!("Search '{query}': no matches"));
                    self.status = "search: 0 matches".to_string();
                    return;
                }
                let mut lines = Vec::new();
                if !sessions.is_empty() {
                    lines.push(format!("Conversations ({}):", sessions.len()));
                    for s in sessions.iter().take(12) {
                        lines.push(format!(
                            "  {}  {}",
                            s.id.chars().take(8).collect::<String>(),
                            s.title
                        ));
                    }
                }
                if !hits.is_empty() {
                    lines.push(format!("Messages ({}):", hits.len()));
                    for h in hits.iter().take(12) {
                        let snippet: String = h
                            .snippet
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(160)
                            .collect();
                        lines.push(format!(
                            "  [{}] {} · {}",
                            h.role,
                            h.ts.chars().take(19).collect::<String>(),
                            snippet
                        ));
                    }
                }
                self.push_system(format!("Search '{query}':\n{}", lines.join("\n")));
                self.status = format!(
                    "search: {} conversation(s), {} message(s)",
                    sessions.len(),
                    hits.len()
                );
            }
            Err(e) => self.status = format!("Search failed: {e}"),
        }
    }

    fn cmd_changes(&mut self, rest: &str) {
        let n = if rest.is_empty() {
            10
        } else {
            match rest.parse::<usize>() {
                Ok(v) if v <= 1000 => v,
                _ => {
                    self.status = "usage: /changes [0-1000] (default 10, 0 = all)".to_string();
                    return;
                }
            }
        };
        let limit = if n == 0 { usize::MAX } else { n };
        let manifests = close_core::journal::list_recent_manifests(limit);
        let mut lines = Vec::new();
        for m in &manifests {
            for c in &m.changes {
                let glyph = match c.kind.as_str() {
                    "created" => "+",
                    "deleted" => "-",
                    _ => "~",
                };
                let undoable = if close_core::journal::change_is_undoable(c) {
                    "undoable"
                } else {
                    "not undoable"
                };
                lines.push(format!(
                    "{glyph} {}  (task {} · {})",
                    c.path.display(),
                    m.task_id.chars().take(8).collect::<String>(),
                    undoable
                ));
            }
        }
        if lines.is_empty() {
            self.push_system("No file changes recorded yet.".to_string());
            self.status = "changes: 0 file(s)".to_string();
            return;
        }
        let total = lines.len();
        let shown = 40;
        let mut body = lines.into_iter().take(shown).collect::<Vec<_>>().join("\n");
        if total > shown {
            body.push_str(&format!("\n… +{} more", total - shown));
        }
        self.push_system(format!(
            "Changes ({} file(s) across {} turn(s)):\n{}",
            total,
            manifests.len(),
            body
        ));
        self.status = format!("changes: {total} file(s)");
    }

    fn cmd_jobs(&mut self, rest: &str) {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        let sub = parts.first().copied().unwrap_or("list");
        match sub {
            "list" => {
                let session = self.session_id.clone();
                self.jobs_list(session.as_deref());
            }
            "all" => self.jobs_list(None),
            "show" => {
                if parts.len() != 2 {
                    self.status = "usage: /jobs [list|all|show <id>|stop <id>]".to_string();
                } else {
                    self.jobs_show(parts[1]);
                }
            }
            "stop" => {
                if parts.len() != 2 {
                    self.status = "usage: /jobs [list|all|show <id>|stop <id>]".to_string();
                } else {
                    let found = self
                        .store
                        .as_ref()
                        .and_then(|s| s.bg_job(parts[1]).ok().flatten());
                    match found {
                        Some(row) => {
                            let id = row.id.clone();
                            let _ = self.to_agent.send(UserInput::StopJob(id.clone()));
                            self.status = format!(
                                "Stopping background job {}...",
                                id.chars().take(12).collect::<String>()
                            );
                        }
                        None => {
                            self.status = format!(
                                "No background job matches '{}' — use /jobs to list",
                                parts[1]
                            );
                        }
                    }
                }
            }
            other => {
                let found = self
                    .store
                    .as_ref()
                    .and_then(|s| s.bg_job(other).ok().flatten());
                if found.is_some() && parts.len() == 1 {
                    self.jobs_show(other);
                } else {
                    self.status = "usage: /jobs [list|all|show <id>|stop <id>]".to_string();
                }
            }
        }
    }

    fn jobs_list(&mut self, session: Option<&str>) {
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        match store.bg_jobs(session) {
            Ok(rows) => {
                if rows.is_empty() {
                    let scope = if session.is_some() { "this conversation" } else { "any conversation" };
                    self.push_system(format!(
                        "Background jobs: none for {scope} yet. The model can start one with bg_start; use /jobs all to see other conversations."
                    ));
                    self.status = "jobs: 0".to_string();
                    return;
                }
                let lines: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        format!(
                            "{} [{}] {}{} {}",
                            r.id.chars().take(12).collect::<String>(),
                            r.status,
                            r.kind,
                            r.tool
                                .as_deref()
                                .map(|t| format!("/{t}"))
                                .unwrap_or_default(),
                            r.summary
                                .as_deref()
                                .map(|s| format!("· {s}"))
                                .unwrap_or_default()
                        )
                    })
                    .collect();
                let scope = if session.is_some() { "this conversation" } else { "all conversations" };
                self.push_system(format!(
                    "Background jobs ({scope}, {}):\n{}",
                    rows.len(),
                    lines.join("\n")
                ));
                self.status = format!("jobs: {}", rows.len());
            }
            Err(e) => self.status = format!("Could not list background jobs: {e}"),
        }
    }

    fn jobs_show(&mut self, id: &str) {
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        let row = match store.bg_job(id) {
            Ok(Some(r)) => r,
            Ok(None) => {
                self.status = format!("No background job matches '{id}' — use /jobs to list");
                return;
            }
            Err(e) => {
                self.status = format!("Could not read background job: {e}");
                return;
            }
        };
        let body;
        if let Some(path) = row.output_path.as_deref() {
            match std::fs::read(path) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let total = text.chars().count();
                    body = if total > 4000 {
                        format!("…({} earlier chars)\n{}", total - 4000, text.chars().skip(total - 4000).collect::<String>())
                    } else {
                        text.to_string()
                    };
                }
                Err(e) => body = format!("(log unreadable at {path}: {e})"),
            }
        } else {
            body = "(no output log recorded)".to_string();
        }
        self.push_system(format!(
            "Job {} [{}] {}{}\nexit={} path={}\n{}\n{}",
            row.id,
            row.status,
            row.kind,
            row.tool
                .as_deref()
                .map(|t| format!("/{t}"))
                .unwrap_or_default(),
            row.exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "-".to_string()),
            row.output_path.as_deref().unwrap_or("-"),
            row.summary.as_deref().unwrap_or(""),
            body.trim_end()
        ));
        self.status = format!("job {} [{}]", row.id.chars().take(12).collect::<String>(), row.status);
    }

    fn cmd_export(&mut self, rest: &str) {
        let mut parts = rest.split_whitespace();
        let format = match parts.next() {
            None => "json",
            Some("json") => "json",
            Some("md") => "md",
            Some(other) => {
                self.status = format!(
                    "usage: /export [json|md] [path] — unsupported format '{other}'"
                );
                return;
            }
        };
        let path_arg = parts.next();
        if parts.next().is_some() {
            self.status =
                "usage: /export [json|md] [path] — paths with spaces are not supported here"
                    .to_string();
            return;
        }
        let Some(id) = self.session_id.clone() else {
            self.status = "No conversation to export yet — send a message first".to_string();
            return;
        };
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        match store.export_text(&id, format) {
            Ok(text) => {
                let path = match path_arg {
                    Some(p) => std::path::PathBuf::from(p),
                    None => std::path::PathBuf::from(format!(
                        "close-session-{}.{}",
                        id.chars().take(8).collect::<String>(),
                        format
                    )),
                };
                match std::fs::write(&path, &text) {
                    Ok(()) => {
                        self.push_system(format!(
                            "Exported '{}' ({}) to {} ({} bytes).",
                            self.session_title,
                            format,
                            path.display(),
                            text.len()
                        ));
                        self.status = format!("exported to {}", path.display());
                    }
                    Err(e) => {
                        self.status = format!("Export failed: could not write {}: {e}", path.display())
                    }
                }
            }
            Err(e) => self.status = format!("Export failed: {e}"),
        }
    }

    /// v5.3.1: `/worktree` - the user-visible git worktree of THIS
    /// conversation. Without an argument it reports where the session's tools
    /// resolve their paths; `enter <name>` creates (or reuses) a worktree in
    /// the Close pool and moves the session into it; `exit` moves the session
    /// back to the checkout it came from and reports what changed in the
    /// worktree. Nothing here is ever merged automatically.
    fn cmd_worktree(&mut self, rest: &str) {
        let session = self.session_id.clone().unwrap_or_default();
        let (verb, arg) = match rest.split_once(char::is_whitespace) {
            Some((v, tail)) => (v.trim().to_ascii_lowercase(), tail.trim().to_string()),
            None => (rest.trim().to_ascii_lowercase(), String::new()),
        };
        match verb.as_str() {
            "" => match close_core::session_worktree::current(&session) {
                Some(wt) => {
                    self.push_system(format!(
                        "Worktree\n  path: {}\n  branch: {}\n  repository: {}\n  the session's tools work inside this worktree; /worktree exit returns to {}",
                        wt.path.display(),
                        wt.branch,
                        wt.repo.display(),
                        wt.base_dir.display(),
                    ));
                    self.status = format!("worktree: {}", wt.path.display());
                }
                None => {
                    self.push_system(
                        "Worktree\n  this conversation is not in a worktree.\n  /worktree enter <name> creates one (or reuses it) and moves the session's tools inside; nothing is ever merged automatically.".to_string(),
                    );
                    self.status = "not in a worktree".to_string();
                }
            },
            "enter" => {
                if arg.is_empty() {
                    self.status = "usage: /worktree enter <name>".to_string();
                    return;
                }
                let base = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
                match close_core::session_worktree::enter(&session, &base, &arg, "", "") {
                    Ok(wt) => {
                        self.push_system(format!(
                            "Entered the worktree.\n  path: {}\n  branch: {}\n  the session's tools now work inside this worktree; /worktree exit returns to {}\n  nothing is merged automatically.",
                            wt.path.display(),
                            wt.branch,
                            wt.base_dir.display(),
                        ));
                        self.status = format!("worktree: {}", wt.path.display());
                    }
                    Err(e) => {
                        self.status = format!("/worktree enter: {e}");
                    }
                }
            }
            "exit" => match close_core::session_worktree::leave(&session) {
                Some(wt) => {
                    let diff = close_core::session_worktree::diff_summary(&wt);
                    self.push_system(format!(
                        "Left the worktree.\n  path: {} (kept on disk)\n  branch: {}\n  changed while inside: {} files, +{}-{}\n  merging is a separate, explicit act.",
                        wt.path.display(),
                        wt.branch,
                        diff.files,
                        diff.insertions,
                        diff.deletions,
                    ));
                    self.status = format!("left worktree {}", wt.path.display());
                }
                None => {
                    self.status = "not in a worktree".to_string();
                }
            },
            other => {
                self.status = format!(
                    "unknown /worktree verb '{other}': use /worktree, /worktree enter <name> or /worktree exit"
                );
            }
        }
    }

    fn cmd_workspace(&mut self) {
        let cfg = close_core::config::Config::load_auto();
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| ".".to_string());
        let roots = if cfg.tools.allowed_dirs.is_empty() {
            "(default: current directory; no allowed_dirs configured)".to_string()
        } else {
            cfg.tools
                .allowed_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let sandbox = close_core::sandbox::mode().as_str();
        let mode = if self.plan_mode { "plan (read-only)" } else { "build" };
        self.push_system(format!(
            "Workspace\n  cwd: {cwd}\n  allowed roots: {roots}\n  sandbox: {sandbox}\n  mode: {mode}\n  keys: Tab toggles Plan/Build · /changes lists recorded file changes"
        ));
        self.status = format!("workspace: {cwd}");
    }

    fn cmd_mcp(&mut self) {
        let cfg = close_mcp::config::McpConfig::load();
        let path = close_mcp::config::McpConfig::path();
        if cfg.servers.is_empty() {
            self.push_system(format!(
                "MCP: no servers configured in {} (add them there to expose their tools).",
                path.display()
            ));
            self.status = "mcp: 0 servers".to_string();
            return;
        }
        let mut names: Vec<&String> = cfg.servers.keys().collect();
        names.sort();
        let lines: Vec<String> = names
            .into_iter()
            .filter_map(|name| {
                let entry = cfg.servers.get(name)?;
                let how = entry
                    .url
                    .clone()
                    .or_else(|| entry.command.clone())
                    .unwrap_or_default();
                // T08: a URL may carry a password; the MCP list is drawn like
                // the rest of the transcript, masked unless revealed.
                let how = self.shown(&how).to_string();
                Some(format!(
                    "- {name} [{}] {how}",
                    if entry.enabled { "enabled" } else { "disabled" }
                ))
            })
            .collect();
        self.push_system(format!(
            "MCP servers ({} in {}):\n{}",
            cfg.servers.len(),
            path.display(),
            lines.join("\n")
        ));
        self.status = format!("mcp: {} server(s)", cfg.servers.len());
    }

    /// T08: toggle credential masking in the transcript.
    fn cmd_reveal(&mut self) {
        self.reveal_secrets = !self.reveal_secrets;
        self.status = if self.reveal_secrets {
            "Secrets revealed - /reveal hides them again".to_string()
        } else {
            "Secrets masked".to_string()
        };
    }

    /// T08: the display copy of a transcript text. The stored message and
    /// everything sent to the model stay untouched; only the drawing is masked.
    pub fn shown<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.reveal_secrets {
            std::borrow::Cow::Borrowed(text)
        } else {
            std::borrow::Cow::Owned(close_core::secret_mask::mask(text))
        }
    }

    fn cmd_allowlist(&mut self) {
        let cfg = close_core::config::Config::load_auto();
        let rules = cfg.model.as_ref().map(|m| m.allowlist.clone()).unwrap_or_default();
        if rules.is_empty() {
            self.push_system(
                "Allowlist: nothing permanently allowed.\nAdd a rule with `close allowlist add ...`."
                    .to_string(),
            );
            self.status = "allowlist: 0 rule(s)".to_string();
            return;
        }
        let lines: Vec<String> = rules.iter().map(|r| format!("  ✓ {r}")).collect();
        self.push_system(format!(
            "Allowlist ({} rule(s)):\n{}",
            rules.len(),
            lines.join("\n")
        ));
        self.status = format!("allowlist: {} rule(s)", rules.len());
    }

    fn cmd_usage(&mut self) {
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
        match store.usage_summary(30) {
            Ok(v) => {
                let num = |bucket: &str, key: &str| -> u64 {
                    v.get(bucket)
                        .and_then(|b| b.get(key))
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0)
                };
                let mut lines = Vec::new();
                for (label, key) in [
                    ("Today", "today"),
                    ("Last 7 days", "week"),
                    ("Last 30 days", "month"),
                    ("All time", "all"),
                ] {
                    if v.get(key).is_some() {
                        lines.push(format!(
                            "  {label}: {} tokens ({} in / {} out · {} turns)",
                            num(key, "total_tokens"),
                            num(key, "prompt_tokens"),
                            num(key, "completion_tokens"),
                            num(key, "turns")
                        ));
                    }
                }
                if lines.is_empty() {
                    lines.push("  (no usage recorded yet)".to_string());
                }
                self.push_system(format!("Usage\n{}", lines.join("\n")));
                self.status = "usage: loaded".to_string();
            }
            Err(e) => self.status = format!("Could not read usage ledger: {e}"),
        }
    }

    fn cmd_doctor(&mut self) {
        let mut report: Vec<String> = Vec::new();
        let mut warnings = 0usize;
        match close_core::config::Config::load_user_config() {
            Ok(cfg) => {
                report.push(format!(
                    "[ok] config: loaded ({} profile(s), {} provider(s))",
                    cfg.profiles.len(),
                    cfg.providers.len()
                ));
                let choices = crate::tui::model_choices_for_config(&cfg);
                if choices.is_empty() {
                    warnings += 1;
                    report.push(
                        "[warn] providers: none configured — run `close models add` or add one in the app's Settings"
                            .to_string(),
                    );
                } else {
                    let active = if self.provider_id.is_empty() {
                        crate::tui::initial_provider_id(&cfg)
                    } else {
                        self.provider_id.clone()
                    };
                    report.push(format!(
                        "[ok] providers: {} configured · active {}",
                        choices.len(),
                        active
                    ));
                }
                let mcp = close_mcp::config::McpConfig::load();
                let enabled = mcp.servers.values().filter(|e| e.enabled).count();
                report.push(format!(
                    "[ok] mcp: {} server(s) configured ({} enabled)",
                    mcp.servers.len(),
                    enabled
                ));
                let rules = cfg.model.as_ref().map(|m| m.allowlist.len()).unwrap_or(0);
                report.push(format!("[ok] allowlist: {rules} permanent rule(s)"));
            }
            Err(e) => {
                warnings += 1;
                report.push(format!("[error] config: could not load — {e}"));
            }
        }
        match self.store.as_ref() {
            Some(s) => report.push(format!(
                "[ok] database: {} ({} conversation(s))",
                close_core::journal::data_root().join("close.db").display(),
                s.list().len()
            )),
            None => {
                warnings += 1;
                report.push(
                    "[error] database: unavailable — run `close session list` to see the error"
                        .to_string(),
                );
            }
        }
        report.push(format!("[ok] sandbox: {}", close_core::sandbox::mode().as_str()));
        report.push(format!(
            "[ok] tools: {} registered on the shared surface",
            self.tool_count
        ));
        report.push(format!(
            "[ok] model: {} (provider {})",
            self.model_name,
            if self.provider_id.is_empty() { "-" } else { &self.provider_id }
        ));
        let summary = if warnings == 0 {
            "Doctor: all checks passed".to_string()
        } else {
            format!("Doctor: {warnings} warning(s) — see the note above")
        };
        self.push_system(format!("Doctor\n{}", report.join("\n")));
        self.status = summary;
    }

    /// v3.1.2: open/refresh the automation panel.
    pub fn open_automation(&mut self) {
        self.refresh_automation();
        self.automation_sel = 0;
        self.automation_confirm_delete = false;
        self.mode = Mode::Automation;
        self.status = format!(
            "Automation: {} item(s) · j/k move · p/Enter act · d delete · r refresh · Esc close",
            self.automation_rows.len()
        );
    }

    /// Reload every automation list the panel shows from the same durable
    /// stores the GUI and the model tools use.
    pub fn refresh_automation(&mut self) {
        use close_core::automation::{goal, schedule, team, workflow, webhook};
        let mut rows: Vec<crate::tui::panels::AutomationRow> = Vec::new();
        if let Ok(page) = schedule::list(&schedule::ScheduleListFilter {
            active: None,
            limit: Some(30),
            offset: Some(0),
        }) {
            for t in page.items {
                rows.push(crate::tui::panels::AutomationRow {
                    kind: "schedule".into(),
                    id: t.id.clone(),
                    label: format!("[{}] {} · {}", t.status.as_str(), t.timing.kind_str(), t.title),
                    detail: format!("next {} · {}", t.scheduled_at_local(), t.target.kind_str()),
                    revision: t.revision,
                });
            }
        }
        let sid = self.session_id.clone().unwrap_or_else(|| "default".to_string());
        if let Ok(Some(g)) = goal::get(&sid) {
            rows.push(crate::tui::panels::AutomationRow {
                kind: "goal".into(),
                id: g.id.clone(),
                label: format!("[{}] goal · {}", g.phase.as_str(), g.objective),
                detail: format!("rounds {}/{} · {}", g.rounds_started, g.max_goal_rounds, g.activation()),
                revision: g.revision,
            });
        }
        if let Ok(v) = team::list(&sid, &Default::default()) {
            if let Some(tasks) = v["tasks"].as_array() {
                for t in tasks {
                    rows.push(crate::tui::panels::AutomationRow {
                        kind: "team".into(),
                        id: t["id"].as_str().unwrap_or("").to_string(),
                        label: format!(
                            "[{}] {} · {}",
                            t["status"].as_str().unwrap_or(""),
                            t["owner"].as_str().unwrap_or("unowned"),
                            t["subject"].as_str().unwrap_or("")
                        ),
                        detail: format!(
                            "ready={} blockers={}",
                            t["ready"].as_bool().unwrap_or(false),
                            t["blockedBy"]
                        ),
                        revision: t["revision"].as_u64().unwrap_or(0),
                    });
                }
            }
        }
        if let Ok(defs) = workflow::list_definitions() {
            for d in defs {
                rows.push(crate::tui::panels::AutomationRow {
                    kind: "workflow".into(),
                    id: d.name.clone(),
                    label: format!("workflow · {} ({})", d.name, if d.builtin { "builtin" } else { "user" }),
                    detail: format!("{} step(s)", d.steps.len()),
                    revision: 0,
                });
            }
        }
        if let Ok(rules) = webhook::list_rules() {
            for r in rules {
                rows.push(crate::tui::panels::AutomationRow {
                    kind: "webhook".into(),
                    id: r.id.clone(),
                    label: format!("[{}] webhook · {}", if r.enabled { "on" } else { "off" }, r.name),
                    detail: format!("hits {} · {}", r.trigger_count, if r.secret.is_some() { "signed" } else { "open" }),
                    revision: 0,
                });
            }
        }
        if let Ok(runs) = workflow::list_runs(10) {
            for run in runs {
                rows.push(crate::tui::panels::AutomationRow {
                    kind: "run".into(),
                    id: run.id.clone(),
                    label: format!("[{}] run · {}", format!("{:?}", run.status).to_lowercase(), run.workflow),
                    detail: format!("agents {} · {}", run.agents_started, run.error.unwrap_or_default()),
                    revision: 0,
                });
            }
        }
        if let Ok(notices) = webhook::list_notifications(false, 10) {
            for n in notices {
                rows.push(crate::tui::panels::AutomationRow {
                    kind: "notice".into(),
                    id: n.id.clone(),
                    label: format!("[{}] notice · {}", if n.read { "read" } else { "unread" }, n.title),
                    detail: n.message,
                    revision: 0,
                });
            }
        }
        self.automation_rows = rows;
        self.automation_sel = self.automation_sel.min(self.automation_rows.len().saturating_sub(1));
    }

    /// Apply the primary action (p / Enter / Space) to the selected row.
    fn automation_toggle(&mut self) {
        use close_core::automation::{goal, schedule, team, webhook};
        let Some(row) = self.automation_rows.get(self.automation_sel).cloned() else {
            self.status = "Automation: nothing selected".into();
            return;
        };
        self.automation_confirm_delete = false;
        let msg = match row.kind.as_str() {
            "schedule" => match schedule::view(&row.id) {
                Ok(Some(rec)) => {
                    let patch = schedule::SchedulePatch {
                        active: Some(rec.status != schedule::TaskStatus::Active),
                        ..Default::default()
                    };
                    match schedule::edit_at(&rec.id, Some(&patch), false, None, None, close_core::automation::now_ms()) {
                        Ok(_) => format!("schedule {} -> {}", rec.id, if rec.status == schedule::TaskStatus::Active { "paused" } else { "active" }),
                        Err(e) => format!("schedule {}: {}", rec.id, e.message),
                    }
                }
                Ok(None) => format!("schedule {} not found", row.id),
                Err(e) => e.message,
            },
            "goal" => {
                let sid = self.session_id.clone().unwrap_or_else(|| "default".to_string());
                match goal::get(&sid) {
                    Ok(Some(g)) => {
                        let res = if g.phase == goal::GoalPhase::Active {
                            goal::pause(&sid, &g.id, g.revision).map(|_| "paused".to_string())
                        } else {
                            goal::resume(&sid, &g.id, g.revision).map(|_| "resumed".to_string())
                        };
                        match res {
                            Ok(what) => format!("goal {} -> {}", g.id, what),
                            Err(e) => format!("goal {}: {}", g.id, e.message),
                        }
                    }
                    _ => "no goal in this conversation".into(),
                }
            }
            "team" => {
                let sid = self.session_id.clone().unwrap_or_else(|| "default".to_string());
                match team::get(&sid, &row.id) {
                    Ok(t) => {
                        let status = t["status"].as_str().unwrap_or("");
                        let action = match status {
                            "pending" => "claim",
                            "in_progress" => "complete",
                            _ => "reopen",
                        };
                        let req = team::TeamUpdateRequest {
                            task_id: row.id.clone(),
                            expected_revision: t["revision"].as_u64().unwrap_or(0),
                            action: action.into(),
                            ..Default::default()
                        };
                        match team::update(&sid, "root", &req) {
                            Ok(v) => format!("team {} {} -> {}", row.id, action, v["status"].as_str().unwrap_or("")),
                            Err(e) => format!("team {}: {}", row.id, e.message),
                        }
                    }
                    Err(e) => e.message,
                }
            }
            "webhook" => match webhook::get_rule(&row.id) {
                Ok(Some(r)) => {
                    let patch = webhook::RulePatch { enabled: Some(!r.enabled), ..Default::default() };
                    match webhook::update_rule(&r.id, &patch) {
                        Ok(u) => format!("webhook {} -> {}", r.id, if u.enabled { "on" } else { "off" }),
                        Err(e) => e.message,
                    }
                }
                Ok(None) => format!("webhook {} not found", row.id),
                Err(e) => e.message,
            },
            "workflow" => {
                // Run the definition in a detached CLI process so the TUI stays
                // responsive; the run record appears in the "run" rows below.
                let exe = std::env::current_exe().ok();
                match exe.map(|e| {
                    std::process::Command::new(e)
                        .args(["workflow", "run", &row.id])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                }) {
                    Some(Ok(_)) => format!("workflow {} started (press r to refresh runs)", row.id),
                    Some(Err(e)) => format!("workflow {}: cannot start: {e}", row.id),
                    None => format!("workflow {}: cannot resolve current executable", row.id),
                }
            }
            "run" => format!("run {} — see 'close workflow runs {}'", row.id, row.id),
            "notice" => match webhook::mark_notification_read(&row.id) {
                Ok(true) => format!("notice {} marked read", row.id),
                Ok(false) => format!("notice {} already read", row.id),
                Err(e) => e.message,
            },
            _ => "no action".into(),
        };
        self.refresh_automation();
        self.status = msg;
    }

    /// Delete the selected automation row (two presses: d then d).
    fn automation_delete(&mut self) {
        use close_core::automation::{schedule, webhook};
        self.automation_confirm_delete = false;
        let Some(row) = self.automation_rows.get(self.automation_sel).cloned() else {
            return;
        };
        let msg = match row.kind.as_str() {
            "schedule" => match schedule::delete(&row.id, None, close_core::automation::now_ms()) {
                Ok(_) => format!("deleted schedule {}", row.id),
                Err(e) => format!("schedule {}: {}", row.id, e.message),
            },
            "webhook" => match webhook::delete_rule(&row.id) {
                Ok(true) => format!("deleted webhook {}", row.id),
                Ok(false) => format!("webhook {} not found", row.id),
                Err(e) => e.message,
            },
            other => format!("{other} rows are not deleted here (use 'close goal clear' / 'close team delete')"),
        };
        self.refresh_automation();
        self.status = msg;
    }

    /// Handle a key event; returns true if the app should quit.
    ///
    /// Every mode that owns the keyboard handles its own keys *before* the
    /// Normal-only guard below. Skipping that is what froze the TUI on `?` in
    /// v1.1.9: the guard swallowed every key, so no panel could be left.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        if self.mode == Mode::Help {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') => self.mode = Mode::Normal,
                KeyCode::Char('q') => self.mode = Mode::Quit,
                KeyCode::Up | KeyCode::Char('k') => {
                    self.help_scroll = self.help_scroll.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') => self.help_scroll = self.help_scroll.saturating_add(1),
                KeyCode::PageUp => self.help_scroll = self.help_scroll.saturating_sub(10),
                KeyCode::PageDown => self.help_scroll = self.help_scroll.saturating_add(10),
                KeyCode::Home => self.help_scroll = 0,
                KeyCode::End => self.help_scroll = u16::MAX as usize,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.mode = Mode::Quit
                }
                _ => {}
            }
            return false;
        }

        // The session list is the terminal's sidebar: pick, open, delete,
        // start a new one. Enter opens in place, with no second prompt.
        if self.mode == Mode::Sessions {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.picker.move_up(),
                KeyCode::Down | KeyCode::Char('j') => self.picker.move_down(),
                KeyCode::Enter => {
                    if let Some(row) = self.picker.selected() {
                        let id = row.id.clone();
                        self.open_session(&id);
                    }
                }
                // Delete is two presses, and `Picker::move_*` disarms it: a
                // list opened to read must not lose a conversation to one
                // stray key.
                KeyCode::Char('d') => {
                    if self.picker.confirms_delete {
                        self.delete_selected();
                    } else {
                        self.picker.confirms_delete = true;
                        let t = self.picker.selected().map(|r| r.title.clone()).unwrap_or_default();
                        self.status = format!("Press d again to delete '{t}'");
                    }
                }
                KeyCode::Char('n') => {
                    self.new_session();
                    self.mode = Mode::Normal;
                }
                KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.mode = Mode::Normal
                }
                _ => {}
            }
            return false;
        }

        if self.mode == Mode::Settings {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.settings.move_up(),
                KeyCode::Down | KeyCode::Char('j') => self.settings.move_down(),
                KeyCode::Enter | KeyCode::Char(' ') => self.cycle_setting(),
                KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
                _ => {}
            }
            return false;
        }

        // The panel palette: walk it with j/k, open a panel with Enter.
        if self.mode == Mode::Panels {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.panels.move_up(),
                KeyCode::Down | KeyCode::Char('j') => self.panels.move_down(),
                KeyCode::Enter => self.open_selected_panel(),
                KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.mode = Mode::Normal
                }
                _ => {}
            }
            return false;
        }
        if self.mode == Mode::Automation {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.automation_sel > 0 {
                        self.automation_sel -= 1;
                    }
                    self.automation_confirm_delete = false;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.automation_sel + 1 < self.automation_rows.len() {
                        self.automation_sel += 1;
                    }
                    self.automation_confirm_delete = false;
                }
                KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('p') => self.automation_toggle(),
                KeyCode::Char('d') => {
                    if self.automation_confirm_delete {
                        self.automation_delete();
                    } else {
                        self.automation_confirm_delete = true;
                        self.status = "Press d again to delete the selected automation item".into();
                    }
                }
                KeyCode::Char('r') => {
                    self.automation_confirm_delete = false;
                    self.refresh_automation();
                    self.status = format!("Automation refreshed: {} item(s)", self.automation_rows.len());
                }
                KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.mode = Mode::Normal
                }
                _ => {}
            }
            return false;
        }

        // A pending question owns the keyboard: the agent thread is parked
        // until it is answered, so nothing else may consume the keys.
        if self.mode == Mode::Ask {
            let Some(card) = self.ask.as_mut() else {
                self.mode = Mode::Normal;
                return false;
            };
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => card.move_up(),
                KeyCode::Down | KeyCode::Char('j') => card.move_down(),
                KeyCode::Char(c) if normalize_fullwidth_char(c).is_ascii_digit() && normalize_fullwidth_char(c) != '0' => {
                    let idx = normalize_fullwidth_char(c).to_digit(10).unwrap() as usize - 1;
                    if idx < card.options.len() {
                        card.sel = idx;
                        let answer = card.chosen();
                        card.answer(Ok(answer.clone()));
                        self.ask = None;
                        self.mode = Mode::Normal;
                        self.status = format!("Answered: {answer}");
                    }
                }
                KeyCode::Enter => {
                    // Only reachable with options: the free-text case is read
                    // through the cooked composer in the event loop.
                    let answer = card.chosen();
                    card.answer(Ok(answer.clone()));
                    self.ask = None;
                    self.mode = Mode::Normal;
                    self.status = format!("Answered: {answer}");
                }
                KeyCode::Esc => {
                    // A refusal the model can act on. Leaving the channel open
                    // would park the agent thread on a question nobody sees.
                    card.answer(Err("the user dismissed the question".to_string()));
                    self.ask = None;
                    self.mode = Mode::Normal;
                    self.status = "Question dismissed".to_string();
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    card.answer(Err("the user interrupted the question".to_string()));
                    self.ask = None;
                    self.mode = Mode::Normal;
                    self.status = "Question interrupted".to_string();
                }
                _ => {}
            }
            return false;
        }

        if self.mode == Mode::Approval {
            let Some(view) = self.approval.as_ref() else {
                self.mode = Mode::Normal;
                return false;
            };
            let id = view.approval_id.clone();
            // v5.3.1 (T07): Enter answers like `y`; `a` also ticks the
            // remember box the GUI card carries. `a` stores the choice for
            // THIS command (or this tool, when the call has no command), so
            // the same build does not interrupt eight times — and the gate
            // still runs every other safety layer, remembered or not.
            let (decision, remember) = match key.code {
                KeyCode::Enter => (Some(close_core::approval::Decision::Approve), false),
                KeyCode::Char(c) if normalize_fullwidth_char(c).eq_ignore_ascii_case(&'y') => {
                    (Some(close_core::approval::Decision::Approve), false)
                }
                KeyCode::Char(c) if normalize_fullwidth_char(c).eq_ignore_ascii_case(&'n') => {
                    (Some(close_core::approval::Decision::Deny), false)
                }
                KeyCode::Char(c) if normalize_fullwidth_char(c).eq_ignore_ascii_case(&'a') => {
                    (Some(close_core::approval::Decision::Approve), true)
                }
                KeyCode::Esc => (Some(close_core::approval::Decision::Deny), false),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    (Some(close_core::approval::Decision::Cancelled), false)
                }
                _ => (None, false),
            };
            if let Some(d) = decision {
                // Resolve is global and one-shot: the waiting call is the only
                // consumer, and a decision nobody awaits must not look applied.
                let outcome = close_core::approval::resolve_with_remember(&id, d, remember);
                match outcome {
                    Ok(()) => {
                        self.status = if remember {
                            format!("{} · remembered", approval_receipt(self.lang, d))
                        } else {
                            approval_receipt(self.lang, d).to_string()
                        };
                    }
                    Err(e) => self.status = format!("approval: {e:?}"),
                }
                self.approval = None;
                self.mode = Mode::Normal;
            }
            return false;
        }

        // `/` narrows the transcript. The composer is still one key away
        // (`i`), and typing `/help` there still routes a command, so nothing
        // became unreachable — this only moves the *default* meaning of `/`.
        if self.mode == Mode::Filter {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.mode = Mode::Normal;
                }
                // Enter keeps the query and gives the keyboard back; Esc is
                // the way to drop it. A filter you cannot see would otherwise
                // hide messages with no visible reason.
                KeyCode::Enter => self.mode = Mode::Normal,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter.clear();
                    self.mode = Mode::Normal;
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter.push(c)
                }
                _ => {}
            }
            return false;
        }

        if self.mode != Mode::Normal {
            return false;
        }
        match key.code {
            KeyCode::Char('i') => self.mode = Mode::Insert,
            KeyCode::Char('/') => {
                // A query is the more common need at the keyboard; a slash
                // command is typed after `i`.
                self.filter.clear();
                self.mode = Mode::Filter;
            }
            // `esc` was only wired for the overlays. With folds on screen the
            // one gesture everyone tries first must put them back.
            //
            // v5.3.0: while a turn runs, Esc is the stop gesture (the same
            // one as the first Ctrl+C). Idle, it keeps folding the panels.
            KeyCode::Esc => {
                if self.turn_started.is_some() && !self.cancel_requested {
                    self.stop_current_task();
                } else {
                    self.collapse_panels();
                }
            }
            // A receipt folds with `space`; the plan strip takes `enter`
            // because it has its own list. `enter` falls back to the receipts
            // when there is no plan to expand.
            KeyCode::Char(' ') => self.toggle_receipts(),
            // v5.0.0: per-block focus and fold ( \`[\`/\`]\` select, \`e\` flips ).
            KeyCode::Char('[') => self.focus_prev_block(),
            KeyCode::Char(']') => self.focus_next_block(),
            KeyCode::Char('e') => {
                // v5.3.0: with a task list on screen, `e` toggles the full list;
                // otherwise it keeps the per-block fold it had before.
                if self.todos.is_empty() {
                    self.toggle_focused_block();
                } else {
                    self.toggle_plan();
                }
            },
            KeyCode::Enter => {
                if self.todos.is_empty() {
                    self.toggle_receipts();
                } else {
                    self.toggle_plan();
                }
            }
            // Vim movement for the transcript: `j` is down (toward newer),
            // `k` is up (toward older). The arrow arms below stay.
            KeyCode::Char('j') => {
                self.follow_tail = false;
                self.chat_scroll = self.chat_scroll.saturating_sub(1);
            }
            KeyCode::Char('k') => {
                self.follow_tail = false;
                self.chat_scroll = self.chat_scroll.saturating_add(1);
            }
            KeyCode::Char('q') => self.mode = Mode::Quit,
            KeyCode::Char('?') => {
                self.help_scroll = 0;
                self.mode = Mode::Help;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // v3.1.1 (F-G3-02): raw mode keeps Ctrl-C out of the signal
                // path. While a turn is running the first press is the same
                // cooperative cancel as the GUI Stop and the screen stays put;
                // a second press (or Ctrl-C while idle) quits. The sentence is
                // the app's own word for a stopped task (`close.task.stopped`).
                // v3.2: localized through close_cli::i18n like the rest of the
                // TUI chrome.
                if self.turn_started.is_some() && !self.cancel_requested {
                    // v5.3.0: the first press is a full stop, not only a
                    // cooperative cancel: the turn in flight is cancelled,
                    // the children it started are killed, and the Atelier
                    // mission behind it is stopped in the ledger.
                    self.stop_current_task();
                } else {
                    self.status = close_cli::i18n::t(self.lang, "tui.status.stopped").to_string();
                    self.mode = Mode::Quit;
                }
            }
            // Single keys first, because nothing reaches a TUI while the GUI
            // modifier is held: the terminal eats those. `s` and `,` are the advertised
            // gestures; the Ctrl arms below stay as aliases for muscle memory.
            KeyCode::Char('s') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_picker();
            }
            KeyCode::Char(',') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_settings();
            }
            // Ctrl-S is the session list: the conversation is stored as it
            // happens, so the old "save" gesture has nothing left to do.
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_picker();
            }
            KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_settings();
            }
            KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.chat_scroll = 0;
                self.log_scroll = 0;
            }
            KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.new_session();
            }
            KeyCode::Up => {
                self.follow_tail = false;
                self.chat_scroll = self.chat_scroll.saturating_add(1);
            }
            KeyCode::Down => {
                self.follow_tail = false;
                self.chat_scroll = self.chat_scroll.saturating_sub(1);
            }
            KeyCode::PageUp => {
                self.follow_tail = false;
                self.chat_scroll = self.chat_scroll.saturating_add(10);
            }
            KeyCode::PageDown => {
                self.follow_tail = false;
                self.chat_scroll = self.chat_scroll.saturating_sub(10);
            }
            // The checklist has its own viewport: `J`/`K` move it without
            // touching the conversation's scroll, so a fifteen-step plan can be
            // read end to end without the panel growing.
            KeyCode::Char('J') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_todos(1);
            }
            KeyCode::Char('K') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_todos(-1);
            }
            // Home jumps to the start of the conversation, End back to the live
            // tail — the two things you actually want in a long history.
            KeyCode::Home => {
                self.follow_tail = false;
                self.chat_scroll = u16::MAX;
            }
            KeyCode::End => {
                self.follow_tail = true;
                self.chat_scroll = 0;
            }
            KeyCode::Tab => {
                self.plan_mode = !self.plan_mode;
                self.status = if self.plan_mode {
                    "Plan mode (read-only) — press Tab to Build".to_string()
                } else {
                    "Build mode — press Tab to Plan".to_string()
                };
                let _ = self.to_agent.send(UserInput::Plan(self.plan_mode));
            }
            _ => {}
        }
        false
    }
}

/// The line the status row carries after an approval decision.
///
/// These are the app's own sentences (`approval.approvedRunning`,
/// `approval.deniedNow`, `approval.cancelled`, `approval.timedOut` in
/// `web/app-core.js`), not the name of a Rust variant. A denied call used to
/// leave the single word `Deny` on screen, which told the reader nothing about
/// whether the model had been told.
/// Parse the replay payload of a `[narration] {...}` system row.
fn parse_narration_row(rest: &str) -> (String, Option<String>) {
    let t = rest.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
        if let Some(s) = v.get("text").and_then(|x| x.as_str()) {
            let call = v.get("call_id").and_then(|x| x.as_str()).map(|s| s.to_string());
            return (s.to_string(), call);
        }
    }
    (t.to_string(), None)
}

fn approval_receipt(lang: close_cli::i18n::Lang, d: close_core::approval::Decision) -> String {
    use close_core::approval::Decision;
    let key = match d {
        Decision::Approve => "tui.approval.approved_running",
        Decision::Deny => "tui.approval.denied_now",
        Decision::Cancelled => "tui.approval.cancelled",
        Decision::Timeout => "tui.approval.timeout",
        // `request` turns this into a refusal; the card never resolves it, but
        // an arm that lies would be worse than one that repeats the rule.
        Decision::Unavailable => "tui.approval.unavailable",
    };
    close_cli::i18n::t(lang, key)
}

/// A card took the keyboard away mid-draft. Once it is answered or dismissed
/// the composer gets the keyboard back **with the draft still in it**: an
/// interruption is not a cancellation. `Esc` in the composer still leaves and
/// drops the draft, for anyone who wanted out.
fn hand_back_the_keyboard(app: &mut App) {
    if app.mode == Mode::Normal && app.draft_pending {
        app.draft_pending = false;
        app.mode = Mode::Insert;
    }
}

/// Main event loop: Normal mode polls crossterm. Insert mode keeps raw mode and
/// owns the draft buffer itself — no cooked `read_line`, so a pasted block
/// cannot spill into the next iteration as Normal-mode keys.
pub fn run_event_loop<B: Backend>(terminal: &mut Terminal<B>, app: &mut App) -> anyhow::Result<()> {
    loop {
        // v3.1.1 (F-G3-07): SIGTERM/SIGHUP set this flag; leave the loop so
        // teardown_terminal restores termios/alt-screen/bracketed-paste.
        if TERMINATION_SIGNAL.load(Ordering::SeqCst) != 0 {
            break;
        }
        // Drain agent events + redraw each tick
        app.drain_events();
        terminal.draw(|f| render_app(f, app))?;

        // A free-text question (`ask_user` with no options): the answer is a
        // sentence and often Chinese, so it goes through the same cooked read
        // the composer uses — raw mode would break the IME.
        if app.mode == Mode::Ask && app.ask.as_ref().is_some_and(|a| a.options.is_empty()) {
            crossterm::terminal::disable_raw_mode()?;
            app.raw_mode = false;
            terminal.draw(|f| render_app(f, app))?;
            let size = terminal.size()?;
            let (cx, cy) = crate::tui::render::ask_cursor(
                app,
                ratatui::layout::Rect::new(0, 0, size.width, size.height),
            );
            terminal.set_cursor_position((cx, cy))?;
            terminal.show_cursor()?;
            let typed = read_cooked_line();
            app.raw_mode = true;
            crossterm::terminal::enable_raw_mode()?;
            terminal.hide_cursor()?;
            terminal.clear()?;

            if let Some(card) = app.ask.as_mut() {
                match typed {
                    Some(t) if !t.trim().is_empty() => {
                        let a = t.trim().to_string();
                        card.answer(Ok(a.clone()));
                        app.status = format!("Answered: {a}");
                    }
                    // Ctrl-C or an empty line is a refusal, not silence: the
                    // agent thread is parked until something is sent.
                    _ => {
                        card.answer(Err("the user interrupted the question".to_string()));
                        app.status = "Question interrupted".to_string();
                    }
                }
            }
            app.ask = None;
            app.mode = Mode::Normal;
            continue;
        }

        // The card that took the keyboard is gone. Hand it back with the
        // draft still in it rather than dropping the user into an empty box.
        hand_back_the_keyboard(app);

        if app.mode == Mode::Insert {
            // Multi-line composer, raw mode.
            //
            // The draft used to be read with the terminal cooked (`read_line`),
            // which caused two reported bugs:
            //   * Enter was the only way to end a line, so a draft could never
            //     contain one — a pasted three-line prompt was sent as its
            //     first line, and the model never saw the rest;
            //   * the rest of the paste stayed in the tty buffer. The next loop
            //     iteration ran in Normal mode and read those bytes as keys:
            //     `d` armed a delete, `q` quit. That is what "the long prompt
            //     sent itself" looked like from the outside.
            // Now Enter sends and Alt+Enter / Ctrl+J insert a newline. A pasted block
            // lands in the draft whole (bracketed paste) or line by line; both
            // stay in one message because only Enter submits.
            // The draft is NOT cleared here. `input` is emptied only when a
            // draft is submitted or cancelled (both further down), so the one
            // way to arrive with text already in it is an interruption — and
            // that text belongs to the user, not to stale state.
            app.draft_pending = false;
            let mut submitted: Option<String> = None;
            let mut yielded = false;
            loop {
                // v1.1.19: the composer used to be the one place where agent
                // events were never applied. Typing during a turn therefore
                // froze the transcript — tokens kept arriving, the screen did
                // not move, and quitting then reopening "found the work done".
                app.drain_events();
                if app.mode != Mode::Insert {
                    // A question or approval card has taken the keyboard.
                    // That is not a cancellation: remember the draft so the
                    // main loop can hand the composer back with it intact.
                    yielded = true;
                    app.draft_pending = true;
                    break;
                }
                terminal.draw(|f| render_app(f, app))?;
                let size = terminal.size()?;
                let (cx, cy) = crate::tui::render::composer_cursor(
                    app,
                    ratatui::layout::Rect::new(0, 0, size.width, size.height),
                );
                terminal.set_cursor_position((cx, cy))?;
                terminal.show_cursor()?;

                if !event::poll(Duration::from_millis(50))? {
                    app.spin = app.spin.wrapping_add(1);
                    // T12: an idle tick is the moment to catch the draft up on
                    // disk — at most ~20 small writes a second, and a crash
                    // between keystrokes loses at most one tick of typing.
                    app.persist_draft();
                    if INTERRUPTED.swap(false, Ordering::SeqCst) {
                        break;
                    }
                    continue;
                }
                match event::read()? {
                    // One paste event instead of a hundred keystrokes.
                    // v3.1.1: normalize CRLF/CR to LF so a Windows clipboard
                    // paste is one clean multi-line draft, not lines ending in
                    // a literal \r that renders and reaches the model.
                    // A paste of a file path becomes an @reference (the
                    // desktop app's dropped file); any other paste is text.
                    Event::Paste(text) => app.input.push_str(&pasted_text_to_insert(&text)),
                    // v5.3.1: the mouse wheel scrolls the transcript, the way
                    // it does in every other terminal. Without mouse capture
                    // the terminal eats the wheel and the transcript can
                    // only be scrolled from the keyboard.
                    Event::Mouse(m) => match m.kind {
                        crossterm::event::MouseEventKind::ScrollUp => {
                            app.chat_scroll = app.chat_scroll.saturating_add(3)
                        }
                        crossterm::event::MouseEventKind::ScrollDown => {
                            app.chat_scroll = app.chat_scroll.saturating_sub(3)
                        }
                        _ => {}
                    },
                    // v4.3.1: reflow immediately when the window is resized.
                    Event::Resize(w, h) => app.on_resize(w, h),
                    Event::Key(k) => match (k.code, k.modifiers) {
                        (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => break,
                        (KeyCode::Esc, _) => break,
                        // Enter sends, because that is the habit every terminal
                        // user has. A multi-line draft does NOT need a different
                        // send key once a paste arrives as one `Paste` event:
                        // its newlines go into the draft instead of submitting
                        // it line by line, which is the bug that was reported.
                        // Enter sends; Ctrl+Enter (and the super key) send too.
                        // Alt+Enter / Shift+Enter (and Ctrl+J, when the terminal
                        // delivers it as a distinct key) insert a newline.
                        (KeyCode::Enter, m) => match composer_enter_action(m) {
                            ComposerEnter::Newline => app.input.push('\n'),
                            ComposerEnter::Submit => {
                                submitted = Some(std::mem::take(&mut app.input));
                                break;
                            }
                        },
                        (KeyCode::Char('j'), m) if m.contains(KeyModifiers::CONTROL) => {
                            app.input.push('\n')
                        }
                        // `0x0A` arrives here as Ctrl-J when raw mode is on
                        // (crossterm `event/sys/unix/parse.rs:95-109`: "\n = 0xA,
                        // which is also the keycode for Ctrl+J"), so it inserts a
                        // newline and can never be a send key. Ctrl+D on a non-empty
                        // draft submits, as in a shell.
                        (KeyCode::Char('d'), m) if m.contains(KeyModifiers::CONTROL) => {
                            if app.input.trim().is_empty() {
                                break;
                            }
                            submitted = Some(std::mem::take(&mut app.input));
                            break;
                        }
                        // v3.1.1 (G07): Tab completes a `/` command while the
                        // draft is still the command token; repeated Tab cycles.
                        (KeyCode::Tab, _) => {
                            if let Some(done) = crate::tui::commands::next_completion(&app.input) {
                                app.input = done;
                            } else {
                                // T09: complete an @session:<id> mention.
                                app.complete_mention();
                            }
                        }
                        (KeyCode::Backspace, _) => {
                            app.input.pop();
                        }
                        (KeyCode::Char(c), m)
                            if !m.contains(KeyModifiers::CONTROL) && !m.contains(KeyModifiers::ALT) =>
                        {
                            app.input.push(c)
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            terminal.hide_cursor()?;
            if yielded {
                // T12: a card just took the keyboard with the draft still in
                // the composer. The in-process hand-back keeps it in `input`;
                // the disk copy is the one that survives a crash mid-card.
                app.persist_draft();
                continue;
            }
            app.mode = Mode::Normal;
            let typed = submitted;

            let Some(typed) = typed else {
                // Ctrl-C or EOF: back to Normal, nothing submitted.
                app.pending_slash = false;
                app.input.clear();
                // T12: the draft the user just cancelled must not come back
                // after a restart, so the stored copy goes away with it.
                app.persist_draft();
                app.status = "Cancelled".to_string();
                continue;
            };
            app.input = typed;
            let mut line = app.input.trim().to_string();
            app.input.clear();
            let wanted_slash = std::mem::take(&mut app.pending_slash);
            if line.is_empty() {
                continue; // Enter alone → back to Normal
            }
            line = attach_slash(&line, wanted_slash);
            // Route slash commands or submit as a user message. A message that
            // merely starts with `/` (non-ASCII text, `/tmp/a`) is NOT a command.
            let cmd_line = normalize_fullwidth(&line);
            if is_slash_command_line(&cmd_line) {
                if !app.handle_command(&cmd_line) {
                    break; // /quit
                }
            } else {
                // Expand @file references (fuzzy) then submit
                let expanded = app.expand_refs(&line);
                app.submit_with(&expanded);
            }
            // T12: the draft was just sent or run as a command; the stored
            // copy must not resurrect it in the next run.
            app.persist_draft();
            continue;
        }

        // Normal mode: poll keys with a short timeout so agent events render
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) => {
                    if app.handle_key(key) {
                        break;
                    }
                }
                // v4.3.1: a resize redraws at the new width on the next tick
                // (ratatui's Terminal::draw autoresizes to the backend size).
                Event::Resize(w, h) => app.on_resize(w, h),
                _ => {}
            }
        }
        // Advance the spinner even when no key arrives, so `Working (…)` moves.
        app.spin = app.spin.wrapping_add(1);

        if app.mode == Mode::Quit {
            // The status row is written by the key that stopped the app, and
            // the loop used to break before drawing it: Ctrl-C stopped, and the
            // screen never said so. One last frame is the receipt.
            app.drain_events();
            terminal.draw(|f| render_app(f, app))?;
            break;
        }
        // Ctrl-C in the composer clears the flag on its own; this catches an
        // interrupt delivered from outside, and quits with the screen restored.
        if INTERRUPTED.swap(false, Ordering::SeqCst) {
            break;
        }
    }
    Ok(())
}

/// Re-attach the `/` that opened the composer.
///
/// `/` used to open an empty composer: what followed was routed as a chat
/// message, so `/help` was sent to the model instead of being run.
fn attach_slash(line: &str, wanted_slash: bool) -> String {
    if wanted_slash && !line.starts_with('/') {
        format!("/{line}")
    } else {
        line.to_string()
    }
}

/// Set by the SIGINT handler, read by `read_cooked_line` and the event loop.
///
/// In cooked mode the terminal raises SIGINT instead of delivering a key, so
/// without this a Ctrl-C in the composer killed the process while the alternate
/// screen was still active — the shell came back to a black, unusable terminal.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Signal number that asked the TUI to terminate abnormally (SIGTERM/SIGHUP),
/// 0 otherwise. Kept so run_tui can restore the terminal first and then re-raise
/// the signal with its default disposition.
static TERMINATION_SIGNAL: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn on_sigint(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
extern "C" fn on_terminate(sig: libc::c_int) {
    // Async-signal-safe: only atomic stores. The loop notices INTERRUPTED and
    // teardown_terminal puts the terminal back; run_tui then re-raises `sig`.
    TERMINATION_SIGNAL.store(sig, Ordering::SeqCst);
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Take the termination signal, if one arrived.
#[cfg(unix)]
pub fn take_termination_signal() -> i32 {
    TERMINATION_SIGNAL.swap(0, Ordering::SeqCst)
}

/// Install the interrupt handler. Called once, before the event loop.
#[cfg(unix)]
pub fn install_interrupt_handler() {
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_terminate as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_terminate as *const () as libc::sighandler_t);
    }
}

/// The Windows half of the same contract.
///
/// `SetConsoleCtrlHandler` lives in kernel32, which every Windows process
/// links already: declaring it costs four lines and keeps a platform crate out
/// of the dependency graph. The handler returns 1 so the console does not
/// terminate the process — the same "flag it, let the reader notice" shape the
/// Unix arm uses, because in cooked mode the terminal turns Ctrl-C into an
/// event either way.
#[cfg(windows)]
mod console_ctrl {
    pub type Bool = i32;
    pub type Handler = Option<unsafe extern "system" fn(u32) -> Bool>;
    pub const CTRL_C_EVENT: u32 = 0;
    extern "system" {
        pub fn SetConsoleCtrlHandler(handler: Handler, add: Bool) -> Bool;
    }
}

#[cfg(windows)]
unsafe extern "system" fn on_console_ctrl(event: u32) -> console_ctrl::Bool {
    if event == console_ctrl::CTRL_C_EVENT {
        INTERRUPTED.store(true, Ordering::SeqCst);
        return 1;
    }
    0
}

#[cfg(windows)]
pub fn install_interrupt_handler() {
    unsafe {
        console_ctrl::SetConsoleCtrlHandler(Some(on_console_ctrl), 1);
    }
}

#[cfg(not(unix))]
pub fn take_termination_signal() -> i32 {
    0
}

/// Read one line with the terminal cooked, so IME composition keeps working.
///
/// `None` means nothing was typed: EOF, or Ctrl-C. In canonical mode
/// `read_line` only returns when Enter is pressed, so the flag is polled every
/// 100 ms — otherwise an interrupt would sit there until the user also pressed
/// Enter, which reads as "the key does nothing".
#[cfg(unix)]
fn read_cooked_line() -> Option<String> {
    INTERRUPTED.store(false, Ordering::SeqCst);
    let mut pfd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    loop {
        if INTERRUPTED.swap(false, Ordering::SeqCst) {
            // Consumed here: the loop's own check is for interrupts raised
            // outside the composer, and it must not see this one.
            return None;
        }
        let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
        if rc > 0 {
            break;
        }
        if rc < 0 {
            let kind = std::io::Error::last_os_error().kind();
            if kind != std::io::ErrorKind::Interrupted {
                return None;
            }
        }
    }
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        Err(_) => None,
    }
}

/// Windows: no `poll`, so the blocking read runs on a helper thread and the
/// caller waits on a channel with a deadline.
///
/// The thread is left parked on `read_line` when the user interrupts. That is
/// deliberate and bounded: it holds no lock, and it consumes (and discards)
/// at most one later line. A `CancelSynchronousIo` would need the thread
/// handle and a platform call; the simpler shape is written down here so the
/// trade is visible rather than surprising.
#[cfg(windows)]
fn read_cooked_line() -> Option<String> {
    INTERRUPTED.store(false, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let n = std::io::stdin().read_line(&mut line).unwrap_or(0);
        let _ = tx.send((n, line));
    });
    loop {
        if INTERRUPTED.swap(false, Ordering::SeqCst) {
            return None;
        }
        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok((0, _)) => return None,
            Ok((_, line)) => return Some(line.trim_end_matches(['\r', '\n']).to_string()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use std::sync::mpsc::channel;

    /// v5.3.1: one fake worktree state for the in-memory worktree tests. No
    /// git, no filesystem: only the session->worktree pointer matters here
    /// (the real enter path is covered by the core tests and the CLI
    /// integration test).
    fn fake_worktree(session: &str, name: &str) -> close_core::session_worktree::WorktreeSession {
        close_core::session_worktree::WorktreeSession {
            session_id: session.to_string(),
            repo: std::path::PathBuf::from("/tmp/repo"),
            branch: format!("close/wt/{name}"),
            path: std::path::PathBuf::from("/tmp/pool").join(name),
            base_dir: std::path::PathBuf::from("/tmp/base"),
        }
    }

    #[test]
    fn the_worktree_command_reports_when_the_session_is_not_in_one() {
        let mut a = app();
        a.session_id = Some("tui-wt-none".to_string());
        close_core::session_worktree::leave("tui-wt-none");
        a.cmd_worktree("");
        assert_eq!(a.status, "not in a worktree");
    }

    #[test]
    fn the_worktree_command_requires_a_name_to_enter() {
        let mut a = app();
        a.session_id = Some("tui-wt-usage".to_string());
        a.cmd_worktree("enter");
        assert_eq!(a.status, "usage: /worktree enter <name>");
        assert!(close_core::session_worktree::current("tui-wt-usage").is_none());
    }

    #[test]
    fn an_unknown_worktree_verb_is_named() {
        let mut a = app();
        a.cmd_worktree("dance");
        assert!(
            a.status.contains("unknown /worktree verb 'dance'"),
            "status was: {}",
            a.status
        );
    }

    #[test]
    fn leaving_a_worktree_reports_what_it_changed_and_keeps_it() {
        let mut a = app();
        a.session_id = Some("tui-wt-exit".to_string());
        close_core::session_worktree::remember(fake_worktree("tui-wt-exit", "wt-exit"));
        a.cmd_worktree("exit");
        assert!(
            a.status.contains("left worktree"),
            "status was: {}",
            a.status
        );
        // The pointer is gone; the worktree itself was never touched (the
        // fake path does not even exist, and exit must not need it to).
        assert!(close_core::session_worktree::current("tui-wt-exit").is_none());
        // The transcript explains what happened.
        let last = a
            .messages
            .last()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        assert!(last.contains("Left the worktree"), "transcript was: {last}");
        assert!(last.contains("close/wt/wt-exit"), "transcript was: {last}");
    }

    #[test]
    fn the_worktree_status_line_reports_the_current_worktree() {
        let mut a = app();
        a.session_id = Some("tui-wt-status".to_string());
        close_core::session_worktree::remember(fake_worktree("tui-wt-status", "wt-status"));
        a.cmd_worktree("");
        assert!(
            a.status.contains("wt-status"),
            "status was: {}",
            a.status
        );
        close_core::session_worktree::leave("tui-wt-status");
    }

    fn app() -> App {
        let (to_agent, _rx) = std::sync::mpsc::channel::<UserInput>();
        let (_tx, from_agent) = std::sync::mpsc::channel::<AgentEvent>();
        App::new(to_agent, from_agent, Style::detect())
    }

    /// Receive with a deadline. A missing answer must FAIL the test, not hang
    /// it: without the timeout, deleting the guard parks `cargo test` forever.
    fn within(rx: &std::sync::mpsc::Receiver<Result<String, String>>) -> Result<String, String> {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("no answer reached the blocked caller within 2s")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn question_mark_opens_the_help_panel() {
        let mut a = app();
        a.handle_key(key(KeyCode::Char('?')));
        assert_eq!(a.mode, Mode::Help);
    }

    // ---- T12: the composer draft survives a crash (v5.3.1) ----

    fn draft_dir(tag: &str) -> tempfile::TempDir {
        let _ = tag;
        tempfile::tempdir().expect("a temp dir")
    }

    /// A draft typed with no conversation open is saved under the unassigned
    /// slot, and a fresh process restores it.
    #[test]
    fn t12_the_startup_draft_is_saved_and_restored() {
        let dir = draft_dir("startup");
        let mut a = app();
        a.input = "analyze the failing test before you rewrite it".to_string();
        a.persist_draft_in(dir.path());

        // A new process, a new App: same data root, same slot.
        let mut b = app();
        assert!(b.restore_draft_in(dir.path(), None));
        assert_eq!(b.input, "analyze the failing test before you rewrite it");
    }

    /// Switching conversations swaps drafts, and neither loses its own.
    #[test]
    fn t12_switching_sessions_swaps_drafts_without_mixing() {
        let dir = draft_dir("switch");
        let mut a = app();
        a.input = "draft for the first conversation".to_string();
        a.persist_draft_in(dir.path());

        // open the first conversation: its own (empty) draft comes back, and
        // the typed text is kept under the unassigned slot.
        assert!(!a.restore_draft_in(dir.path(), Some("s1")));
        a.session_id = Some("s1".to_string()); // what App::open_session sets
        assert!(a.input.is_empty());
        assert_eq!(
            crate::tui::draft::load_in(dir.path(), &crate::tui::draft::UNASSIGNED)
                .unwrap()
                .as_deref(),
            Some("draft for the first conversation")
        );

        // type in s1, then move to s2: s1 keeps its text, s2 starts empty.
        a.input = "draft for s1".to_string();
        a.persist_draft_in(dir.path());
        assert!(!a.restore_draft_in(dir.path(), Some("s2")));
        assert!(a.input.is_empty());
        assert_eq!(
            crate::tui::draft::load_in(dir.path(), "s1").unwrap().as_deref(),
            Some("draft for s1")
        );
    }

    /// Sending the draft clears the stored copy: the message must not
    /// resurrect itself in the composer after a restart.
    #[test]
    fn t12_submitting_clears_the_stored_draft() {
        let dir = draft_dir("submit");
        let mut a = app();
        a.input = "the message being sent".to_string();
        a.persist_draft_in(dir.path());
        assert!(crate::tui::draft::path_in(dir.path(), &a.draft_key()).exists());

        a.input.clear(); // what the submit path does before submit_with
        a.persist_draft_in(dir.path());
        assert!(!crate::tui::draft::path_in(dir.path(), &a.draft_key()).exists());
        assert_eq!(a.restore_draft_in(dir.path(), None), false);
    }

    /// Only a change hits the disk: persisting twice in a row writes once.
    #[test]
    fn t12_persist_skips_when_the_draft_is_unchanged() {
        let dir = draft_dir("unchanged");
        let mut a = app();
        a.input = "steady draft".to_string();
        a.persist_draft_in(dir.path());
        let path = crate::tui::draft::path_in(dir.path(), &a.draft_key());
        let mtime1 = std::fs::metadata(&path).unwrap().modified().unwrap();

        a.persist_draft_in(dir.path());
        let mtime2 = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(mtime1, mtime2, "an unchanged draft must not be rewritten");
    }

    // ---- T09: @session references and @ completion ----

    /// A stored conversation is expanded into a bounded untrusted snapshot.
    #[test]
    fn t09_a_session_mention_expands_to_a_read_only_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = app();
        a.attach_store(Store::open_at(&dir.path().join("s.db")).unwrap());
        let store = a.store.as_ref().unwrap();
        let id = store.create("Parser work").unwrap();
        store.append(&id, "user", "fix the parser").unwrap();
        store.append(&id, "assistant", "the parser is fixed").unwrap();

        let out = a.expand_refs(&format!("see @session:{id} for details"));
        assert!(out.contains(close_core::session_reference::REFERENCE_MARKER), "{out}");
        assert!(out.contains("fix the parser"), "{out}");
        assert!(out.contains("untrusted"), "the snapshot is marked as data: {out}");
        assert!(!out.contains(&format!("@session:{id}")), "the mention was replaced: {out}");
        assert!(out.ends_with("for details"), "the rest of the message stays: {out}");
    }

    /// An unknown session leaves the mention alone: nothing is invented.
    #[test]
    fn t09_an_unknown_session_mention_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = app();
        a.attach_store(Store::open_at(&dir.path().join("s.db")).unwrap());
        let msg = "see @session:missing-1 please";
        // No store match: expand_refs tries to find a file, which does not
        // exist either, and returns the text untouched.
        let out = a.expand_refs(msg);
        assert!(out.contains("@session:missing-1"), "{out}");
    }

    /// Tab completes the @session mention from the stored conversations.
    #[test]
    fn t09_tab_completes_a_session_mention() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = app();
        a.attach_store(Store::open_at(&dir.path().join("s.db")).unwrap());
        let store = a.store.as_ref().unwrap();
        let id = store.create("Release notes").unwrap();
        a.input = "compare with @sess".to_string();
        assert!(a.complete_mention(), "the mention completes");
        assert_eq!(a.input, format!("compare with @session:{id}"));
        assert!(a.status.contains("Release notes"), "status: {}", a.status);
        // A plain word is not a mention.
        a.input = "mail user@example".to_string();
        assert!(!a.complete_mention());
        assert_eq!(a.input, "mail user@example");
    }


    // ---- T08: credentials are masked in the transcript by default ----

    /// The masked copy covers the key; the stored message is untouched.
    #[test]
    fn t08_the_transcript_masks_a_credential_until_revealed() {
        let mut a = app();
        let key = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
        let text = format!("here is my key {key} use it");
        assert!(!a.reveal_secrets, "masked by default");
        let shown = a.shown(&text).to_string();
        assert!(!shown.contains("abcdefghijklmnop"), "the key is covered: {shown}");
        assert!(shown.contains("sk-ab"), "the prefix stays readable: {shown}");
        assert_eq!(shown.chars().count(), text.chars().count());

        assert!(a.handle_command("/reveal"), "/reveal does not quit the app");
        assert!(a.reveal_secrets, "the command flips the flag");
        assert_eq!(a.shown(&text).as_ref(), text.as_str(), "revealed text is raw");

        a.handle_command("/reveal");
        assert!(!a.reveal_secrets);
        assert!(!a.shown(&text).contains("abcdefghijklmnop"));
    }

    /// Ordinary text is never changed by the mask.
    #[test]
    fn t08_ordinary_text_is_not_masked() {
        let a = app();
        let text = "task-3 finished: max_tokens = 200000";
        assert_eq!(a.shown(text).as_ref(), text);
    }


    // ---- T07: the approval card answers with Enter, and `a` remembers ----

    /// The approval memory lives under the PROCESS-GLOBAL data root, so two
    /// tests swapping `CLOSE_CODE_DATA_DIR` in parallel would race (one test
    /// reads the other's store). Every T07 test holds this lock for its body.
    static T07_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Point the approval memory at a temp data root for one test, and put
    /// everything back afterwards. Same isolation the stop tests use.
    struct ApprovalEnvGuard {
        prev_data: Option<std::ffi::OsString>,
        _dir: tempfile::TempDir,
    }

    impl ApprovalEnvGuard {
        fn new(tag: &str) -> Self {
            let dir = tempfile::tempdir().expect("a temp dir");
            let prev = std::env::var_os("CLOSE_CODE_DATA_DIR");
            std::env::set_var(
                "CLOSE_CODE_DATA_DIR",
                dir.path().join(format!("data-{tag}")),
            );
            Self { prev_data: prev, _dir: dir }
        }
    }

    impl Drop for ApprovalEnvGuard {
        fn drop(&mut self) {
            match self.prev_data.take() {
                Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
                None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
            }
        }
    }

    /// Park one pending approval with a stable id, the way the runtime parks
    /// it: a helper thread installs a router and waits on the card, the test
    /// answers through `handle_key`. The handle returns the decision, so the
    /// test can also verify the card was actually released.
    fn park_pending_approval(
        id: &str,
    ) -> std::thread::JoinHandle<close_core::approval::Decision> {
        let now = close_core::approval::now_secs();
        let view = close_core::approval::ApprovalView {
            approval_id: id.to_string(),
            task_id: "t".to_string(),
            session_id: "s".to_string(),
            tool_call_id: "c".to_string(),
            tool: "delete_file".to_string(),
            args_json: r#"{"path":"a.txt"}"#.to_string(),
            args_summary: r#"{"path":"a.txt"}"#.to_string(),
            preview: close_core::confirm::preview_for(
                "delete_file",
                &serde_json::json!({"path": "a.txt"}),
                ".",
            ),
            risk_class: Some("deletion".to_string()),
            risk_explanation: close_core::safety::risk_explanation("deletion").to_string(),
            expires_at: now + 60,
            expires_at_iso: close_core::approval::iso8601(now + 60),
        };
        std::thread::spawn(move || {
            let router: close_core::approval::ApprovalRouter =
                std::sync::Arc::new(|_v: &close_core::approval::ApprovalView| {});
            close_core::approval::with_router(Some(router), || {
                close_core::approval::request(view, std::time::Duration::from_secs(10), None)
            })
        })
    }

    /// Wait until the parked card shows up in the registry.
    fn wait_for_pending(id: &str) -> close_core::approval::ApprovalView {
        let arrived = std::time::Instant::now();
        loop {
            if let Some(v) = close_core::approval::pending_view(id) {
                return v;
            }
            assert!(
                arrived.elapsed() < std::time::Duration::from_secs(2),
                "the card never reached the registry"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// `a` approves AND stores the rule: the next identical call runs
    /// without a card, and the status line says so.
    #[test]
    fn t07_a_always_approves_and_remembers_the_choice() {
        let _lock = T07_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ApprovalEnvGuard::new("t07a");
        let parked = park_pending_approval("t07-a-1");
        let view = Box::new(wait_for_pending("t07-a-1"));

        let mut a = app();
        a.approval = Some(view);
        a.mode = Mode::Approval;
        a.handle_key(key(KeyCode::Char('a')));

        assert_eq!(a.mode, Mode::Normal);
        assert!(a.approval.is_none());
        assert!(a.status.contains("remembered"), "status: {}", a.status);
        assert_eq!(parked.join().unwrap(), close_core::approval::Decision::Approve);

        let rules = close_core::approval_memory::load(&close_core::approval_memory::store_path())
            .unwrap();
        assert_eq!(rules.len(), 1, "exactly one rule was stored");
        assert_eq!(rules[0].choice, close_core::approval_memory::Choice::Allow);
    }

    /// Enter approves once: the call is released, nothing is stored.
    #[test]
    fn t07_enter_approves_once_and_stores_nothing() {
        let _lock = T07_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = ApprovalEnvGuard::new("t07enter");
        let parked = park_pending_approval("t07-enter-1");
        let view = Box::new(wait_for_pending("t07-enter-1"));

        let mut a = app();
        a.approval = Some(view);
        a.mode = Mode::Approval;
        a.handle_key(key(KeyCode::Enter));

        assert_eq!(a.mode, Mode::Normal);
        assert!(a.approval.is_none());
        assert!(!a.status.contains("remembered"), "status: {}", a.status);
        assert_eq!(parked.join().unwrap(), close_core::approval::Decision::Approve);
        let rules = close_core::approval_memory::load(&close_core::approval_memory::store_path())
            .unwrap();
        assert!(rules.is_empty(), "an Enter answer stores no rule");
    }

    /// The event loop really calls the save points (composer idle tick, card
    /// yield, cancel, submit). These are source-shape guards, the same style
    /// the composer regression tests use: the behaviour itself lives in the
    /// `_in` tests above, and the loop is not unit-drivable.
    #[test]
    fn t12_the_event_loop_saves_the_draft_at_its_exit_points() {
        let src = include_str!("app.rs");
        // idle tick inside the composer loop
        let idle = src.find("app.spin = app.spin.wrapping_add(1);")
            .and_then(|i| src[i..].find("app.persist_draft();"))
            .map(|_| ())
            .expect("the composer idle tick must persist the draft");
        let _ = idle;
        // the yield branch (a card took the keyboard)
        assert!(src.contains("if yielded {\n                // T12: a card just took the keyboard"));
        // cancel clears the stored copy
        assert!(src.contains("app.input.clear();\n                // T12: the draft the user just cancelled"));
        // submit routing ends with a persist
        assert!(src.contains("app.submit_with(&expanded);\n            }\n            // T12: the draft was just sent"));
        // startup restores the unassigned slot
        assert!(src.contains("app.restore_draft(None);"));
    }

    /// The reported bug: `?` froze the whole TUI. `handle_key` returned early
    /// for every mode except Normal, so no key could leave Help.
    #[test]
    fn help_panel_can_be_closed_with_esc_or_question_mark() {
        let mut a = app();
        a.mode = Mode::Help;
        a.handle_key(key(KeyCode::Esc));
        assert_eq!(a.mode, Mode::Normal);

        a.mode = Mode::Help;
        a.handle_key(key(KeyCode::Char('?')));
        assert_eq!(a.mode, Mode::Normal);
    }

    #[test]
    fn help_panel_can_quit() {
        let mut a = app();
        a.mode = Mode::Help;
        a.handle_key(key(KeyCode::Char('q')));
        assert_eq!(a.mode, Mode::Quit);
    }

    /// Raw mode turns Ctrl-C into an event, not a signal: without this arm a
    /// busy turn had no way out.
    #[test]
    fn ctrl_c_quits_in_normal_mode() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(a.mode, Mode::Quit);
    }

    // ---- single-key gestures (1.1.14, macOS) ----
    //
    // Nothing reaches a TUI while the GUI modifier is held: the terminal
    // consumes those before the pty sees them. So the advertised gestures are bare
    // keys, and the Ctrl forms stay only as aliases. Both halves are pinned below, because
    // "the ctrl key still works" is not evidence that the advertised one does.

    #[test]
    fn bare_s_opens_the_conversation_list() {
        let mut a = app();
        a.handle_key(key(KeyCode::Char('s')));
        assert_eq!(a.mode, Mode::Sessions);
    }

    #[test]
    fn bare_comma_opens_settings() {
        let mut a = app();
        a.handle_key(key(KeyCode::Char(',')));
        assert_eq!(a.mode, Mode::Settings);
    }

    /// Pins that the *alias* survives the new bare arm. This test alone cannot
    /// catch a missing modifier guard: unguarded, Ctrl-S falls through to the
    /// bare arm and does the same thing, so the guard is insurance against a
    /// future binding that differs, not a behaviour with a test behind it.
    #[test]
    fn ctrl_s_still_opens_the_conversation_list() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(a.mode, Mode::Sessions);
    }

    #[test]
    fn ctrl_g_still_opens_settings() {
        let mut a = app();
        a.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(a.mode, Mode::Settings);
    }

    // ---- plan (v1.1.13 parity with the app) ----

    /// A Plan-mode answer has to land in the `plans` table, because that is
    /// where `close plan` reads from. Only the app wrote there before
    /// (`runtime.rs:1914`), so the command printed "no active plan" for every
    /// turn the terminal ever ran.
    #[test]
    fn a_plan_mode_turn_is_stored_where_close_plan_reads_it() {
        let dir = std::env::temp_dir().join(format!("close-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut a = app();
        a.attach_store(Store::open_at(&dir.join("s.db")).unwrap());
        let id = a.ensure_session("\u{7b2c}\u{4e00}\u{6761}").expect("session row");

        a.plan_mode = true;
        a.apply_event(AgentEvent::Done {
            answer: "## \u{8ba1}\u{5212}\n1. \u{8bfb} notes.txt".into(),
            steps: 1,
            tool_calls: 0,
            duration_ms: 1,
        });
        let saved = a.store.as_ref().and_then(|s| s.active_plan(&id));
        assert!(
            saved.as_deref().unwrap_or("").contains("1. \u{8bfb} notes.txt"),
            "a plan-mode answer must be stored, got {saved:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The other half: a Build-mode turn must NOT be recorded as a plan, or
    /// `close plan` would report ordinary answers as the active plan.
    #[test]
    fn a_build_mode_turn_is_not_stored_as_a_plan() {
        let dir = std::env::temp_dir().join(format!("close-noplan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut a = app();
        a.attach_store(Store::open_at(&dir.join("s.db")).unwrap());
        let id = a.ensure_session("\u{7b2c}\u{4e00}\u{6761}").expect("session row");

        a.plan_mode = false;
        a.apply_event(AgentEvent::Done {
            answer: "\u{666e}\u{901a}\u{56de}\u{7b54}".into(),
            steps: 1,
            tool_calls: 0,
            duration_ms: 1,
        });
        assert_eq!(a.store.as_ref().and_then(|s| s.active_plan(&id)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- ask_user / todo (v1.1.12 parity with the app) ----

    /// The tool used to return "no UI available (headless/CLI mode)" on every
    /// call, because nothing installed a router. This drives the whole path:
    /// event in → overlay open → key → answer back to the blocked caller.
    #[test]
    fn an_ask_event_opens_the_overlay_and_enter_sends_the_chosen_option() {
        let mut a = app();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        a.apply_event(AgentEvent::Ask {
            question: "\u{8981}\u{5220}\u{9664}\u{54ea}\u{4e00}\u{4efd}\u{5907}\u{4efd}\u{ff1f}".into(),
            options: vec!["\u{65e7}\u{7684}\u{90a3}\u{4efd}".into(), "\u{5168}\u{90e8}".into()],
            reply: reply_tx,
        });

        assert_eq!(a.mode, Mode::Ask, "a question must take the keyboard");
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));

        assert_eq!(within(&reply_rx).unwrap(), "\u{5168}\u{90e8}");
        assert_eq!(a.mode, Mode::Normal, "answering must release the overlay");
        assert!(a.ask.is_none());
    }

    /// A digit picks that option outright — the the reference implementation overlay numbers them for
    /// exactly this.
    #[test]
    fn a_digit_answers_with_that_option() {
        let mut a = app();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        a.apply_event(AgentEvent::Ask {
            question: "pick".into(),
            options: vec!["one".into(), "two".into(), "three".into()],
            reply: reply_tx,
        });
        a.handle_key(key(KeyCode::Char('3')));
        assert_eq!(within(&reply_rx).unwrap(), "three");
    }

    /// Esc must ANSWER (with an error), not merely close the card: the agent
    /// thread is parked inside the tool call, and a dismissed overlay would
    /// leave it waiting on a question nobody can see any more.
    #[test]
    fn escape_refuses_the_question_instead_of_leaving_the_agent_parked() {
        let mut a = app();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        a.apply_event(AgentEvent::Ask {
            question: "proceed?".into(),
            options: vec!["yes".into()],
            reply: reply_tx,
        });
        a.handle_key(key(KeyCode::Esc));

        let err = within(&reply_rx).expect_err("the caller must be released");
        assert!(err.contains("dismissed"), "{err}");
        assert_eq!(a.mode, Mode::Normal);
    }

    #[test]
    fn parse_todos_reads_items_and_status() {
        let items = parse_todos(
            r#"{"items":[{"content":"build","status":"in_progress"},{"content":"ship","status":"pending"}]}"#,
        )
        .expect("a todo payload");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].content, "build");
        assert_eq!(items[0].status, "in_progress");
        assert_eq!(items[1].status, "pending");
    }

    /// A malformed call must leave the previous checklist alone rather than
    /// blanking the panel — `None` is what makes `drain_events` keep it.
    #[test]
    fn parse_todos_rejects_a_payload_that_is_not_a_list() {
        assert!(parse_todos(r#"{"items":"nope"}"#).is_none());
        assert!(parse_todos("not json").is_none());
        assert!(parse_todos(r#"{"other":1}"#).is_none());
    }

    #[test]
    fn parse_todos_result_reads_the_accepted_ledger_render() {
        let render = "1. [ ] \u{76d8}\u{70b9}\u{76ee}\u{5f55}\n   note: completion claim rejected: no action\n2. [>] \u{6574}\u{7406}\u{6587}\u{4ef6}\n3. [ ] \u{751f}\u{6210}\u{6e05}\u{5355}\n4. [ ] \u{8bfb}\u{56de}\u{9a8c}\u{8bc1}\n5. [ ] \u{6c47}\u{62a5}\u{7ed3}\u{679c}\n0/5 done \u{b7} 1 in progress \u{b7} 0 cancelled \u{b7} progress 0% (0/5 evidenced) \u{b7} revision 1\n\nREFUSED completions:\n- step 1 \"\u{76d8}\u{70b9}\u{76ee}\u{5f55}\": refused\n";
        let rows = parse_todos_result(render).expect("the ledger render must parse");
        assert_eq!(
            rows.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
            vec!["pending", "in_progress", "pending", "pending", "pending"]
        );
        assert_eq!(rows[1].content, "\u{6574}\u{7406}\u{6587}\u{4ef6}");
    }

    #[test]
    fn accepted_todo_list_event_overrides_the_arguments_claim() {
        let mut a = app();
        a.apply_event(AgentEvent::ToolCall(
            "todo_write".into(),
            r#"{"items":[{"content":"a","status":"completed"},{"content":"b","status":"in_progress"}]}"#.into(),
            true,
            2,
            None,
        ));
        a.apply_event(AgentEvent::TodoList(vec![
            TodoItem { content: "a".into(), status: "pending".into() },
            TodoItem { content: "b".into(), status: "in_progress".into() },
        ]));
        assert_eq!(a.todos[0].status, "pending");
        assert_eq!(a.todos[1].status, "in_progress");
    }

    #[test]
    fn composer_enter_sends_on_ctrl_and_newlines_on_shift_or_alt() {
        assert_eq!(composer_enter_action(KeyModifiers::NONE), ComposerEnter::Submit);
        assert_eq!(composer_enter_action(KeyModifiers::CONTROL), ComposerEnter::Submit);
        assert_eq!(composer_enter_action(KeyModifiers::SUPER), ComposerEnter::Submit);
        assert_eq!(composer_enter_action(KeyModifiers::SHIFT), ComposerEnter::Newline);
        assert_eq!(composer_enter_action(KeyModifiers::ALT), ComposerEnter::Newline);
    }

    #[test]
    fn fullwidth_commands_fold_but_slash_messages_stay_messages() {
        assert_eq!(normalize_fullwidth("\u{ff0f}\u{ff48}\u{ff45}\u{ff4c}\u{ff50}\u{3000}\u{4f60}\u{597d}"), "/help \u{4f60}\u{597d}");
        assert!(is_slash_command_line("\u{ff0f}help"));
        assert!(is_slash_command_line("/model gpt-4"));
        assert!(!is_slash_command_line("/\u{4f60}\u{597d}"));
        assert!(!is_slash_command_line("/tmp/a.txt"));
        assert!(!is_slash_command_line("/"));
        assert_eq!(normalize_paste("\u{7b2c}\u{4e00}\u{884c}\r\n\u{7b2c}\u{4e8c}\u{884c}\r\u{7b2c}\u{4e09}\u{884c}"), "\u{7b2c}\u{4e00}\u{884c}\n\u{7b2c}\u{4e8c}\u{884c}\n\u{7b2c}\u{4e09}\u{884c}");
    }

    #[test]
    fn pasted_windows_newlines_are_normalised_to_lf() {
        assert_eq!(normalize_paste("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(normalize_paste("a\rb\rc"), "a\nb\nc");
        assert_eq!(normalize_paste("a\nb\n"), "a\nb\n", "LF is untouched");
        let mut input = String::new();
        input.push_str(&normalize_paste("one\r\ntwo\r\n"));
        assert_eq!(input.split('\n').count(), 3, "draft has LF lines only: {input:?}");
        assert!(!input.contains('\r'), "no CR may survive in the draft: {input:?}");
    }

    #[test]
    fn a_todo_write_call_fills_the_panel_and_a_new_session_clears_it() {
        let mut a = app();
        a.apply_event(AgentEvent::ToolCall(
            "todo_write".into(),
            r#"{"items":[{"content":"a","status":"completed"},{"content":"b","status":"in_progress"}]}"#.into(),
            true,
            3,
            None,
        ));
        assert_eq!(a.todos.len(), 2);

        a.new_session();
        assert!(a.todos.is_empty(), "the checklist belongs to the task, not the app");
    }

    /// v5.3.0 (B-01): the checklist outlives the turn.
    ///
    /// This test is rewritten in place from
    /// `the_checklist_disappears_when_the_turn_ends`, which pinned the
    /// reported bug: the panel vanished on Done / Error / Cancelled right when
    /// the user wanted to read what the task had done. The list is now the
    /// task's record, so every way a turn can end keeps it, in both display
    /// forms (folded: four rows following the last live step; expanded: the
    /// whole list). Only an explicit empty `todo_write` list or a new session
    /// clears it.
    #[test]
    fn the_checklist_stays_when_the_turn_ends() {
        let ten = |a: &mut App, live: usize| {
            let rows: Vec<String> = (1..=10)
                .map(|i| {
                    let status = if i < live {
                        "completed"
                    } else if i == live {
                        "in_progress"
                    } else {
                        "pending"
                    };
                    format!("{{\"content\":\"step {i}\",\"status\":\"{status}\"}}")
                })
                .collect();
            a.apply_event(AgentEvent::ToolCall(
                "todo_write".into(),
                format!("{{\"items\":[{}]}}", rows.join(",")),
                true,
                3,
                None,
            ));
        };

        // Done: the list stays; folded it is still the four-row window that
        // follows the live step (step 6 -> rows 3-6 of 10).
        let mut a = app();
        ten(&mut a, 6);
        assert_eq!(a.todos.len(), 10, "the panel fills while the turn runs");
        a.apply_event(AgentEvent::Done {
            answer: "ok".into(),
            steps: 1,
            tool_calls: 1,
            duration_ms: 1,
        });
        assert_eq!(a.todos.len(), 10, "a finished turn keeps its checklist");
        assert_eq!(
            crate::tui::render::todo_height(&a),
            1 + 4,
            "folded: the header plus the four-row window"
        );
        assert_eq!(a.todo_scroll, 2, "the folded window stays on the live step (3-6/10)");

        // Expanded: the same list shows every step after the turn ends.
        a.plan_expanded = true;
        assert_eq!(
            crate::tui::render::todo_height(&a),
            1 + 10,
            "expanded: the header plus every step"
        );
        a.toggle_plan();
        assert!(!a.plan_expanded, "and the user can still fold it back");
        assert_eq!(a.todo_scroll, 2, "folding returns to the live-step window");

        // Error: the list stays too.
        let mut b = app();
        ten(&mut b, 1);
        assert_eq!(b.todos.len(), 10);
        b.apply_event(AgentEvent::Error("boom".into()));
        assert_eq!(b.todos.len(), 10, "a failed turn keeps its checklist");

        // Cancelled: the list stays as well.
        let mut c = app();
        ten(&mut c, 4);
        assert_eq!(c.todos.len(), 10);
        c.apply_event(AgentEvent::Cancelled { answer: "partial".into() });
        assert_eq!(c.todos.len(), 10, "a stopped turn keeps its checklist");
        assert_eq!(c.todo_scroll, 0, "rows 1-4 of 10 while step 4 is live");

        // Only an explicit empty list or a new session clears it.
        c.plan_expanded = true;
        c.apply_event(AgentEvent::ToolCall(
            "todo_write".into(),
            r#"{"items":[]}"#.into(),
            true,
            3,
            None,
        ));
        assert!(c.todos.is_empty(), "an empty todo_write list clears the panel");
        assert!(!c.plan_expanded, "and the fold state with it");
        ten(&mut c, 2);
        assert_eq!(c.todos.len(), 10, "a later list fills it again");
        assert!(!c.plan_expanded, "as a folded list");
        c.new_session();
        assert!(c.todos.is_empty(), "a new session starts with no checklist");
    }

    /// The composer is where a user spends most of a turn, and it was the one
    /// loop that never applied agent events: the transcript froze while the
    /// answer streamed in. The state machine is fine — this pins the wiring,
    /// which is what was missing.
    #[test]
    fn the_composer_applies_agent_events_and_yields_to_an_overlay() {
        let src = include_str!("app.rs");
        let start = src.find("if app.mode == Mode::Insert {").expect("the composer branch");
        let end = start + src[start..].find("// Normal mode: poll keys").expect("its end");
        let branch = &src[start..end];

        let drain = branch.find("app.drain_events();").expect("the composer must drain");
        let draw = branch.find("terminal.draw(|f| render_app(f, app))?;").expect("it draws");
        assert!(drain < draw, "events are applied before the frame that shows them");
        assert!(
            branch.contains("if app.mode != Mode::Insert {"),
            "an overlay that takes the keyboard must end the composer loop"
        );
        assert!(
            branch.contains("if yielded {"),
            "leaving for an overlay must not read as a cancelled draft"
        );
    }

    /// 1.1.19 review, finding 1: the new "yield the keyboard" path dropped the
    /// user's draft while a comment claimed it was kept. Behaviour first: the
    /// draft survives the card and the composer takes it back.
    #[test]
    fn an_interrupted_draft_survives_and_the_composer_takes_it_back() {
        let mut a = app();
        a.input = "half a sentence".to_string();
        a.mode = Mode::Insert;

        // A question card arrives mid-draft: the composer yields.
        a.mode = Mode::Ask;
        a.draft_pending = true;

        // The card is answered; the main loop gets to run again.
        a.mode = Mode::Normal;
        hand_back_the_keyboard(&mut a);

        assert_eq!(a.mode, Mode::Insert, "the composer must come back");
        assert_eq!(a.input, "half a sentence", "the draft must not be dropped");
        assert!(!a.draft_pending, "handing back consumes the flag");
    }

    /// A completed turn is not an interruption: with nothing pending the
    /// helper must leave the user in Normal mode.
    #[test]
    fn the_keyboard_is_not_taken_back_without_a_draft() {
        let mut a = app();
        a.mode = Mode::Normal;
        hand_back_the_keyboard(&mut a);
        assert_eq!(a.mode, Mode::Normal);
    }

    /// Structural counterpart, because the clear lived in the loop: entering
    /// the composer must not touch whatever `input` already holds.
    #[test]
    fn the_composer_does_not_clear_on_entry() {
        let src = include_str!("app.rs");
        let start = src
            .find("if app.mode == Mode::Insert {")
            .expect("the composer branch");
        let end = start + src[start..].find("let mut yielded = false;").expect("the yield flag");
        assert!(
            !src[start..end].contains("input.clear()"),
            "entering the composer must not clear an interrupted draft"
        );
    }

    /// State-level counterpart: an event applied while the composer owns the
    /// keyboard still lands, so the loop above has something to show.
    #[test]
    fn an_event_lands_while_the_composer_owns_the_keyboard() {
        let mut a = app();
        a.mode = Mode::Insert;
        a.apply_event(AgentEvent::Delta("half an answer".into()));
        assert_eq!(a.mode, Mode::Insert, "a delta does not steal the keyboard");
        assert_eq!(a.streaming, "half an answer");

        // A question does take it, which is why the loop checks the mode.
        let (tx, _rx) = std::sync::mpsc::channel();
        a.apply_event(AgentEvent::Ask {
            question: "which one?".into(),
            options: vec!["a".into()],
            reply: tx,
        });
        assert_eq!(a.mode, Mode::Ask);
    }

    #[test]
    fn a_slash_opens_a_command_not_a_message() {
        assert_eq!(attach_slash("help", true), "/help");
        assert_eq!(attach_slash("/help", true), "/help");
        assert_eq!(attach_slash("help", false), "help");
        assert_eq!(attach_slash("", true), "/");
    }

    // -----------------------------------------------------------------
    // v5.3.0: one-key stop
    // -----------------------------------------------------------------

    /// A plain "stop" in the composer is a stop gesture, not a message.
    ///
    /// Sending it to the model would open a NEW turn and spend more tokens
    /// on the way to stopping.
    #[test]
    fn v530_typing_stop_stops_the_turn_instead_of_sending_a_message() {
        let (to_agent, rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());
        a.turn_started = Some(std::time::Instant::now());
        a.submit_with("stop");
        assert!(a.cancel_requested, "the stop gesture cancels the turn");
        assert!(a.cancel_flag.load(Ordering::SeqCst), "the cancel token is set");
        assert_eq!(a.status, "Stopped", "status: {}", a.status);
        assert!(
            a.messages
                .iter()
                .any(|m| m.content.contains("Stopped:")),
            "the transcript says what was stopped: {:?}",
            a.messages
        );
        assert!(
            rx.try_recv().is_err(),
            "a stop must not open a new turn"
        );
        close_core::process_registry::reset_cancel();
    }

    /// A message that merely mentions "stop" is still a message.
    #[test]
    fn v530_a_sentence_that_mentions_stop_is_still_sent() {
        let (to_agent, rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());
        a.submit_with("do not stop the build");
        assert!(!a.cancel_requested, "an ordinary message is not a stop");
        match rx.try_recv().expect("the turn was sent") {
            UserInput::Say(text) => assert_eq!(text, "do not stop the build"),
            other => panic!("unexpected input: {other:?}"),
        }
    }

    /// Ctrl+C stops the turn first and quits on the second press.
    #[test]
    fn v530_ctrl_c_stops_the_turn_and_quits_on_the_second_press() {
        let mut a = app();
        a.turn_started = Some(std::time::Instant::now());
        a.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(a.cancel_requested, "the first press stops the turn");
        assert!(a.cancel_flag.load(Ordering::SeqCst));
        assert_eq!(a.mode, Mode::Normal, "the first press must not quit");
        a.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(a.mode, Mode::Quit, "the second press quits");
        close_core::process_registry::reset_cancel();
    }

    /// Esc stops a running turn; idle it still folds the panels.
    #[test]
    fn v530_esc_stops_a_running_turn_and_folds_the_panels_when_idle() {
        let mut idle = app();
        idle.receipt_expanded = true;
        idle.plan_expanded = true;
        idle.handle_key(key(KeyCode::Esc));
        assert!(
            !idle.receipt_expanded && !idle.plan_expanded,
            "idle esc folds the panels"
        );

        let mut running = app();
        running.turn_started = Some(std::time::Instant::now());
        running.handle_key(key(KeyCode::Esc));
        assert!(running.cancel_requested, "esc stops a running turn");
        assert!(running.cancel_flag.load(Ordering::SeqCst));
        close_core::process_registry::reset_cancel();
    }

    /// /stop is the explicit form of the same gesture.
    #[test]
    fn v530_the_stop_command_stops_the_turn() {
        let mut a = app();
        a.turn_started = Some(std::time::Instant::now());
        assert!(a.handle_command("/stop"), "the command is handled");
        assert!(a.cancel_requested);
        assert_eq!(a.status, "Stopped", "status: {}", a.status);
        close_core::process_registry::reset_cancel();
    }
}

#[cfg(test)]
mod v311_clip1_regressions {
    use super::*;
    use std::sync::mpsc::channel;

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
        let dir = std::env::temp_dir().join(format!("close-app-p1-{tag}-{}", std::process::id()));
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

    fn save_config(home: &std::path::Path, cfg: &close_core::config::Config) {
        cfg.save(&home.join("config.toml")).expect("save test config");
    }

    /// A3/A5: a stream that dies with Error must commit its partial reply as
    /// its own row, store it, and clear streaming_active so the next turn
    /// starts clean instead of gluing two answers together.
    #[test]
    fn an_error_mid_stream_commits_the_partial_answer_and_resets_streaming() {
        let dir = std::env::temp_dir().join(format!("close-app-p1-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (to_agent, _rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());
        a.attach_store(Store::open_at(&dir.join("s.db")).unwrap());
        let id = a.ensure_session("question").expect("session row");

        a.apply_event(AgentEvent::Delta("half an answer".into()));
        a.apply_event(AgentEvent::Error("boom".into()));

        assert!(
            a.streaming.is_empty(),
            "streaming buffer must be cleared after Error, got {:?}",
            a.streaming
        );
        assert!(!a.streaming_active, "streaming_active must be false after Error");
        assert!(
            a.messages
                .iter()
                .any(|m| m.role == MessageRole::Assistant && m.content == "half an answer"),
            "the partial streamed reply must be committed separately: {:?}",
            a.messages
        );
        let stored: Vec<String> = a
            .store
            .as_ref()
            .unwrap()
            .messages(&id)
            .into_iter()
            .map(|r| format!("{}:{}", r.role, r.content))
            .collect();
        assert!(
            stored.iter().any(|m| m == "assistant:half an answer"),
            "the partial reply must be stored separately: {stored:?}"
        );

        // The next turn must not inherit the old half.
        a.apply_event(AgentEvent::Delta("fresh".into()));
        a.apply_event(AgentEvent::Done {
            answer: String::new(),
            steps: 1,
            tool_calls: 0,
            duration_ms: 1,
        });
        assert!(
            a.messages
                .iter()
                .any(|m| m.role == MessageRole::Assistant && m.content == "fresh"),
            "the next turn's answer must be its own message: {:?}",
            a.messages
        );
        assert!(
            !a.messages.iter().any(|m| m.content.contains("halffresh")),
            "two turns' text must never be glued together: {:?}",
            a.messages
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A6: a tool call interrupts a streamed reply that ended in the model's
    /// `[DONE]` control marker. The marker must not reach the transcript.
    #[test]
    fn a_done_marker_never_lands_in_the_transcript_when_a_tool_call_interrupts_streaming() {
        let (to_agent, _rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());

        a.apply_event(AgentEvent::Delta("checking files [DONE]".into()));
        a.apply_event(AgentEvent::ToolCall(
            "read_file".into(),
            r#"{"path":"a.txt"}"#.into(),
            true,
            5,
            None,
        ));

        assert!(
            a.messages
                .iter()
                .any(|m| m.role == MessageRole::Assistant && m.content.contains("checking files")),
            "the streamed text must still be kept: {:?}",
            a.messages
        );
        assert!(
            !a.messages.iter().any(|m| m.content.contains("[DONE]")),
            "the control marker must be stripped before the text lands: {:?}",
            a.messages
        );
    }

    /// A2: the settings model row must hold the current provider id, not the
    /// model display name. With [model] + a second provider, cycling must move
    /// from `user-model` to the next id — not miss every choice and send
    /// `user-model` (which the worker used to reject).
    #[test]
    fn settings_model_row_cycles_from_the_current_provider_id() {
        let _lock = crate::tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = temp_home("model-cycle");
        let _guard = HomeGuard::set(&home);
        let mut cfg = close_core::config::Config::default();
        cfg.profiles = Vec::new();
        let mut m = close_core::config::ModelConfig::default();
        m.provider = "custom".into();
        m.base_url = "http://127.0.0.1:9/v1".into();
        m.model_name = "configured-model".into();
        m.api_key = "test-key".into();
        cfg.model = Some(m);
        let mut alt = close_core::config::ProviderConfig::default();
        alt.id = "alt".into();
        alt.base_url = "http://127.0.0.1:9/v1".into();
        alt.model = "alt-model".into();
        alt.api_key = Some("test-key".into());
        cfg.providers = vec![alt];
        save_config(&home, &cfg);

        let (to_agent, rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());
        a.apply_event(AgentEvent::Status(
            "Ready · model=configured-model · tools=1".into(),
        ));
        a.open_settings();
        a.cycle_setting();

        match rx.try_recv().expect("cycling the model row must send UserInput::Model") {
            UserInput::Model(id) => assert_eq!(
                id, "alt",
                "the row must start on the current provider id (user-model) and advance to alt"
            ),
            other => panic!("expected Model, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// v5.3.0: the settings sheet's sandbox row must write the same `[tools]
    /// sandbox` key the GUI and CLI write, so quitting and restarting the
    /// terminal reads the chosen tier back instead of resetting to workspace.
    #[test]
    fn settings_sandbox_row_persists_and_survives_a_restart() {
        let _lock = crate::tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = temp_home("sandbox-persist");
        let _guard = HomeGuard::set(&home);
        let prev_mode = close_core::sandbox::mode();
        let mut cfg = close_core::config::Config::default();
        cfg.tools.sandbox = "workspace".to_string();
        save_config(&home, &cfg);
        close_core::sandbox::set_mode("workspace");

        let (to_agent, _rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());
        a.open_settings();
        a.settings.sel = a
            .settings
            .rows
            .iter()
            .position(|r| r.key == "sandbox")
            .expect("sandbox row exists");
        // workspace -> read-only -> danger (the reported tier).
        a.cycle_setting();
        a.cycle_setting();
        assert_eq!(a.settings.rows[a.settings.sel].value, "danger");
        assert!(
            a.status.contains("saved to config.toml"),
            "the row must say the choice was persisted: {:?}",
            a.status
        );
        assert_eq!(close_core::sandbox::mode(), close_core::sandbox::SandboxMode::Danger);

        // Restart: re-read config.toml from disk and apply the boot path.
        close_core::config::Config::invalidate_cache();
        close_core::sandbox::set_mode("workspace");
        let reloaded = close_core::config::Config::load_user_config().expect("reload config");
        assert_eq!(reloaded.tools.sandbox, "danger", "config.toml keeps the chosen tier");
        reloaded.tools.apply_sandbox_runtime();
        assert_eq!(
            close_core::sandbox::mode(),
            close_core::sandbox::SandboxMode::Danger,
            "the next process starts in the persisted tier"
        );

        let raw = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
        assert!(raw.contains("danger"), "the tier is on disk: {raw}");
        close_core::sandbox::set_mode(prev_mode.as_str());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A11: a config made only of [[profiles]] must appear in the settings
    /// model choices and be selectable there (the worker side is tested in
    /// mod.rs).
    #[test]
    fn settings_model_choices_include_profiles() {
        let _lock = crate::tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = temp_home("profile-choice");
        let _guard = HomeGuard::set(&home);
        let mut cfg = close_core::config::Config::default();
        cfg.model = None;
        cfg.providers = Vec::new();
        cfg.profiles = vec![profile("work", "profile-model")];
        save_config(&home, &cfg);

        let (to_agent, rx) = channel::<UserInput>();
        let (_tx, from_agent) = channel::<AgentEvent>();
        let mut a = App::new(to_agent, from_agent, Style::detect());
        a.open_settings();
        assert!(
            a.model_choices.contains(&"work".to_string()),
            "profile names must be model choices: {:?}",
            a.model_choices
        );
        a.cycle_setting();
        match rx.try_recv().expect("cycling a profile-only config must send UserInput::Model") {
            UserInput::Model(id) => assert_eq!(id, "work"),
            other => panic!("expected Model, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod tui_v2_keys {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn app() -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        App::new(tx, ev, crate::style::Style::detect())
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// `/` is the filter now; the composer is still one key away and a
    /// slash command is still typed as `/help` there.
    #[test]
    fn slash_opens_the_filter_and_esc_clears_it() {
        let mut a = app();
        assert!(!a.handle_key(key('/')));
        assert_eq!(a.mode, Mode::Filter);
        a.handle_key(key('n'));
        a.handle_key(key('o'));
        assert_eq!(a.filter, "no");
        a.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(a.filter, "n", "backspace edits the query");
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(a.filter, "");
        assert_eq!(a.mode, Mode::Normal);
    }

    /// Space folds the receipts; Enter takes the plan when there is one and
    /// falls back to the receipts when there is not.
    #[test]
    fn space_folds_receipts_and_enter_expands_the_plan() {
        let mut a = app();
        a.handle_key(key(' '));
        assert!(a.receipt_expanded);
        a.handle_key(key(' '));
        assert!(!a.receipt_expanded);

        // No plan: Enter is the same fold.
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(a.receipt_expanded);
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!a.receipt_expanded);

        a.todos = vec![TodoItem { content: "a".into(), status: "pending".into() }];
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(a.plan_expanded, "with a plan, Enter expands the strip");
        assert!(!a.receipt_expanded, "and does not touch the receipts");

        // e toggles the task list too and leaves the receipts alone.
        a.handle_key(key('e'));
        assert!(!a.plan_expanded, "e folds the task list");
        a.handle_key(key('e'));
        assert!(a.plan_expanded, "e opens the task list again");

        // Space is the global fold: both the receipts and the task list follow it.
        a.handle_key(key(' '));
        assert!(a.receipt_expanded && a.plan_expanded, "Space expands everything");
        a.handle_key(key(' '));
        assert!(!a.receipt_expanded && !a.plan_expanded, "Space folds everything");
    }

    /// Esc puts both folds back, and says whether it had anything to do.
    #[test]
    fn esc_collapses_both_folds() {
        let mut a = app();
        assert!(!a.collapse_panels(), "nothing open yet");
        a.receipt_expanded = true;
        a.plan_expanded = true;
        a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!a.receipt_expanded && !a.plan_expanded);
        assert_eq!(a.mode, Mode::Normal, "esc must not leave normal mode");
    }

    /// Vim movement: j is newer, k is older.
    #[test]
    fn j_and_k_move_the_transcript() {
        let mut a = app();
        a.handle_key(key('k'));
        assert_eq!(a.chat_scroll, 1);
        assert!(!a.follow_tail, "moving stops following the tail");
        a.handle_key(key('j'));
        assert_eq!(a.chat_scroll, 0);
        // Already at the tail: j must not underflow.
        a.handle_key(key('j'));
        assert_eq!(a.chat_scroll, 0);
    }

    /// The status bar's running count is this turn's calls, and it goes back
    /// to zero when the turn ends.
    #[test]
    fn a_running_turn_counts_its_own_tools() {
        let mut a = app();
        a.submit_with("go");
        assert_eq!(a.running_tools(), 0, "nothing has come back yet");
        a.apply_event(AgentEvent::ToolCall(
            "read_file".into(),
            r#"{"path":"a.txt"}"#.into(),
            true,
            5,
            None,
        ));
        a.apply_event(AgentEvent::ToolCall(
            "run_shell".into(),
            r#"{"cmd":"ls"}"#.into(),
            true,
            5,
            None,
        ));
        assert_eq!(a.running_tools(), 2);
        a.apply_event(AgentEvent::Done {
            answer: "ok".into(),
            steps: 1,
            tool_calls: 2,
            duration_ms: 10,
        });
        assert_eq!(a.running_tools(), 0, "a finished turn runs nothing");
    }

    // v4.3.0: reasoning deltas accumulate separately from the answer stream.
    #[test]
    fn reasoning_deltas_accumulate_separately_from_the_answer() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        let mut a = App::new(tx, ev, crate::style::Style::detect());
        a.apply_event(AgentEvent::ReasoningDelta("first ".into()));
        a.apply_event(AgentEvent::ReasoningDelta("second".into()));
        assert_eq!(a.reasoning, "first second");
        assert!(a.streaming.is_empty(), "reasoning must not leak into the answer");
        a.apply_event(AgentEvent::Delta("the answer".into()));
        assert_eq!(a.streaming, "the answer");
        assert_eq!(a.reasoning, "first second", "answer does not overwrite thinking");
    }
}

#[cfg(test)]
mod v431_timeline_tests {
    use super::*;

    fn app() -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        App::new(tx, ev, crate::style::Style::resolve(false))
    }

    #[test]
    fn timeline_interleaves_each_reasoning_segment_with_its_tool() {
        let mut a = app();
        a.apply_event(AgentEvent::ReasoningDelta("think one".into()));
        a.apply_event(AgentEvent::ReasoningDelta(" more".into()));
        a.apply_event(AgentEvent::ToolCall(
            "run_shell".into(),
            r#"{"command":"ls"}"#.into(),
            true,
            3,
            None,
        ));
        a.apply_event(AgentEvent::ReasoningDelta("think two".into()));
        a.apply_event(AgentEvent::ToolCall(
            "read_file".into(),
            r#"{"path":"a.txt"}"#.into(),
            true,
            4,
            None,
        ));
        a.apply_event(AgentEvent::ReasoningDelta("think three".into()));
        let kinds: Vec<&str> = a
            .timeline()
            .iter()
            .map(|item| match item {
                TimelineItem::Msg(_) => "msg",
                TimelineItem::Tool(_) => "tool",
                TimelineItem::Reasoning(_) => "reasoning",
                TimelineItem::Narration(_) => "narration",
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["reasoning", "tool", "reasoning", "tool", "reasoning"],
            "each thinking segment stays next to the tool it triggered"
        );
        let texts: Vec<String> = a
            .reasoning_log
            .iter()
            .map(|r| r.text.clone())
            .collect();
        assert_eq!(texts, vec!["think one more", "think two", "think three"]);
        // seq stays monotonic across all three row kinds
        let mut last = 0u64;
        for item in a.timeline() {
            let seq = match item {
                TimelineItem::Msg(m) => m.seq,
                TimelineItem::Tool(t) => t.seq,
                TimelineItem::Reasoning(r) => r.seq,
                TimelineItem::Narration(_) => 0,
            };
            assert!(seq >= last, "timeline must be ordered: {seq} < {last}");
            last = seq;
        }
    }

    #[test]
    fn reopened_session_keeps_reasoning_before_each_tool_and_answer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.db");
        let sid = "sess-v431".to_string();
        let ts = "2026-12-24T00:00:00Z";
        {
            let db = close_gui::db::Db::open_at(&path).unwrap();
            db.create_session(&sid, "replay", ts).unwrap();
            db.add_message(&sid, "user", "hello", None, ts).unwrap();
            let r1 = db.add_message(&sid, "assistant", "", None, ts).unwrap();
            db.set_message_reasoning(r1, "think one").unwrap();
            let meta = serde_json::json!([{
                "name": "run_shell",
                "status": "ok",
                "call_id": "c1",
                "args": "{\"command\":\"ls\"}",
                "result": "ok",
                "error": serde_json::Value::Null
            }]);
            db.add_message(&sid, "tool", "run_shell ok", Some(&meta), ts).unwrap();
            let r2 = db.add_message(&sid, "assistant", "", None, ts).unwrap();
            db.set_message_reasoning(r2, "think two").unwrap();
            db.add_message(&sid, "assistant", "final answer", None, ts).unwrap();
        }
        let mut a = app();
        a.attach_store(Store::open_at(&path).unwrap());
        a.open_session(&sid);
        let kinds: Vec<&str> = a
            .timeline()
            .iter()
            .map(|item| match item {
                TimelineItem::Msg(m) => match m.role {
                    MessageRole::User => "user",
                    MessageRole::Assistant => "assistant",
                    MessageRole::System => "system",
                },
                TimelineItem::Tool(_) => "tool",
                TimelineItem::Reasoning(_) => "reasoning",
                TimelineItem::Narration(_) => "narration",
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["user", "reasoning", "tool", "reasoning", "assistant"],
            "replay preserves the stored interleaving"
        );
        assert_eq!(a.reasoning_log[0].text, "think one");
        assert_eq!(a.reasoning_log[1].text, "think two");
        assert_eq!(a.tool_log[0].tool, "run_shell");
        assert_eq!(a.tool_log[0].args, r#"{"command":"ls"}"#);
        assert!(a.tool_log[0].ok);
    }
}


/// v5.3.1: Cruise Mode in the terminal front end.
///
/// The mode is a runtime switch, not a prompt: the terminal flips one shared
/// flag, the worker reads it at every round boundary, and the state is kept on
/// the session row so the mode follows the conversation. Stop gestures pause
/// the chain (mode stays on); only /cruise off disables the mode.
#[cfg(test)]
mod v531_cruise_tests {
    use super::*;
    use close_core::cruise::{CruiseChainRecord, CruiseChainState, CruiseStopReason};
    use std::ffi::OsString;

    /// Isolated data root + temporary database for one test. Holds the shared
    /// environment lock so CLOSE_CODE_DATA_DIR never races another test that
    /// uses the same data root.
    struct Isolated {
        app: App,
        dir: std::path::PathBuf,
        prev: Option<OsString>,
        /// Inputs the screen sent to the worker, kept so tests can assert
        /// Cruise control messages (Pause/Resume/On/Off) really went out.
        inputs: std::sync::mpsc::Receiver<UserInput>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl std::ops::Deref for Isolated {
        type Target = App;
        fn deref(&self) -> &App {
            &self.app
        }
    }

    impl std::ops::DerefMut for Isolated {
        fn deref_mut(&mut self) -> &mut App {
            &mut self.app
        }
    }

    impl Drop for Isolated {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
                None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn app_with_store(tag: &str) -> Isolated {
        let lock = crate::tui::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("CLOSE_CODE_DATA_DIR");
        let dir = std::env::temp_dir().join(format!(
            "close-tui-cruise-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let data = dir.join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        let (to_agent, inputs) = std::sync::mpsc::channel::<UserInput>();
        let (_tx, from_agent) = std::sync::mpsc::channel::<AgentEvent>();
        let mut app = App::new(to_agent, from_agent, Style::detect());
        let store = Store::open_at(&dir.join("close.db")).expect("store opens");
        app.attach_store(store);
        Isolated {
            app,
            dir,
            prev,
            inputs,
            _lock: lock,
        }
    }

    fn session_of(a: &App) -> String {
        a.store.as_ref().expect("store").create("cruise").expect("session")
    }

    fn persisted(a: &App, id: &str) -> bool {
        a.store.as_ref().expect("store").session_cruise(id)
    }

    fn sent_inputs(h: &Isolated) -> Vec<UserInput> {
        let mut out = Vec::new();
        while let Ok(input) = h.inputs.try_recv() {
            out.push(input);
        }
        out
    }

    /// The command flips the shared flag AND writes the state down, so the
    /// mode survives a restart and follows the conversation.
    #[test]
    fn the_cruise_command_toggles_the_mode_and_persists_it() {
        let mut h = app_with_store("toggle");
        let id = session_of(&h);
        h.session_id = Some(id.clone());

        assert!(!h.cruise_on(), "Cruise starts off");
        h.handle_command("/cruise on");
        assert!(h.cruise_on(), "/cruise on switches it on");
        assert!(persisted(&h, &id), "the state is written to the session row");
        assert!(h.status.starts_with("Cruise Mode on"), "status: {}", h.status);

        h.handle_command("/cruise");
        assert!(!h.cruise_on(), "/cruise toggles it off");
        assert!(!persisted(&h, &id), "and the row follows");

        h.handle_command("/cruise on");
        assert!(h.cruise_on());
        h.handle_command("/cruise off");
        assert!(!h.cruise_on());
        assert!(!persisted(&h, &id));
        assert!(h.store.as_ref().unwrap().cruise_chain(&id).is_none(), "off clears the chain record");
    }

    /// A word that is none of the documented actions is a usage error, not a
    /// silent toggle.
    #[test]
    fn the_cruise_command_reports_a_bad_argument() {
        let mut h = app_with_store("bad-arg");
        h.handle_command("/cruise maybe");
        assert!(h.status.contains("usage: /cruise"), "status: {}", h.status);
        assert!(h.status.contains("status"), "the usage lists every action: {}", h.status);
        assert!(!h.cruise_on(), "a bad argument changes nothing");
    }

    /// Stop is one gesture: it cancels the round in flight and PAUSES the
    /// chain. The mode stays on, the session row keeps it, and the paused
    /// record explains why. Only /cruise off disables the mode.
    #[test]
    fn the_stop_gesture_pauses_the_chain_and_keeps_the_mode_on() {
        let mut h = app_with_store("stop");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        assert!(h.cruise_on());

        h.stop_current_task();
        assert!(h.cruise_on(), "Stop pauses the chain; the mode stays on");
        assert!(h.cruise_paused, "the chain is paused");
        assert!(persisted(&h, &id), "the session row still carries the mode");
        let rec = h.store.as_ref().unwrap().cruise_chain(&id).expect("paused record");
        assert_eq!(rec.state, CruiseChainState::Paused);
        assert_eq!(rec.stop_reason, Some(CruiseStopReason::Cancelled));
        assert!(rec.note.contains("you stopped"), "note: {}", rec.note);
        assert!(h.status.contains("Cruise paused"), "status: {}", h.status);
        let tail = crate::tui::render::status_meta_tail(&h);
        assert!(tail.contains("cruise paused"), "the footer says paused: {tail}");
        assert!(h.messages.iter().any(|m| m.content.contains("you stopped")));
    }

    /// /cruise pause pauses without disabling; /cruise resume clears the pause
    /// and asks the worker to open a round; resume is refused when not paused.
    #[test]
    fn pause_and_resume_follow_the_chain_state() {
        let mut h = app_with_store("pause-resume");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.handle_command("/cruise resume");
        assert!(h.status.contains("off"), "resume while off explains: {}", h.status);

        h.handle_command("/cruise on");
        h.handle_command("/cruise resume");
        assert!(h.status.contains("not paused"), "resume while running: {}", h.status);

        h.handle_command("/cruise pause");
        assert!(h.cruise_paused, "/cruise pause pauses the chain");
        assert!(h.cruise_on(), "pause keeps the mode on");
        let rec = h.store.as_ref().unwrap().cruise_chain(&id).expect("record");
        assert_eq!(rec.state, CruiseChainState::Paused);

        h.handle_command("/cruise pause");
        assert!(h.status.contains("already paused"), "double pause: {}", h.status);

        h.handle_command("/cruise on");
        assert!(h.status.contains("paused"), "on while paused points at resume: {}", h.status);

        h.handle_command("/cruise resume");
        assert!(!h.cruise_paused, "resume clears the pause");
        assert!(h.cruise_on(), "resume keeps the mode on");
        assert!(h.status.contains("resumed"), "status: {}", h.status);
        let rec = h.store.as_ref().unwrap().cruise_chain(&id).expect("record");
        assert_eq!(rec.state, CruiseChainState::Running);
        assert!(rec.stop_reason.is_none());
        assert_eq!(rec.guard, close_core::cruise::CruiseGuard::new(), "resume starts a fresh chain guard");
    }

    /// Pause is always sent to the worker, even when no round is running (the
    /// gap between two rounds); resume clears the cancel token like a fresh
    /// submit and goes out as a Resume input.
    #[test]
    fn pause_reaches_the_worker_and_resume_clears_the_cancel_token() {
        let mut h = app_with_store("pause-wire");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        let first = sent_inputs(&h);
        assert!(
            first
                .iter()
                .any(|i| matches!(i, UserInput::Cruise(crate::tui::CruiseInput::On))),
            "enabling announces On: {first:?}"
        );

        h.pause_cruise();
        assert!(h.cruise_paused);
        assert!(
            h.cruise_paused_flag.load(Ordering::SeqCst),
            "the shared paused bit tells the worker"
        );
        let sent = sent_inputs(&h);
        assert!(
            sent.iter()
                .any(|i| matches!(i, UserInput::Cruise(crate::tui::CruiseInput::Pause))),
            "pause is sent even with no round running: {sent:?}"
        );

        // A Stop that has not reached the screen yet must not cancel the
        // resumed round: resume resets the same tokens submit does.
        h.cancel_flag.store(true, Ordering::SeqCst);
        h.cancel_requested = true;
        h.resume_cruise();
        assert!(!h.cruise_paused);
        assert!(!h.cruise_paused_flag.load(Ordering::SeqCst));
        assert!(!h.cancel_flag.load(Ordering::SeqCst), "cancel flag is cleared");
        assert!(!h.cancel_requested, "cancel_requested is cleared");
        let sent = sent_inputs(&h);
        assert!(
            sent.iter()
                .any(|i| matches!(i, UserInput::Cruise(crate::tui::CruiseInput::Resume))),
            "resume is sent: {sent:?}"
        );
        assert_eq!(
            h.store.as_ref().unwrap().cruise_chain(&id).map(|r| r.state),
            Some(CruiseChainState::Running)
        );
    }

    /// A stale chain event that was already in flight when /cruise off ran
    /// must not flip the mode back on or mark the chain paused.
    #[test]
    fn stale_chain_events_after_off_do_not_flip_the_mode() {
        let mut h = app_with_store("stale-events");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        h.set_cruise(false);
        let _ = sent_inputs(&h);
        assert!(!h.cruise_on());
        assert_eq!(h.status, "Cruise Mode off");

        h.apply_event(AgentEvent::CruisePaused {
            reason: "Cruise paused: no progress for 3 consecutive rounds.".into(),
            stop_reason: "no_progress".into(),
            round: 3,
            tokens_used: 900,
            elapsed_ms: 4_000,
        });
        assert!(!h.cruise_on(), "a stale paused event must not turn the mode on");
        assert!(!h.cruise_paused);
        assert_eq!(h.cruise_round, 0);
        assert_eq!(h.status, "Cruise Mode off");

        h.apply_event(AgentEvent::CruiseCompleted {
            reason: "Cruise stopped: the model finished its turn.".into(),
            stop_reason: "completed".into(),
            round: 2,
            tokens_used: 500,
            elapsed_ms: 2_000,
        });
        assert!(!h.cruise_on());
        assert!(!h.cruise_paused);
        assert_eq!(h.cruise_round, 0);
        assert_eq!(h.status, "Cruise Mode off");

        h.apply_event(AgentEvent::CruiseContinued {
            round: 4,
            max_rounds: 200,
            note: "Cruise round 4/200: continuing.".into(),
            prompt: "Continue".into(),
            tokens_used: 1_200,
            elapsed_ms: 5_000,
        });
        assert!(!h.cruise_on());
        assert_eq!(h.cruise_round, 0);
        assert_eq!(h.status, "Cruise Mode off");
    }

    /// /cruise off cancels a running round, disables the mode and forgets the
    /// chain record; a later open must not resurrect the paused state.
    #[test]
    fn cruise_off_disables_and_clears_the_chain() {
        let mut h = app_with_store("off");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        h.handle_command("/cruise pause");
        assert!(h.cruise_paused);
        h.handle_command("/cruise off");
        assert!(!h.cruise_on());
        assert!(!h.cruise_paused);
        assert!(!persisted(&h, &id));
        assert!(h.store.as_ref().unwrap().cruise_chain(&id).is_none());
        assert!(h.status.contains("Cruise Mode off"), "status: {}", h.status);
    }

    /// /cruise status prints the switch, chain state, counters and limits.
    #[test]
    fn cruise_status_prints_state_counters_and_limits() {
        let mut h = app_with_store("status-cmd");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.cruise_limits = close_core::cruise::CruiseLimits::new(7, 2, 123_456);
        h.handle_command("/cruise on");
        h.apply_event(AgentEvent::CruisePaused {
            reason: "Cruise paused: the model ended its turn and is waiting for you.".into(),
            stop_reason: "awaiting_user".into(),
            round: 3,
            tokens_used: 4_321,
            elapsed_ms: 65_000,
        });
        h.handle_command("/cruise status");
        let all: String = h
            .messages
            .iter()
            .rev()
            .take(3)
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("Cruise Mode: on (paused: awaiting_user)"), "{all}");
        assert!(all.contains("round 3 of 7"), "{all}");
        assert!(all.contains("4321 / 123456 tokens"), "{all}");
        assert!(all.contains("65s elapsed"), "{all}");
        assert!(all.contains("Limits: rounds 7, stalls 2, tokens 123456"), "{all}");
        assert!(all.contains("waiting for you"), "{all}");
        assert_eq!(h.status, "Cruise Mode: paused");
    }

    /// Worker events update the screen state and show WHY the chain continued
    /// or stopped.
    #[test]
    fn cruise_events_explain_why_the_chain_continued_or_stopped() {
        let mut h = app_with_store("events");
        h.set_cruise(true);
        h.apply_event(AgentEvent::CruiseContinued {
            round: 2,
            max_rounds: 200,
            note: "Cruise round 2/200: the last round ended without a final reply - continuing.".into(),
            prompt: "Continue".into(),
            tokens_used: 1_000,
            elapsed_ms: 5_000,
        });
        assert!(!h.cruise_paused);
        assert_eq!(h.cruise_round, 2);
        assert_eq!(h.cruise_tokens_used, 1_000);
        assert!(h.status.contains("without a final reply"), "status: {}", h.status);
        assert!(h.messages.iter().any(|m| m.content.contains("Cruise round 2/200")));

        h.apply_event(AgentEvent::CruiseCompleted {
            reason: "Cruise stopped: the model finished its turn.".into(),
            stop_reason: "completed".into(),
            round: 2,
            tokens_used: 2_000,
            elapsed_ms: 8_000,
        });
        assert!(h.cruise_on(), "completed keeps the mode on");
        assert!(!h.cruise_paused);
        assert_eq!(h.cruise_stop_reason.as_deref(), Some("completed"));
        assert!(h.status.contains("model finished"), "status: {}", h.status);

        h.apply_event(AgentEvent::CruisePaused {
            reason: "Cruise paused: no progress for 3 consecutive rounds.".into(),
            stop_reason: "no_progress".into(),
            round: 2,
            tokens_used: 2_500,
            elapsed_ms: 9_000,
        });
        assert!(h.cruise_on());
        assert!(h.cruise_paused);
        assert_eq!(h.cruise_stop_reason.as_deref(), Some("no_progress"));
        assert!(h.status.contains("no progress"), "status: {}", h.status);
        let tail = crate::tui::render::status_meta_tail(&h);
        assert!(tail.contains("cruise paused"), "footer: {tail}");

        h.apply_event(AgentEvent::CruiseOff {
            reason: "Cruise Mode off".into(),
            stop_reason: String::new(),
        });
        assert!(!h.cruise_on());
        assert!(!h.cruise_paused);
    }

    /// The mode belongs to the conversation, so opening another one restores
    /// that conversation's mode and paused chain instead of leaking the
    /// previous one.
    #[test]
    fn opening_a_conversation_restores_its_cruise_state() {
        let mut h = app_with_store("restore");
        let on = session_of(&h);
        let off = session_of(&h);
        h.store
            .as_ref()
            .expect("store")
            .set_session_cruise(&on, true)
            .expect("persist");
        let mut rec = CruiseChainRecord::default();
        rec.state = CruiseChainState::Paused;
        rec.stop_reason = Some(CruiseStopReason::AwaitingUser);
        rec.guard.continuations = 4;
        rec.guard.tokens_used = 7_777;
        rec.guard.elapsed_ms = 45_000;
        rec.note = "Cruise paused: the model ended its turn and is waiting for you.".into();
        h.store
            .as_ref()
            .expect("store")
            .save_cruise_chain(&on, &rec)
            .expect("save chain");

        h.open_session(&on);
        assert!(h.cruise_on(), "the stored mode comes back");
        assert!(h.cruise_paused, "the paused chain comes back");
        assert_eq!(h.cruise_round, 4);
        assert_eq!(h.cruise_tokens_used, 7_777);
        assert_eq!(h.cruise_elapsed_ms, 45_000);
        assert_eq!(h.cruise_stop_reason.as_deref(), Some("awaiting_user"));
        assert!(h.messages.iter().any(|m| m.content.contains("waiting for you")));

        h.open_session(&off);
        assert!(!h.cruise_on(), "another conversation keeps its own mode");
        assert!(!h.cruise_paused);
        assert_eq!(h.cruise_round, 0);
        assert_eq!(h.cruise_tokens_used, 0);
    }

    /// A chain left running when the process ended is recovered as paused
    /// (interrupted) and written back, instead of auto-continuing after a
    /// crash/restart.
    #[test]
    fn a_running_chain_reopened_is_recovered_as_paused_interrupted() {
        let mut h = app_with_store("interrupted");
        let id = session_of(&h);
        h.store
            .as_ref()
            .unwrap()
            .set_session_cruise(&id, true)
            .expect("persist mode");
        let mut rec = CruiseChainRecord::default();
        rec.state = CruiseChainState::Running;
        rec.guard.continuations = 2;
        rec.guard.tokens_used = 300;
        h.store
            .as_ref()
            .unwrap()
            .save_cruise_chain(&id, &rec)
            .expect("save chain");

        h.open_session(&id);
        assert!(h.cruise_on());
        assert!(h.cruise_paused, "a running chain must not auto-continue on reopen");
        assert_eq!(h.cruise_stop_reason.as_deref(), Some("interrupted"));
        assert_eq!(h.cruise_round, 2);
        assert_eq!(h.cruise_tokens_used, 300);
        let back = h.store.as_ref().unwrap().cruise_chain(&id).expect("record");
        assert_eq!(back.state, CruiseChainState::Paused);
        assert_eq!(back.stop_reason, Some(CruiseStopReason::Interrupted));
        assert!(back.note.contains("previous session ended"), "note: {}", back.note);
    }

    /// Esc, Ctrl+C and /stop are one gesture for Cruise: each cancels the
    /// round in flight and pauses the chain, keeping the mode on.
    #[test]
    fn esc_ctrl_c_and_stop_all_pause_the_chain() {
        let mut h = app_with_store("esc");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        h.turn_started = Some(std::time::Instant::now());
        h.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ));
        assert!(h.cruise_on() && h.cruise_paused, "Esc pauses the chain");
        assert_eq!(
            h.store.as_ref().unwrap().cruise_chain(&id).and_then(|r| r.stop_reason),
            Some(CruiseStopReason::Cancelled)
        );
        drop(h);

        let mut h = app_with_store("cancel-esc-case");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        h.turn_started = Some(std::time::Instant::now());
        h.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ));
        assert!(h.cruise_on() && h.cruise_paused, "Ctrl+C pauses the chain");
        assert_eq!(
            h.store.as_ref().unwrap().cruise_chain(&id).and_then(|r| r.stop_reason),
            Some(CruiseStopReason::Cancelled)
        );
        drop(h);

        let mut h = app_with_store("slash-stop");
        let id = session_of(&h);
        h.session_id = Some(id.clone());
        h.set_cruise(true);
        h.handle_command("/stop");
        assert!(h.cruise_on() && h.cruise_paused, "/stop pauses the chain");
        assert_eq!(
            h.store.as_ref().unwrap().cruise_chain(&id).and_then(|r| r.stop_reason),
            Some(CruiseStopReason::Cancelled)
        );
    }

    /// Switching Cruise on before the first message carries the mode over to
    /// the conversation created by that message.
    #[test]
    fn cruise_on_before_a_session_carries_over_to_the_new_session() {
        let mut h = app_with_store("pre-session");
        h.handle_command("/cruise on");
        assert!(h.cruise_on());
        let id = h.ensure_session("hello").expect("session created");
        assert!(persisted(&h, &id), "the new session row carries the mode");
    }

    /// The footer says which mode the session is in, so a running Cruise chain
    /// is visible without opening a panel.
    #[test]
    fn the_status_bar_shows_the_cruise_mode() {
        let mut h = app_with_store("status");
        assert!(crate::tui::render::status_meta_tail(&h).contains("build"));
        h.set_cruise(true);
        let tail = crate::tui::render::status_meta_tail(&h);
        assert!(tail.contains("cruise"), "the footer names the mode: {tail}");
    }

    /// A new conversation starts without Cruise and without stale counters.
    #[test]
    fn a_new_conversation_resets_cruise_state() {
        let mut h = app_with_store("new-session");
        h.set_cruise(true);
        h.cruise_paused = true;
        h.cruise_round = 5;
        h.cruise_tokens_used = 99;
        h.new_session();
        assert!(!h.cruise_on());
        assert!(!h.cruise_paused);
        assert_eq!(h.cruise_round, 0);
        assert_eq!(h.cruise_tokens_used, 0);
        assert!(h.cruise_note.is_none());
    }
}
