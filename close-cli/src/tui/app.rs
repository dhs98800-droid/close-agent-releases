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
/// detection: `／` -> `/`, `ｈｅｌｐ` -> `help`, `１` -> `1`, and the
/// ideographic space to a normal space. Arguments are only folded by this
/// helper where ASCII syntax matters (commands), never in a free-text message.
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
    /// v3.1.2: automation panel rows + selection + two-press delete confirmation.
    pub automation_rows: Vec<crate::tui::panels::AutomationRow>,
    pub automation_sel: usize,
    pub automation_confirm_delete: bool,
}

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

    /// v5.3.0: one stop gesture.
    ///
    /// Cancels the turn in flight, kills the children it started and stops
    /// the Atelier mission behind it. The status bar keeps its word for a
    /// stopped task; the detail goes into the transcript, where a line of
    /// prose fits.
    pub fn stop_current_task(&mut self) {
        let session = self.session_id.clone().unwrap_or_default();
        let report = crate::tui::stop::stop_all(
            &session,
            Some(&self.cancel_flag),
            "stopped from the terminal",
        );
        self.cancel_requested = true;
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
    pub fn expand_refs(&mut self, msg: &str) -> String {
        let (expanded, count) = crate::tui::refs::expand_refs(msg, ".", 4000);
        if count > 0 {
            self.status = format!("Injected {count} file reference(s)");
        } else if msg.contains('@') {
            self.status = "No file matched the @ reference — use a filename/path fragment".to_string();
        }
        expanded
    }

    // ---- sessions (the app's database, shared with the sidebar) ----

    /// Attach the session database. `run_tui` calls this once; tests call it
    /// with a temporary file so they never touch the live database.
    pub fn attach_store(&mut self, store: Store) {
        self.store = Some(store);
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
        let Some(store) = self.store.as_ref() else {
            self.status = "Session store unavailable".to_string();
            return;
        };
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
        self.rebuild_activity_blocks();
        let _ = self.to_agent.send(UserInput::Session(id.to_string()));
        let _ = self.to_agent.send(UserInput::Resume(Resume { turns, summaries }));
        self.follow_tail = true;
        self.chat_scroll = 0;
        self.mode = Mode::Normal;
        self.status = format!("Opened '{}' · {} message(s)", self.session_title, rows.len());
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
        let _ = self.to_agent.send(UserInput::Session(String::new()));
        let _ = self.to_agent.send(UserInput::Resume(Resume::default()));
        self.follow_tail = true;
        self.chat_scroll = 0;
        self.status = "New conversation".to_string();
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
        // `／help` reaches the same command as `/help`.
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
            "config" => {
                let cfg = close_core::config::Config::load_user_config()
                    .unwrap_or_else(|_| close_core::config::Config::default());
                let pairs = crate::parity::settings_pairs(&cfg);
                let lines = crate::tui::gui_panels::config_lines(&pairs, self.output_width());
                self.push_system(crate::tui::gui_panels::block(&lines));
                self.status = format!(
                    "Settings: {} keys · close settings set <key> <value> writes config.toml",
                    pairs.len()
                );
            }
            "panels" => {
                let lines = crate::tui::gui_panels::panels_lines();
                self.push_system(crate::tui::gui_panels::block(&lines));
                self.status = "Panels: where each desktop panel lives here".to_string();
            }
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
            let decision = match key.code {
                KeyCode::Char(c) if normalize_fullwidth_char(c).eq_ignore_ascii_case(&'y') => {
                    Some(close_core::approval::Decision::Approve)
                }
                KeyCode::Char(c) if normalize_fullwidth_char(c).eq_ignore_ascii_case(&'n') => {
                    Some(close_core::approval::Decision::Deny)
                }
                KeyCode::Esc => Some(close_core::approval::Decision::Deny),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Some(close_core::approval::Decision::Cancelled)
                }
                _ => None,
            };
            if let Some(d) = decision {
                // Resolve is global and one-shot: the waiting call is the only
                // consumer, and a decision nobody awaits must not look applied.
                match close_core::approval::resolve(&id, d) {
                    Ok(()) => self.status = approval_receipt(self.lang, d).to_string(),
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

fn approval_receipt(lang: close_cli::i18n::Lang, d: close_core::approval::Decision) -> &'static str {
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
                    Event::Paste(text) => app.input.push_str(&normalize_paste(&text)),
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
                continue;
            }
            app.mode = Mode::Normal;
            let typed = submitted;

            let Some(typed) = typed else {
                // Ctrl-C or EOF: back to Normal, nothing submitted.
                app.pending_slash = false;
                app.input.clear();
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
        let id = a.ensure_session("第一条").expect("session row");

        a.plan_mode = true;
        a.apply_event(AgentEvent::Done {
            answer: "## 计划\n1. 读 notes.txt".into(),
            steps: 1,
            tool_calls: 0,
            duration_ms: 1,
        });
        let saved = a.store.as_ref().and_then(|s| s.active_plan(&id));
        assert!(
            saved.as_deref().unwrap_or("").contains("1. 读 notes.txt"),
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
        let id = a.ensure_session("第一条").expect("session row");

        a.plan_mode = false;
        a.apply_event(AgentEvent::Done {
            answer: "普通回答".into(),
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
            question: "要删除哪一份备份？".into(),
            options: vec!["旧的那份".into(), "全部".into()],
            reply: reply_tx,
        });

        assert_eq!(a.mode, Mode::Ask, "a question must take the keyboard");
        a.handle_key(key(KeyCode::Down));
        a.handle_key(key(KeyCode::Enter));

        assert_eq!(within(&reply_rx).unwrap(), "全部");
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
        let render = "1. [ ] 盘点目录\n   note: completion claim rejected: no action\n2. [>] 整理文件\n3. [ ] 生成清单\n4. [ ] 读回验证\n5. [ ] 汇报结果\n0/5 done · 1 in progress · 0 cancelled · progress 0% (0/5 evidenced) · revision 1\n\nREFUSED completions:\n- step 1 \"盘点目录\": refused\n";
        let rows = parse_todos_result(render).expect("the ledger render must parse");
        assert_eq!(
            rows.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
            vec!["pending", "in_progress", "pending", "pending", "pending"]
        );
        assert_eq!(rows[1].content, "整理文件");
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
        assert_eq!(normalize_fullwidth("／ｈｅｌｐ　你好"), "/help 你好");
        assert!(is_slash_command_line("／help"));
        assert!(is_slash_command_line("/model gpt-4"));
        assert!(!is_slash_command_line("/你好"));
        assert!(!is_slash_command_line("/tmp/a.txt"));
        assert!(!is_slash_command_line("/"));
        assert_eq!(normalize_paste("第一行\r\n第二行\r第三行"), "第一行\n第二行\n第三行");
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

