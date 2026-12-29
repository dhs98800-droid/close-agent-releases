//! v1.0.123: background jobs — model-callable tools that start work and return.
//!
//! The six primitives the model gets are `bg_start`, `bg_read`, `bg_append`,
//! `bg_stop`, `bg_list` (plus the `reminder` kind of `bg_start`, which covers
//! the sixth "wait and look again" primitive without a process).
//!
//! Design constraints that shaped this file (all of them are load-bearing):
//!
//! * **`bg_start` returns immediately** and says so in words ("started — NOT
//!   completed"). A model that reads `{"ok":true}` assumes the work is done;
//!   the note is the anti-hallucination guard.
//! * **Completion notifications never carry output.** Only job id, status,
//!   exit, elapsed, a ≤120-char summary and the byte count. The body is read
//!   with `bg_read`, so a 200 KB build log cannot blow up the context.
//! * **A job outlives the parent turn.** The parent's Stop (`CancelSession`,
//!   the global Stop, `kernel.cancel`) must not touch it: the job never calls
//!   `journal::set_task_session`, and its thread runs inside the process
//!   registry's bg scope, where the process-global cancel flag is ignored.
//!   Only `bg_stop` ends a job.
//! * **Jobs live in `close-gui`**, not `close-core`: they need `Db`. Adding
//!   them to `register_builtins` would break the built-in tool count audited by
//!   `tools_integration` and the prompt budget.
//!
//! Everything durable goes through `Db` (one rusqlite connection behind a
//! Mutex); everything live (thread, cancel token, buffers) lives in a
//! process-global `JobHandle` map.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use close_core::config::Config;
use close_core::provider::{ChatMessage, ProviderRegistry};
use close_core::tool::{object_schema, FnTool, ToolRegistry, ToolSpec};
use close_core::tools::spawn_agent::{inherited_provider, with_parent_ctx, ParentContext, ProviderInherit};

use crate::db::{BgJobInsert, BgJobRow};
use crate::dto::AgentMode;
use crate::state::{AgentCommand, ServerState};

/// `bg_read` returns at most this many bytes per call.
pub const TAIL_MAX: usize = 8 * 1024;
/// `capture=inline` keeps at most this much in memory before degrading.
pub const INLINE_MAX: usize = 16 * 1024;
/// `capture=tail_only` keeps only the last 8 KB.
pub const TAIL_ONLY_MAX: usize = 8 * 1024;
/// An idle agent job's thread exits after this long without a new append.
/// `CLOSE_BG_IDLE_EXIT_SECS` overrides it (test seam; the closed-job path is
/// otherwise untestable without a 10-minute sleep).
pub const IDLE_EXIT_SECS: u64 = 600;

/// Effective idle window for an agent job thread.
pub fn idle_exit_secs() -> u64 {
    std::env::var("CLOSE_BG_IDLE_EXIT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(IDLE_EXIT_SECS)
}
/// `bg_read(wait_ms)` caps at this (the host does the same).
pub const WAIT_MAX_MS: u64 = 30_000;

/// Dependencies every job tool and every runner needs.
#[derive(Clone)]
pub struct JobShared {
    pub state: Arc<ServerState>,
    pub tools: Arc<parking_lot::RwLock<ToolRegistry>>,
    /// v1.0.126 (review §14.5): the SAME provider registry the parent turn uses,
    /// so the proc runner's intercept gate can consult the judge model instead
    /// of answering "high" only because no provider is reachable.
    pub providers: Arc<ProviderRegistry>,
}

// ---------------------------------------------------------------------------
// Live job handles
// ---------------------------------------------------------------------------

/// Capture mode, stored as a string because `bg_start` takes it as a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    FileTail,
    Inline,
    TailOnly,
}

impl Capture {
    fn parse(s: &str) -> anyhow::Result<Self> {
        match s {
            "" | "file_tail" => Ok(Capture::FileTail),
            "inline" => Ok(Capture::Inline),
            "tail_only" => Ok(Capture::TailOnly),
            other => anyhow::bail!(
                "bg_start: 'capture' must be file_tail|inline|tail_only (got {other:?})"
            ),
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Capture::FileTail => "file_tail",
            Capture::Inline => "inline",
            Capture::TailOnly => "tail_only",
        }
    }
}

/// Control block of an `agent` job's input pump.
struct AgentCtl {
    queue: Mutex<VecDeque<String>>,
    cv: Condvar,
    /// True while `Agent::run_continued` is on the stack.
    round_running: AtomicBool,
    /// Set when the thread gave up waiting for input (10-minute idle).
    closed: AtomicBool,
    /// The last content accepted for the CURRENT in-flight round (`duplicate`
    /// check). Cleared when the round ends (v3.1.2, audit P2 #15) so the same
    /// text sent again by the user after the round finishes starts a NEW round
    /// instead of being refused as a duplicate.
    last_input: Mutex<Option<String>>,
}

/// Live state of one job. Durable truth is in `bg_jobs`; this is the part a
/// database row cannot hold (thread, cancel token, pipe, buffers).
pub struct JobHandle {
    pub id: String,
    pub session_id: String,
    pub task_id: String,
    pub kind: String,
    pub tool: Option<String>,
    pub cancel: Arc<AtomicBool>,
    /// v5.0.0: set by the deadline watchdog before it cancels/kills the job's
    /// process tree. The runner checks this so a deadline kill is recorded as
    /// `timed_out` even when its own cancel check wins the final CAS race.
    pub deadline_fired: AtomicBool,
    /// The capture mode can degrade (`inline` → `file_tail`), hence the Mutex.
    capture: Mutex<Capture>,
    /// Bytes retained for `inline` / `tail_only`.
    buffer: Mutex<Vec<u8>>,
    /// Full output file (present for `file_tail`, created on degradation).
    log_path: Option<PathBuf>,
    /// v3.0.6 (I-43/I-46): why the capture is not what was asked for, if it is
    /// not. Empty in the normal case.
    capture_note: Mutex<String>,
    /// Total bytes ever produced (even for `tail_only`, where the head is gone).
    bytes: AtomicU64,
    agent: Option<AgentCtl>,
}

impl JobHandle {
    fn append_output(&self, text: &str) {
        let bytes = text.as_bytes();
        self.bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let mut capture = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        match *capture {
            Capture::FileTail => {
                if let Some(path) = &self.log_path {
                    append_file(path, bytes);
                }
            }
            Capture::Inline => {
                let mut buf = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
                buf.extend_from_slice(bytes);
                if buf.len() > INLINE_MAX {
                    // Degrade: everything so far goes to disk, and the rest of
                    // the job streams there too. bg_read keeps working and
                    // offsets stay absolute because the file starts at byte 0.
                    //
                    // v3.0.6 (I-43): ONLY when the write actually happened. The
                    // old code called append_file (which swallowed every error)
                    // and then cleared the buffer anyway — with an unwritable
                    // data directory, the single in-memory copy was destroyed
                    // and the disk copy did not exist, so bg_read answered
                    // an empty tail while bytes_total kept growing and the model
                    // concluded "this job produced no output".
                    let written = self
                        .log_path
                        .as_ref()
                        .map(|path| append_file(path, &buf))
                        .unwrap_or(false);
                    if written {
                        buf.clear();
                        *capture = Capture::FileTail;
                    } else {
                        // Keep the tail in memory (bounded) and record why the
                        // capture degraded, instead of losing the output.
                        let drop_n = buf.len().saturating_sub(TAIL_ONLY_MAX);
                        if drop_n > 0 {
                            buf.drain(..drop_n);
                        }
                        *capture = Capture::TailOnly;
                        *self
                            .capture_note
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = format!(
                            "capture degraded to in-memory tail: the output file {} could not be written",
                            self.log_path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "(none)".to_string())
                        );
                    }
                }
            }
            Capture::TailOnly => {
                let mut buf = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
                buf.extend_from_slice(bytes);
                if buf.len() > TAIL_ONLY_MAX {
                    let drop_n = buf.len() - TAIL_ONLY_MAX;
                    buf.drain(..drop_n);
                }
            }
        }
    }

    /// What is retained in memory for `bg_read`.
    ///
    /// `None` = the bytes live on disk (file_tail); `Some((buf, base))` = they
    /// are in `buffer`, where `base` is the absolute offset of `buf[0]`
    /// (non-zero only for `tail_only`, which discards the head).
    fn retained(&self) -> Option<(Vec<u8>, u64)> {
        let capture = *self.capture.lock().unwrap_or_else(|e| e.into_inner());
        match capture {
            Capture::FileTail => None,
            Capture::Inline => {
                let buf = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
                Some((buf.clone(), 0))
            }
            Capture::TailOnly => {
                let buf = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
                let total = self.bytes.load(Ordering::Relaxed);
                let base = total.saturating_sub(buf.len() as u64);
                Some((buf.clone(), base))
            }
        }
    }

    /// Bytes currently readable from the start of the retained stream.
    fn eof(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Whether the live handle must outlive the job.
    ///
    /// `file_tail` output is durable on disk, so the handle can go. `inline` and
    /// `tail_only` keep the ONLY copy in memory: dropping the handle would make
    /// a finished job unreadable and its byte count unknowable.
    fn keeps_after_finish(&self) -> bool {
        !matches!(*self.capture.lock().unwrap_or_else(|e| e.into_inner()), Capture::FileTail)
    }
}

/// Append bytes to the job's output file.
///
/// v3.0.6 (I-43): returns whether the bytes are on disk now. The caller must not
/// drop its in-memory copy when this is false — that is how a job's only
/// remaining output used to be destroyed.
fn append_file(path: &PathBuf, bytes: &[u8]) -> bool {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else {
        return false;
    };
    use std::io::Write;
    match f.write_all(bytes) {
        Ok(()) if f.flush().is_ok() => true,
        _ => false,
    }
}

fn handles() -> &'static Mutex<HashMap<String, Arc<JobHandle>>> {
    static HANDLES: OnceLock<Mutex<HashMap<String, Arc<JobHandle>>>> = OnceLock::new();
    HANDLES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_handles() -> std::sync::MutexGuard<'static, HashMap<String, Arc<JobHandle>>> {
    handles().lock().unwrap_or_else(|e| e.into_inner())
}

fn get_handle(id: &str) -> Option<Arc<JobHandle>> {
    lock_handles().get(id).cloned()
}

/// Bound the live handle map: memory-capture jobs stay readable after they end,
/// so drop the oldest TERMINAL ones once the map grows past 128 entries.
fn prune_terminal_handles(state: &Arc<ServerState>) {
    let mut map = lock_handles();
    if map.len() <= 128 {
        return;
    }
    let ids: Vec<String> = map.keys().cloned().collect();
    for id in ids {
        if map.len() <= 64 {
            break;
        }
        // v3.1.2 (audit P2 #16): a failed lookup (or a missing row) is NOT
        // proof the job is terminal — prune only handles whose durable row
        // really says terminal, otherwise a live job's handle could be dropped.
        let terminal = matches!(
            state.db.bg_get(&id),
            Ok(Some(ref r)) if is_terminal(&r.status)
        );
        if terminal {
            map.remove(&id);
        }
    }
}

/// Root directory for full job logs: `<data>/bgjobs/<job_id>.log`.
pub fn jobs_dir() -> PathBuf {
    close_core::journal::data_root().join("bgjobs")
}

/// The bg scope guard: enters the process registry's bg scope for the runner
/// thread and leaves it on drop (including on panic).
struct BgScope;

impl BgScope {
    fn enter() -> Self {
        close_core::process_registry::enter_bg_scope();
        Self
    }
}

impl Drop for BgScope {
    fn drop(&mut self) {
        close_core::process_registry::exit_bg_scope();
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn as_u64(v: Option<&serde_json::Value>) -> Option<u64> {
    v.and_then(|x| x.as_u64())
}

fn job_cwd() -> String {
    // Same resolution as runtime.rs (the agent's cwd): the first configured
    // allowed dir, made absolute; otherwise the process cwd.
    let cfg = Config::load_auto();
    cfg.tools
        .allowed_dirs
        .first()
        .map(|p| {
            let path = std::path::PathBuf::from(p);
            if path.is_relative() {
                std::env::current_dir().unwrap_or_default().join(path)
            } else {
                path
            }
        })
        .and_then(|p| {
            std::fs::create_dir_all(&p).ok()?;
            Some(p.to_string_lossy().to_string())
        })
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string())
        })
}

/// v3.0.6 (I-10): the conversation a background tool call belongs to.
///
/// Background tools run on a turn's thread, and a turn belongs to a
/// conversation for its whole life. Reading the process-wide "active" session
/// instead meant that switching the visible conversation mid-turn made the
/// turn's own jobs unreachable ("belongs to another session"), and could expose
/// another conversation's jobs to the new one.
fn owning_session(sh: &JobShared) -> String {
    let turn = crate::close_ops::current_turn_session();
    if turn.is_empty() {
        sh.state.active_session_id()
    } else {
        turn
    }
}

fn elapsed_ms(row: &BgJobRow) -> u64 {
    let start = chrono::DateTime::parse_from_rfc3339(&row.started_at)
        .ok()
        .map(|d| d.timestamp_millis());
    let end = row
        .ended_at
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    match start {
        Some(s) if end >= s => (end - s) as u64,
        _ => 0,
    }
}

/// v1.0.128: one human-readable line for "what was this job?" — the model
/// otherwise sees a job id and status but no idea which tool/task it belongs to.
fn job_what(row: &crate::db::BgJobRow) -> String {
    let what = match row.kind.as_str() {
        "proc" => {
            let tool = row.tool.as_deref().unwrap_or("?");
            let args = row
                .args_json
                .as_deref()
                .map(|a| clip_chars(a, 120))
                .unwrap_or_default();
            if args.is_empty() {
                format!("proc {tool}")
            } else {
                format!("proc {tool} {args}")
            }
        }
        "agent" => format!(
            "agent: {}",
            clip_chars(row.prompt.as_deref().unwrap_or("(no prompt)"), 120)
        ),
        "reminder" => format!(
            "reminder: {}",
            clip_chars(row.wake_prompt.as_deref().unwrap_or("(no text)"), 120)
        ),
        other => other.to_string(),
    };
    clip_chars(&what, 180)
}

fn clip_chars(s: &str, max: usize) -> String {
    let mut out: String = s.trim().chars().take(max).collect();
    if s.trim().chars().count() > max {
        out.push('…');
    }
    out
}

fn summary_of(text: &str) -> String {
    // First non-empty line, capped at 120 chars.
    let line = text
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    clip_chars(line, 120)
}

fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "succeeded" | "failed" | "timed_out" | "canceled" | "blocked" | "lost"
    )
}

fn now() -> String {
    crate::now_iso()
}

fn bytes_total(row: &BgJobRow) -> u64 {
    if let Some(h) = get_handle(&row.id) {
        return h.eof();
    }
    row.output_path
        .as_deref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Tool registration
// ---------------------------------------------------------------------------

/// Register the five bg tools into `reg`.
///
/// Called from `build_tools` AFTER the built-ins and BEFORE
/// `tool_docs::set_from_registry`, so the compact tool index in the system
/// prompt advertises them and `tool_help` can explain the parameters.
pub fn register_job_tools(
    reg: &ToolRegistry,
    state: Arc<ServerState>,
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
    providers: Arc<ProviderRegistry>,
) {
    let shared = JobShared { state, tools, providers };

    reg.register(FnTool::new(
        ToolSpec {
            name: "bg_start".into(),
            description: "Start a background job and return IMMEDIATELY. The job is NOT finished. \
                kind=agent runs a sub-agent with `prompt`; kind=proc runs a registered `tool` with \
                `args` on a background thread (e.g. run_shell for a long build); kind=reminder wakes \
                you after `delay_s` with no process. The completion message includes WHAT the job was \
                (tool + args or prompt). Use bg_read to collect output and bg_stop to end it."
                .into(),
            parameters: object_schema(
                vec!["kind"],
                serde_json::json!({
                    "kind": { "type": "string", "enum": ["agent", "proc", "reminder"], "description": "agent = background sub-agent; proc = run a tool in the background; reminder = no process, wake after delay_s" },
                    "tool": { "type": "string", "description": "proc only: a registered tool name (see the system-prompt tool index; use tool_help for its schema), e.g. run_shell" },
                    "args": { "type": "object", "description": "proc only: JSON object passed to the tool" },
                    "prompt": { "type": "string", "description": "agent only: the task for the background sub-agent" },
                    "delay_s": { "type": "integer", "description": "reminder only: seconds to wait before waking you" },
                    "wake_prompt": { "type": "string", "description": "optional text carried in the completion reminder" },
                    "on_finish": { "type": "string", "enum": ["wake", "notify", "silent"], "description": "wake (default) = start a turn so you can bg_read; notify = UI event only; silent = nothing" },
                    "on_deadline": { "type": "string", "enum": ["kill", "report", "wake"], "description": "what to do when timeout_s elapses (default kill the process tree)" },
                    "timeout_s": { "type": "integer", "description": "optional deadline in seconds; without it there is no deadline" },
                    "capture": { "type": "string", "enum": ["file_tail", "inline", "tail_only"], "description": "file_tail (default) = full log on disk; inline = <=16KB in memory; tail_only = last 8KB only" }
                }),
            ),
        },
        {
            let sh = shared.clone();
            move |args| bg_start(&sh, args)
        },
    ));

    reg.register(FnTool::new(
        ToolSpec {
            name: "bg_read".into(),
            description: "Read a background job's output from `offset` (up to 8192 bytes per call). \
                Never splits a UTF-8 character. Returns job_id, status, exit_code, tail, \
                next_offset, dropped_prefix_bytes, still_running, bytes_total, summary, \
                blocked_reason. wait_ms>0 waits for new bytes or job end. Reading never \
                interrupts the job."
                .into(),
            parameters: object_schema(
                vec!["job_id"],
                serde_json::json!({
                    "job_id": { "type": "string", "description": "id returned by bg_start (bg-<uuid>)" },
                    "offset": { "type": "integer", "description": "byte offset to start at (default 0; use the previous next_offset to continue)" },
                    "wait_ms": { "type": "integer", "description": "0-30000; wait up to this long for new bytes when offset is already at EOF" }
                }),
            ),
        },
        {
            let sh = shared.clone();
            move |args| bg_read(&sh, args)
        },
    ));

    reg.register(FnTool::new(
        ToolSpec {
            name: "bg_append".into(),
            description: "Send more input to a background job. For kind=agent, steers a running \
                round or starts a new round when the job is idle (activated); kind=proc writes \
                to the child's stdin; reminder is not accepted. Returns outcome = activated|steered|duplicate."
                .into(),
            parameters: object_schema(
                vec!["job_id", "content"],
                serde_json::json!({
                    "job_id": { "type": "string", "description": "id returned by bg_start" },
                    "content": { "type": "string", "description": "text to deliver" }
                }),
            ),
        },
        {
            let sh = shared.clone();
            move |args| bg_append(&sh, args)
        },
    ));

    reg.register(FnTool::new(
        ToolSpec {
            name: "bg_stop".into(),
            description: "Stop ONE background job: SIGTERM, then (with force) kill its process tree. \
                Never affects other jobs or the parent conversation. Returns the job status and \
                killed_pids."
                .into(),
            parameters: object_schema(
                vec!["job_id"],
                serde_json::json!({
                    "job_id": { "type": "string", "description": "id returned by bg_start" },
                    "force": { "type": "boolean", "description": "kill the process tree if SIGTERM did not stop it within 2s" }
                }),
            ),
        },
        {
            let sh = shared.clone();
            move |args| bg_stop(&sh, args)
        },
    ));

    reg.register(FnTool::new(
        ToolSpec {
            name: "bg_list".into(),
            description: "List this session's 50 most recent background jobs. Each row has id, \
                kind, tool, status, exit_code, timestamps, elapsed_ms, bytes_total and summary; \
                also returns active_jobs and job_limit. Optional status filter: \
                queued|running|stopping|succeeded|failed|timed_out|canceled|blocked|lost."
                .into(),
            parameters: object_schema(
                Vec::new(),
                serde_json::json!({
                    "status": { "type": "string", "description": "optional status filter" }
                }),
            ),
        },
        {
            let sh = shared.clone();
            move |args| bg_list(&sh, args)
        },
    ));
}

// ---------------------------------------------------------------------------
// bg_start
// ---------------------------------------------------------------------------

fn bg_start(sh: &JobShared, args: serde_json::Value) -> anyhow::Result<String> {
    // v1.0.123 (review P2): nesting is refused rather than half-supported.
    // `parent_job_id`/`depth` would otherwise stay NULL/0 and the depth limit
    // documented in KNOWN_GAPS would be a lie.
    if close_core::process_registry::in_bg_scope() {
        anyhow::bail!("bg_start cannot be called from inside a background job");
    }
    let kind = args
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !matches!(kind.as_str(), "agent" | "proc" | "reminder") {
        anyhow::bail!("bg_start: 'kind' is required and must be agent, proc or reminder");
    }
    let capture = Capture::parse(args.get("capture").and_then(|v| v.as_str()).unwrap_or(""))?;
    let on_finish = args
        .get("on_finish")
        .and_then(|v| v.as_str())
        .unwrap_or("wake")
        .to_string();
    if !matches!(on_finish.as_str(), "wake" | "notify" | "silent") {
        anyhow::bail!("bg_start: 'on_finish' must be wake, notify or silent");
    }
    let on_deadline = args
        .get("on_deadline")
        .and_then(|v| v.as_str())
        .unwrap_or("kill")
        .to_string();
    if !matches!(on_deadline.as_str(), "kill" | "report" | "wake") {
        anyhow::bail!("bg_start: 'on_deadline' must be kill, report or wake");
    }
    let timeout_s = as_u64(args.get("timeout_s")).filter(|v| *v > 0);
    let wake_prompt = args
        .get("wake_prompt")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| clip_chars(s, 400));

    let tool_name = args
        .get("tool")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string());
    let tool_args = args.get("args").cloned();
    let prompt = args
        .get("prompt")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());
    let delay_s = as_u64(args.get("delay_s"));

    match kind.as_str() {
        "agent" => {
            if prompt.is_none() {
                anyhow::bail!("bg_start: kind=agent requires 'prompt'");
            }
        }
        "proc" => {
            let Some(t) = &tool_name else {
                anyhow::bail!("bg_start: kind=proc requires 'tool'");
            };
            if let Some(t) = tool_args.as_ref() {
                if !t.is_object() {
                    anyhow::bail!("bg_start: 'args' must be a JSON object");
                }
            } else {
                anyhow::bail!("bg_start: kind=proc requires 'args' (a JSON object)");
            }
            if t.starts_with("bg_") {
                anyhow::bail!("bg_start: a background job cannot start another background job ({t})");
            }
        }
        "reminder" => {
            if delay_s.unwrap_or(0) == 0 {
                anyhow::bail!("bg_start: kind=reminder requires 'delay_s' (seconds > 0)");
            }
        }
        _ => unreachable!(),
    }

    let session = owning_session(sh);
    let job_id = format!("bg-{}", uuid::Uuid::new_v4());
    let task_id = format!("bgjob:{job_id}");
    let started = now();
    let deadline_at = timeout_s.map(|s| {
        let at = chrono::Utc::now() + chrono::Duration::seconds(s as i64);
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    });

    // Capture the parent agent's provider BEFORE spawning: the thread-local is
    // empty on a fresh thread, and without this a background sub-agent silently
    // falls back to the first provider in the config.
    let provider = inherited_provider();

    // v1.0.126 (review §14.5): the parent's intercept policy travels with the
    // job. `ParentCtxGuard` is installed around every tool call, so a real
    // `bg_start` sees the turn's tier; a direct/test call gets the defaults.
    let parent = close_core::tools::spawn_agent::capture_parent_context();
    let intercept = if parent.has_policy {
        parent.intercept
    } else {
        close_core::intercept::InterceptMode::resolve(
            &close_core::config::Config::load_auto().tools.intercept,
        )
    };
    let judge_enabled = parent.judge_enabled;
    let approval_timeout_secs = if parent.has_policy {
        parent.approval_timeout_secs
    } else {
        close_core::config::Config::load_auto().tools.approval_timeout_secs
    };
    // v3.0.6: the judge deadline travels with the job for the same reason.
    let judge_timeout_ms = if parent.has_policy {
        parent.judge_timeout_ms
    } else {
        close_core::config::Config::load_auto().tools.judge_timeout_ms
    };
    let session_id = parent.session_id.clone();

    // read_only comes from the session's mode ("plan"), not from
    // capture_parent_context: that helper is empty during an ordinary tool call.
    let read_only = sh
        .state
        .db
        .session_mode(&session)
        .map(|m| m == "plan")
        .unwrap_or(false);

    let log_path = match capture {
        Capture::FileTail => Some(jobs_dir().join(format!("{job_id}.log"))),
        _ => Some(jobs_dir().join(format!("{job_id}.log"))),
    };

    let insert = BgJobInsert {
        id: job_id.clone(),
        session_id: session.clone(),
        task_id: Some(task_id.clone()),
        parent_job_id: None,
        depth: 0,
        kind: kind.clone(),
        tool: tool_name.clone(),
        args_json: tool_args.as_ref().map(|v| v.to_string()),
        prompt: prompt.clone(),
        started_at: started.clone(),
        deadline_at: deadline_at.clone(),
        on_finish: on_finish.clone(),
        on_deadline: on_deadline.clone(),
        wake_prompt: wake_prompt.clone(),
        output_path: log_path.as_ref().map(|p| p.to_string_lossy().to_string()),
        read_only,
        cwd: Some(job_cwd()),
    };

    prune_terminal_handles(&sh.state);
    let cap = close_core::tools::spawn_agent::subagent_cap();
    if let Err(e) = sh.state.db.bg_insert_job(&insert, cap) {
        return Err(anyhow::anyhow!("bg_start: {e}"));
    }

    let handle = Arc::new(JobHandle {
        id: job_id.clone(),
        session_id: session.clone(),
        task_id: task_id.clone(),
        kind: kind.clone(),
        tool: tool_name.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
        deadline_fired: AtomicBool::new(false),
        capture: Mutex::new(capture),
        buffer: Mutex::new(Vec::new()),
        log_path,
        capture_note: Mutex::new(String::new()),
        bytes: AtomicU64::new(0),
        agent: if kind == "agent" {
            Some(AgentCtl {
                queue: Mutex::new(VecDeque::new()),
                cv: Condvar::new(),
                round_running: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                last_input: Mutex::new(None),
            })
        } else {
            None
        },
    });
    lock_handles().insert(job_id.clone(), handle.clone());

    // Spawn the runner. bg_start itself returns before this thread does anything.
    let sh2 = sh.clone();
    let h2 = handle.clone();
    let opts = JobOpts {
        on_deadline: on_deadline.clone(),
        timeout_s,
        wake_prompt: wake_prompt.clone(),
        prompt,
        tool: tool_name.clone(),
        tool_args,
        delay_s,
        provider,
        read_only,
        cwd: insert.cwd.clone().unwrap_or_default(),
        intercept,
        judge_enabled,
        approval_timeout_secs,
        judge_timeout_ms,
        session_id,
    };
    std::thread::Builder::new()
        .name(format!("bgjob-{job_id}"))
        .spawn(move || dispatch(sh2, h2, opts))
        .map_err(|e| {
            lock_handles().remove(&job_id);
            anyhow::anyhow!("bg_start: failed to spawn runner thread: {e}")
        })?;

    Ok(serde_json::json!({
        "job_id": job_id,
        "started": true,
        "kind": kind,
        "capture": capture.as_str(),
        "note": "started — NOT completed; use bg_read to collect"
    })
    .to_string())
}

struct JobOpts {
    on_deadline: String,
    timeout_s: Option<u64>,
    wake_prompt: Option<String>,
    prompt: Option<String>,
    tool: Option<String>,
    tool_args: Option<serde_json::Value>,
    delay_s: Option<u64>,
    provider: Option<(Arc<ProviderRegistry>, String)>,
    read_only: bool,
    cwd: String,
    /// v1.0.126 (review §14.5): the intercept policy inherited from the turn
    /// that started the job. A proc job now runs the SAME gate as the Agent.
    intercept: close_core::intercept::InterceptMode,
    judge_enabled: bool,
    approval_timeout_secs: u32,
    /// v3.0.6: the judge deadline, inherited so a job gates like its parent.
    judge_timeout_ms: u64,
    session_id: String,
}

fn dispatch(sh: JobShared, handle: Arc<JobHandle>, opts: JobOpts) {
    match handle.kind.as_str() {
        "agent" => run_agent_job(sh, handle, opts),
        "proc" => run_proc_job(sh, handle, opts),
        "reminder" => run_reminder_job(sh, handle, opts),
        other => {
            finish_job(&sh.state, &handle, "failed", None, Some(&format!("unknown kind {other}")));
        }
    }
}

// ---------------------------------------------------------------------------
// Status transitions / wake
// ---------------------------------------------------------------------------

/// Write a terminal status unless a more specific terminal status already won
/// (a canceled job must not be overwritten by the runner's late `failed`).
fn finish_job(
    state: &Arc<ServerState>,
    handle: &JobHandle,
    status: &str,
    exit_code: Option<i32>,
    summary: Option<&str>,
) -> bool {
    // v3.0.11 (audit C3): ONE atomic conditional UPDATE decides the terminal
    // status. The old read-then-unconditional-write could overwrite a canceled
    // or timed_out row and then wake the model for a job the user had stopped.
    let updated = match state.db.bg_set_terminal_if_active(
        &handle.id,
        status,
        exit_code,
        &now(),
        summary,
        None,
    ) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(job = %handle.id, error = %e, "finish_job: terminal update failed");
            false
        }
    };
    if !updated {
        // A terminal status already won (or the row is gone). Never notify a
        // second time: the winner owns the one completion wake.
        if !handle.keeps_after_finish() {
            lock_handles().remove(&handle.id);
        }
        return false;
    }
    if let Some(on_finish) = state.db.bg_get(&handle.id).ok().flatten().map(|r| r.on_finish) {
        if on_finish != "silent" {
            let _ = reap_and_notify(state, &handle.id);
        }
    }
    // The process/thread is gone; drop the live handle so a later bg_read reads
    // the durable row (and `bg_stop` reports the final status) — unless the only
    // copy of the output lives in that handle.
    if !handle.keeps_after_finish() {
        lock_handles().remove(&handle.id);
    }
    true
}

fn set_blocked(state: &Arc<ServerState>, handle: &JobHandle, reason: &str) {
    let updated = state
        .db
        .bg_set_terminal_if_active(
            &handle.id,
            "blocked",
            None,
            &now(),
            Some("blocked by the safety gate"),
            Some(reason),
        )
        .unwrap_or(false);
    if updated {
        // v1.0.123 (review P2): going through the normal waker (instead of
        // burning the notification slot with a bare claim) emits BgJobFinished
        // AND wakes the model with status=blocked. `blocked_reason` stays
        // readable via bg_read.
        let _ = reap_and_notify(state, &handle.id);
    }
    if !handle.keeps_after_finish() {
        lock_handles().remove(&handle.id);
    }
}

/// The wake side of the contract: claim the job's single notification, then
/// inject a metadata-only reminder into the owning session.
///
/// Returns 1 when THIS call delivered the notification, 0 when it was already
/// delivered (or the job is silent/unknown). The claim is a conditional UPDATE
/// (`notified_at IS NULL`), so two reapers can never both wake the model.
pub fn reap_and_notify(state: &Arc<ServerState>, job_id: &str) -> usize {
    let Ok(Some(row)) = state.db.bg_get(job_id) else {
        return 0;
    };
    if row.on_finish == "silent" {
        return 0;
    }
    if !state
        .db
        .bg_claim_notification(job_id, &now())
        .unwrap_or(false)
    {
        return 0;
    }

    let elapsed = elapsed_ms(&row);
    let bytes = bytes_total(&row);
    let summary = row
        .wake_prompt
        .as_deref()
        .map(|s| clip_chars(s, 120))
        .filter(|s| !s.is_empty())
        .or_else(|| row.summary.clone())
        .unwrap_or_default();
    let summary = clip_chars(&summary, 120);
    let status = row.status.clone();
    let exit = row
        .exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "-".to_string());

    // Metadata only. The body must be fetched with bg_read.
    // v1.0.128: name WHAT the job was. A bare job id was the user-visible
    // "the model knows a task exists but not what it does" complaint.
    let what = job_what(&row);
    let text = format!(
        "<system-reminder>bg job {} [{}] finished: status={}, exit={}, elapsed={}ms, bytes={}. {}\nDo not assume the output; call bg_read.</system-reminder>",
        row.id, what, status, exit, elapsed, bytes, summary
    );

    let _ = state.event_tx.send(crate::events::AgentEvent::BgJobFinished {
        job_id: row.id.clone(),
        session_id: row.session_id.clone(),
        kind: row.kind.clone(),
        tool: row.tool.clone().unwrap_or_default(),
        status: status.clone(),
        exit_code: row.exit_code.map(|c| c as i32),
        elapsed_ms: elapsed,
        bytes_total: bytes,
        summary: summary.clone(),
    });

    if row.on_finish == "notify" {
        return 1;
    }

    deliver_wake(state, &row, &text);
    1
}

/// Deliver one reminder to the job's session without touching the notification
/// bookkeeping.
///
/// Busy session → steer (drained at the running turn's next boundary).
/// Idle session → a fresh Chat turn so the model can call bg_read.
/// Used both by the one-shot completion waker and by the deadline note, which
/// must NOT consume the single completion wake.
fn deliver_wake(state: &Arc<ServerState>, row: &BgJobRow, text: &str) {
    let busy = close_core::session_kernel::running_snapshot()
        .iter()
        .any(|s| s == &row.session_id);
    if busy || row.session_id.is_empty() {
        state.queue_steer(&row.session_id, text.to_string());
    } else {
        let _ = state.command_tx.send(AgentCommand::Chat {
            task_id: uuid::Uuid::new_v4().to_string(),
            session_id: row.session_id.clone(),
            input: text.to_string(),
            mode: AgentMode::Do,
            attachments: Vec::new(),
            already_persisted: false,
        });
    }
}

/// v1.0.123 (review P2): tell the model its job passed the deadline WITHOUT
/// claiming `notified_at`. The job is still running, so the real completion
/// must still be able to wake it exactly once.
fn inject_deadline_note(state: &Arc<ServerState>, job_id: &str, secs: u64, mode: &str) {
    let Ok(Some(row)) = state.db.bg_get(job_id) else {
        return;
    };
    let text = format!(
        "<system-reminder>bg job {} deadline reached after {}s (on_deadline={}): status={}. It is still running. Do not assume the output; call bg_read.</system-reminder>",
        row.id, secs, mode, row.status
    );
    deliver_wake(state, &row, &text);
}

// ---------------------------------------------------------------------------
// proc runner
// ---------------------------------------------------------------------------

fn run_proc_job(sh: JobShared, handle: Arc<JobHandle>, opts: JobOpts) {
    let _scope = BgScope::enter();
    close_core::journal::set_current_task(&handle.task_id);
    // queued → running is CONDITIONAL: if bg_stop already canceled the job in
    // the spawn window, the runner must not execute anything.
    match sh.state.db.bg_mark_running(&handle.id, &now()) {
        Ok(true) => {}
        Ok(false) => return, // canceled before the thread got going
        Err(_) => return,
    }

    let tool_name = opts.tool.clone().unwrap_or_default();
    let mut args = opts.tool_args.clone().unwrap_or_else(|| serde_json::json!({}));

    // ---- safety gate (classify lives in the agent loop, so re-apply it here) --
    let cwd = opts.cwd.clone();
    let read_only = opts.read_only;
    // Two gates, exactly like the agent loop: a side-effecting tool is refused
    // in a Plan session, while a read-only tool is always allowed. `plan_allowed`
    // is the authoritative table (it also lets write_file target plans/*.md).
    let plan_ok = close_core::agent::plan_allowed(&tool_name, &args)
        || close_core::agent::is_read_only_tool(&tool_name);
    if read_only && !plan_ok {
        set_blocked(
            &sh.state,
            &handle,
            "plan mode is read-only: this tool cannot run in the background of a Plan session",
        );
        return;
    }
    let (risk, rule) = close_core::safety::classify_with_rule(&tool_name, &args, &cwd);
    if risk == close_core::safety::RiskLevel::Blocked {
        let reason = format!(
            "blocked by the safety gate{}",
            rule.map(|r| format!(" ({r})")).unwrap_or_default()
        );
        set_blocked(&sh.state, &handle, &reason);
        return;
    }

    // ---- v1.0.126 (review §14.5): the intercept gate, exactly as in Agent ----
    //
    // Before this, a `kind = "proc"` job called `tool.run_with_progress` with no
    // gate at all: `bg_start{kind:proc, tool:"delete_file"}` deleted a file with
    // no confirmation. The SAME `intercept::decide` now runs here. A background
    // job has no user, so a high-risk call is denied and the reason is written
    // into the job output (never waited on, never token-approved).
    {
        let args_json = serde_json::to_string(&args).unwrap_or_default();
        let pid = opts
            .provider
            .as_ref()
            .map(|(_, id)| id.as_str())
            .unwrap_or("");
        let gate_call_id = format!("bg-{}", handle.task_id);
        let policy = close_core::intercept::GatePolicy {
            mode: opts.intercept,
            judge_enabled: opts.judge_enabled,
            provider_id: pid,
            bg_scope: true,
            // A proc job has no user; bg_scope denies high-risk before this
            // flag could matter. Never auto-approve a job.
            auto_approve: false,
            cwd: &cwd,
            providers: &sh.providers,
            approval_timeout_secs: opts.approval_timeout_secs,
            judge_timeout_ms: opts.judge_timeout_ms,
            task_id: &handle.task_id,
            session_id: &opts.session_id,
            tool_call_id: &gate_call_id,
            cancel: None,
        };
        let mut gate_state = close_core::intercept::GateState::default();
        if let close_core::intercept::Gate::Answer { result, .. } =
            close_core::intercept::decide(&policy, &tool_name, &args, &args_json, &mut gate_state)
        {
            set_blocked(&sh.state, &handle, &result);
            return;
        }
    }

    // ---- run it through the same tool implementation the agent would use -----
    let tool = sh.tools.read().tool(&tool_name);
    let Some(tool) = tool else {
        finish_job(
            &sh.state,
            &handle,
            "failed",
            None,
            Some(&format!("tool not found: {tool_name}")),
        );
        return;
    };

    if tool_name == "run_shell" {
        // A background shell with the 60s default would die on its own; give it
        // the tool's 1h max instead. The JOB deadline is enforced by the
        // watchdog, never by the tool's own timeout — otherwise
        // `on_deadline=report/wake` would be a lie (run_shell would kill the
        // process itself and the job would end as timed_out).
        if args.get("timeout").and_then(|v| v.as_u64()).is_none() {
            if let Some(o) = args.as_object_mut() {
                o.insert("timeout".into(), serde_json::json!(3600));
            }
        }
        if args.get("stdin").is_none() {
            if let Some(o) = args.as_object_mut() {
                o.insert("_bg_pipe_stdin".into(), serde_json::json!(true));
            }
        }
    }

    // ---- record the child pid (best effort, 3s window) ---------------------
    //
    // The tool spawns the process itself (run_shell's own machinery), so the pid
    // is discovered from the registry rather than from a Child handle. The
    // column is diagnostic: stop/timeout act on the registry, not on this value.
    {
        let state = sh.state.clone();
        let h = handle.clone();
        std::thread::spawn(move || {
            for _ in 0..60 {
                if let Some(pid) = close_core::process_registry::pids_for_task(&h.task_id).first() {
                    let pid = *pid;
                    let _ = state.db.bg_update(
                        &h.id, None, None, Some(Some(pid)), None, None, None, None, None, None,
                    );
                    return;
                }
                let done = state
                    .db
                    .bg_get(&h.id)
                    .ok()
                    .flatten()
                    .map(|r| is_terminal(&r.status))
                    .unwrap_or(true);
                if done {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
    }

    // ---- deadline watchdog ------------------------------------------------
    if let Some(secs) = opts.timeout_s {
        let state = sh.state.clone();
        let h = handle.clone();
        let on_deadline = opts.on_deadline.clone();
        let task = handle.task_id.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            if is_terminal(
                &state
                    .db
                    .bg_get(&h.id)
                    .ok()
                    .flatten()
                    .map(|r| r.status)
                    .unwrap_or_default(),
            ) {
                return;
            }
            match on_deadline.as_str() {
                "kill" => {
                    // v5.0.0: the runner may observe the cancel flag below and
                    // finish first; this marker keeps the terminal status
                    // `timed_out` (not `canceled`) in that race.
                    h.deadline_fired.store(true, Ordering::SeqCst);
                    // v1.0.123: kill only THIS job's processes, never every
                    // registered child (other sessions/jobs keep running).
                    close_core::process_registry::request_cancel_task(&task);
                    close_core::process_registry::kill_processes_for_task(&task);
                    // v3.0.11 (audit C3): terminal status through the same
                    // compare-and-swap as finish_job, so a concurrent stop/
                    // completion is never overwritten and never double-notified.
                    let killed_summary =
                        format!("deadline {secs}s reached; process tree killed");
                    let marked = state
                        .db
                        .bg_set_terminal_if_active(
                            &h.id,
                            "timed_out",
                            None,
                            &now(),
                            Some(&killed_summary),
                            None,
                        )
                        .unwrap_or(false);
                    if marked {
                        let _ = reap_and_notify(&state, &h.id);
                    }
                    if !h.keeps_after_finish() {
                        lock_handles().remove(&h.id);
                    }
                }
                // report / wake leave the work running and tell the model the
                // deadline passed. This MUST NOT claim the notification slot:
                // the job will finish later and still owes exactly one wake.
                _ => {
                    let _ = state.db.bg_update(
                        &h.id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(&format!("deadline {secs}s reached; still running")),
                        None,
                        None,
                    );
                    inject_deadline_note(&state, &h.id, secs, &on_deadline);
                }
            }
        });
    }

    let call_id = format!("bg-{}", handle.id);
    let cb_handle = handle.clone();
    let cb: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |chunk: &str| {
        cb_handle.append_output(chunk);
    });
    // v1.0.125 (review P1-3): a proc job also publishes a policy context, because
    // it can run `spawn_agent` itself. `bg_scope = true` is the important part: a
    // sub-agent started here has no user to ask either.
    let bg_cfg = Config::load_auto();
    let ctx = ParentContext {
        autonomy: bg_cfg.model.clone().unwrap_or_default().autonomy_level,
        read_only,
        max_steps: 0,
        intercept: close_core::intercept::InterceptMode::resolve(&bg_cfg.tools.intercept),
        judge_enabled: bg_cfg.tools.judge_enabled,
        bg_scope: true,
        session_id: String::new(),
        approval_timeout_secs: bg_cfg.tools.approval_timeout_secs,
        judge_timeout_ms: bg_cfg.tools.judge_timeout_ms,
        has_policy: true,
    };
    let tool_for_call = tool.clone();
    let name_for_call = tool_name.clone();
    let args_for_call = args.clone();
    let call_id_for_result = call_id.clone();
    let result = with_parent_ctx(ctx, || {
        let started = std::time::Instant::now();
        let out = close_core::util::off_runtime(|| {
            tool_for_call.run_with_progress(args_for_call, &cb)
        })?;
        Ok(close_core::tool::ToolResult {
            call_id: call_id_for_result,
            name: name_for_call,
            success: true,
            output: out,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    });

    close_core::process_registry::close_stdin_for_task(&handle.task_id);

    match result {
        Ok(res) => {
            // Streamed tools already delivered their lines through on_progress;
            // appending the assembled result again would duplicate the body.
            let code = parse_exit_code(&res.output);
            if handle.eof() == 0 {
                handle.append_output(&res.output);
            } else {
                handle.append_output(&format!(
                    "\n[exit_code={}]\n",
                    code.map(|c| c.to_string()).unwrap_or_else(|| "-".to_string())
                ));
            }
            // run_shell reports its own timeout verbatim; surface it as the job
            // status so the model does not read "ok" from a killed command.
            let timed_out = res.output.contains("Tool timeout after")
                || handle.deadline_fired.load(Ordering::SeqCst);
            // v3.1.1: an explicit stop is a cancellation even when the process
            // exited by itself (or from SIGTERM) before the tool loop noticed
            // the token — otherwise the runner recorded "failed" for a job the
            // user stopped.
            let stop_requested = handle.cancel.load(Ordering::Relaxed)
                || close_core::process_registry::is_task_cancelled(&handle.task_id);
            let cancelled = stop_requested
                || res.output.starts_with("cancelled")
                || res.output.contains("\ncancelled\n")
                || res.output.trim_start().starts_with("cancelled");
            if timed_out {
                finish_job(
                    &sh.state,
                    &handle,
                    "timed_out",
                    None,
                    Some(&summary_of(&res.output)),
                );
            } else if cancelled {
                finish_job(&sh.state, &handle, "canceled", None, Some("cancelled"));
            } else {
                let status = if code == Some(0) { "succeeded" } else { "failed" };
                finish_job(&sh.state, &handle, status, code, Some(&summary_of(&res.output)));
            }
        }
        Err(e) => {
            let msg = e.to_string();
            if handle.deadline_fired.load(Ordering::SeqCst) {
                finish_job(&sh.state, &handle, "timed_out", None, Some("deadline reached"));
                return;
            }
            let canceled = handle.cancel.load(Ordering::Relaxed)
                || close_core::process_registry::is_task_cancelled(&handle.task_id);
            if canceled {
                finish_job(&sh.state, &handle, "canceled", None, Some(&clip_chars(&msg, 120)));
            } else {
                handle.append_output(&format!("Error: {msg}\n"));
                finish_job(&sh.state, &handle, "failed", None, Some(&clip_chars(&msg, 120)));
            }
        }
    }
}

fn parse_exit_code(output: &str) -> Option<i32> {
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("exit_code=") {
            if let Ok(v) = rest.trim().parse::<i32>() {
                return Some(v);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// reminder runner
// ---------------------------------------------------------------------------

fn run_reminder_job(sh: JobShared, handle: Arc<JobHandle>, opts: JobOpts) {
    let _scope = BgScope::enter();
    close_core::journal::set_current_task(&handle.task_id);
    match sh.state.db.bg_mark_running(&handle.id, &now()) {
        Ok(true) => {}
        _ => return,
    }
    let secs = opts.delay_s.unwrap_or(0);
    // Sleep in 200ms slices so bg_stop can cancel it promptly.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if handle.cancel.load(Ordering::Relaxed) {
            finish_job(&sh.state, &handle, "canceled", None, Some("cancelled"));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let summary = opts
        .wake_prompt
        .as_deref()
        .map(|s| clip_chars(s, 120))
        .unwrap_or_else(|| format!("reminder after {secs}s"));
    finish_job(&sh.state, &handle, "succeeded", None, Some(&summary));
}

// ---------------------------------------------------------------------------
// agent runner
// ---------------------------------------------------------------------------

fn run_agent_job(sh: JobShared, handle: Arc<JobHandle>, opts: JobOpts) {
    let _scope = BgScope::enter();
    close_core::journal::set_current_task(&handle.task_id);
    // The thread-local provider is empty on this thread; put the parent's back.
    let _provider_guard = opts
        .provider
        .clone()
        .map(|(reg, id)| ProviderInherit::install(reg, id));

    match sh.state.db.bg_mark_running(&handle.id, &now()) {
        Ok(true) => {}
        _ => return,
    }

    let Some(ctl) = handle.agent.as_ref() else {
        finish_job(&sh.state, &handle, "failed", None, Some("agent control block missing"));
        return;
    };
    let Some(prompt) = opts.prompt.clone() else {
        finish_job(&sh.state, &handle, "failed", None, Some("missing prompt"));
        return;
    };
    // The provider registry/id captured on the PARENT thread at bg_start. It is
    // also what makes nested sub-agents resolve the same model.
    let Some((providers, provider_id)) = opts.provider.clone() else {
        finish_job(
            &sh.state,
            &handle,
            "failed",
            None,
            Some("no inherited provider on this thread; call bg_start from an agent turn"),
        );
        return;
    };

    let cfg = Config::load_auto();
    let m = cfg.model.clone().unwrap_or_default();
    let cwd = opts.cwd.clone();
    let read_only = opts.read_only;
    // v1.1.0 (review B2) / v4.0.4: resolve the wire and window the provider is
    // actually built for (active profile first), like the foreground turn.
    let job_wire = cfg.effective_wire_api();
    let system_prompt =
        close_core::agent::build_system_prompt_for_wire(m.autonomy_level, &cwd, &job_wire);
    // v4.0.4: shared Config→AgentConfig mapper. A background job used to
    // hardcode vision/reasoning/max_turn_secs/max_tokens/confirm_timeout_secs,
    // so the same config produced a different agent inside a job.
    let mut ac = close_core::agent::AgentConfig::default();
    ac.apply_config(&cfg);
    ac.provider_id = String::new();
    ac.wire_api = job_wire.clone();
    ac.system_prompt = system_prompt.clone();
    ac.read_only = read_only;
    ac.cwd = cwd.clone();
    ac.task_id = handle.task_id.clone();
    ac.session_id = opts.session_id.clone();
    ac.journal_enabled = true;
    ac.build_task = false;
    ac.build_verify_threshold = 0;
    // v1.0.125 (§1.7 / P0-3): a background job has NO user to ask. The
    // same tier as the parent turn applies, but every confirmation path
    // answers `denied` immediately instead of waiting forever.
    // v1.0.126: the job's own inherited policy, not a fresh config read.
    ac.intercept = opts.intercept;
    ac.judge_enabled = opts.judge_enabled;
    ac.approval_timeout_secs = opts.approval_timeout_secs;
    ac.judge_timeout_ms = opts.judge_timeout_ms;
    ac.bg_scope = true;
    let mut agent = close_core::agent::Agent::new(providers, sh.tools.clone(), ac)
    .with_compaction_engine(std::sync::Arc::new(cfg.compaction_engine()))
    .with_cancel(handle.cancel.clone())
    .with_steer_poll({
        let h = handle.clone();
        move || {
            h.agent
                .as_ref()
                .and_then(|c| c.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front())
        }
    })
    // v1.1.0 (P0-3/P0-4): a background job reports the same loop events.
    .with_event_sink({
        let st = sh.state.clone();
        move |json: &str| st.broadcast_loop_json(json)
    });

    // `provider_id` must be the id actually registered. The captured pair is the
    // parent's; without it the first config provider would be used instead.
    agent.set_provider(provider_id);

    // v3.1.2: background worker threads also carry project memory in prompts.
    let _ = close_core::memory_store::activate_for_thread();
    let mut history: Vec<ChatMessage> = Vec::new();
    let mut input = prompt;
    loop {
        ctl.round_running.store(true, Ordering::Relaxed);
        *ctl.last_input.lock().unwrap_or_else(|e| e.into_inner()) = Some(input.clone());
        let mut msgs = vec![ChatMessage::system(&system_prompt)];
        msgs.extend(history.clone());
        let outcome = agent.run_continued(msgs, &input);
        // v3.1.2 (audit P2 #15): the duplicate window is THIS round only.
        // Clear before publishing round_running=false so an idle append (or
        // one racing the boundary) is a new user turn, not a duplicate.
        *ctl.last_input.lock().unwrap_or_else(|e| e.into_inner()) = None;
        ctl.round_running.store(false, Ordering::Relaxed);
        let canceled = handle.cancel.load(Ordering::Relaxed);

        match outcome {
            Ok(out) => {
                let answer = out.answer.clone();
                history.push(ChatMessage::user(input.clone()));
                if !answer.trim().is_empty() {
                    history.push(ChatMessage::assistant(answer.clone()));
                    // The model reads an agent job's answer with bg_read, so the
                    // answer IS the job's output — not just its summary.
                    handle.append_output(&answer);
                    handle.append_output("\n");
                }
                let status = if out.cancelled || canceled { "canceled" } else { "succeeded" };
                let summary = if answer.trim().is_empty() {
                    "(no answer text; call bg_read)".to_string()
                } else {
                    summary_of(&answer)
                };
                if canceled {
                    finish_job(&sh.state, &handle, "canceled", None, Some("cancelled"));
                    return;
                }
                // A round finished, but the thread may still accept another one.
                // v3.0.11 (audit C3): conditional terminal write — a bg_stop
                // that already canceled this job wins and this round must not
                // overwrite it or wake the model.
                let round_summary = clip_chars(&summary, 120);
                let marked = sh
                    .state
                    .db
                    .bg_set_terminal_if_active(
                        &handle.id,
                        status,
                        None,
                        &now(),
                        Some(&round_summary),
                        None,
                    )
                    .unwrap_or(false);
                if marked {
                    let _ = reap_and_notify(&sh.state, &handle.id);
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if canceled || close_core::process_registry::is_task_cancelled(&handle.task_id) {
                    finish_job(&sh.state, &handle, "canceled", None, Some("cancelled"));
                    return;
                }
                finish_job(&sh.state, &handle, "failed", None, Some(&clip_chars(&msg, 120)));
                return;
            }
        }

        // Wait for the next append (up to 10 minutes). Idle beyond that closes
        // the job permanently: "job closed after 10m idle".
        let Some(next) = wait_for_input(ctl, idle_exit_secs()) else {
            ctl.closed.store(true, Ordering::Relaxed);
            break;
        };
        // A new round is a new completion: let it wake the model once more.
        let _ = sh.state.db.bg_reset_notification(&handle.id);
        // v3.0.6 (I-46): a re-activated job starts a NEW round. `started_at` was
        // reset while the previous `ended_at` stayed behind, so elapsed_ms
        // computed end < start and every list showed 0ms for a live job, with a
        // row that claimed to be both running and finished.
        let _ = sh.state.db.bg_update(
            &handle.id,
            Some("running"),
            Some(None),
            None,
            Some(&now()),
            None,
            Some(""),
            None,
            None,
            None,
        );
        input = next;
    }
    lock_handles().remove(&handle.id);
}

fn wait_for_input(ctl: &AgentCtl, secs: u64) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut queue = ctl.queue.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(v) = queue.pop_front() {
            return Some(v);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return None;
        }
        let (guard, _) = ctl
            .cv
            .wait_timeout(queue, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        queue = guard;
    }
}

// ---------------------------------------------------------------------------
// bg_read
// ---------------------------------------------------------------------------

fn bg_read(sh: &JobShared, args: serde_json::Value) -> anyhow::Result<String> {
    let job_id = args
        .get("job_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if job_id.is_empty() {
        anyhow::bail!("bg_read: 'job_id' is required");
    }
    let offset = as_u64(args.get("offset")).unwrap_or(0);
    let wait_ms = as_u64(args.get("wait_ms")).unwrap_or(0).min(WAIT_MAX_MS);

    let Some(mut row) = sh.state.db.bg_get(&job_id)? else {
        anyhow::bail!("bg_read: job {job_id} not found");
    };
    if row.session_id != owning_session(sh) {
        anyhow::bail!("bg_read: job {job_id} belongs to another session");
    }

    // Wait only when there is nothing new to read AND the job is still going.
    if wait_ms > 0 {
        let start = std::time::Instant::now();
        loop {
            let eof = bytes_total(&row);
            if offset < eof || is_terminal(&row.status) {
                break;
            }
            if start.elapsed() >= std::time::Duration::from_millis(wait_ms) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            let Ok(Some(fresh)) = sh.state.db.bg_get(&job_id) else { break };
            row = fresh;
        }
    }

    let (tail, next_offset, eof, dropped) = read_slice(&row, offset)?;
    let _ = sh.state.db.bg_set_read_offset(&job_id, next_offset as i64);
    Ok(serde_json::json!({
        "job_id": row.id,
        "status": row.status,
        "exit_code": row.exit_code,
        "tail": tail,
        "next_offset": next_offset,
        // >0 only for capture=tail_only when the requested offset predates the
        // retained window: those bytes were discarded, not withheld.
        "dropped_prefix_bytes": dropped,
        "still_running": !is_terminal(&row.status),
        "bytes_total": eof,
        "summary": row.summary,
        "blocked_reason": row.blocked_reason,
    })
    .to_string())
}

/// Read `offset..` from the job's retained stream.
///
/// Slicing is a PURE function of `offset` (never of `read_offset`), so asking
/// for the same offset twice returns the same bytes. The result is cut at a
/// UTF-8 boundary; `next_offset` always advances past whole characters.
fn read_slice(row: &BgJobRow, offset: u64) -> anyhow::Result<(String, u64, u64, u64)> {
    let handle = get_handle(&row.id);
    let eof = handle.as_ref().map(|h| h.eof()).unwrap_or_else(|| bytes_total(row));

    // Memory captures (inline / tail_only).
    if let Some(h) = &handle {
        if let Some((buf, base)) = h.retained() {
            let start = offset.max(base).min(eof);
            // tail_only discards its head: say so instead of silently pretending
            // the stream began at `base`.
            let dropped = base.saturating_sub(offset);
            let rel = (start - base) as usize;
            let avail = buf.len().saturating_sub(rel);
            let take = avail.min(TAIL_MAX + 3);
            let n = utf8_prefix_len(&buf[rel..rel + take], TAIL_MAX);
            let mut tail = String::from_utf8_lossy(&buf[rel..rel + n]).to_string();
            if tail.is_empty() {
                // v3.0.6 (I-43): say when the capture had to degrade, so an
                // empty read is never mistaken for "no output".
                let note = h
                    .capture_note
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if !note.is_empty() {
                    tail = format!("[{note}]");
                }
            }
            return Ok((tail, start + n as u64, eof, dropped));
        }
    }

    // v3.0.6 (I-46): an output file that cannot be read is a FACT to report, not
    // an empty stream. Answering an empty tail while bytes_total > 0 told the
    // model "this job printed nothing", so it concluded the work had no output
    // instead of looking for the file.
    let unreadable = |path: Option<&std::path::Path>| -> (String, u64, u64, u64) {
        let clamped = offset.min(eof);
        let where_ = path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(no output path recorded)".to_string());
        let mut note = format!(
            "[output file unreadable: {where_}; the job had produced {eof} bytes. The file may have been cleaned up, or a disk write failed.]"
        );
        if let Some(h) = &handle {
            let extra = h
                .capture_note
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !extra.is_empty() {
                note.push_str(&format!("\n[{extra}]"));
            }
        }
        (note, clamped, eof, 0)
    };

    // File capture (also the fallback for a `lost` job whose process is gone).
    let Some(path) = row.output_path.as_deref().map(PathBuf::from) else {
        return Ok(unreadable(None));
    };
    let Ok(mut f) = std::fs::File::open(&path) else {
        return Ok(unreadable(Some(&path)));
    };
    let file_len = f.metadata().map(|m| m.len()).unwrap_or(eof);
    let eof = eof.max(file_len);
    let start = offset.min(eof);
    if start >= eof {
        return Ok((String::new(), eof, eof, 0));
    }
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; TAIL_MAX + 3];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    let cut = utf8_prefix_len(&buf, TAIL_MAX);
    let tail = String::from_utf8_lossy(&buf[..cut]).to_string();
    Ok((tail, start + cut as u64, eof, 0))
}

/// The largest prefix length <= `max` that ends on a UTF-8 character boundary.
///
/// `bytes` may hold up to 3 extra bytes past `max` so a 4-byte character that
/// straddles the limit can still be returned whole instead of stalling.
fn utf8_prefix_len(bytes: &[u8], max: usize) -> usize {
    let limit = max.min(bytes.len());
    if limit == 0 {
        return 0;
    }
    match std::str::from_utf8(&bytes[..limit]) {
        Ok(_) => limit,
        Err(e) => {
            let valid = e.valid_up_to();
            if valid > 0 {
                return valid;
            }
            // The very first character straddles `limit`: return it whole when
            // we actually have its remaining bytes.
            let need = utf8_char_len(bytes[0]);
            if need <= bytes.len() {
                need
            } else {
                0
            }
        }
    }
}

fn utf8_char_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else if first >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// bg_append
// ---------------------------------------------------------------------------

fn bg_append(sh: &JobShared, args: serde_json::Value) -> anyhow::Result<String> {
    let job_id = args
        .get("job_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if job_id.is_empty() {
        anyhow::bail!("bg_append: 'job_id' is required");
    }
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let Some(content) = content else {
        anyhow::bail!("bg_append: 'content' is required");
    };

    let Some(row) = sh.state.db.bg_get(&job_id)? else {
        anyhow::bail!("bg_append: job {job_id} not found");
    };
    if row.session_id != owning_session(sh) {
        anyhow::bail!("bg_append: job {job_id} belongs to another session");
    }

    match row.kind.as_str() {
        "reminder" => anyhow::bail!("bg_append: a reminder job does not accept input"),
        "proc" => {
            if is_terminal(&row.status) {
                anyhow::bail!("bg_append: job {job_id} has already ended ({})", row.status);
            }
            match close_core::process_registry::write_stdin_for_task(&format!("bgjob:{job_id}"), &content) {
                Ok(()) => Ok(serde_json::json!({
                    "job_id": job_id,
                    "outcome": "steered",
                    "note": "written to the running process's stdin"
                })
                .to_string()),
                Err(e) => anyhow::bail!("bg_append: stdin closed ({e})"),
            }
        }
        "agent" => {
            let Some(handle) = get_handle(&job_id) else {
                if row.status == "succeeded" {
                    anyhow::bail!("bg_append: job closed after 10m idle");
                }
                anyhow::bail!("bg_append: job {job_id} has already ended ({})", row.status);
            };
            let Some(ctl) = handle.agent.as_ref() else {
                anyhow::bail!("bg_append: job {job_id} has no agent control block");
            };
            if ctl.closed.load(Ordering::Relaxed) {
                anyhow::bail!("bg_append: job closed after 10m idle");
            }
            let mut last = ctl.last_input.lock().unwrap_or_else(|e| e.into_inner());
            if last.as_deref() == Some(content.as_str()) {
                return Ok(serde_json::json!({
                    "job_id": job_id,
                    "outcome": "duplicate",
                    "note": "the current round already received this exact text"
                })
                .to_string());
            }
            *last = Some(content.clone());
            drop(last);
            let running = ctl.round_running.load(Ordering::Relaxed);
            ctl.queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(content);
            ctl.cv.notify_all();
            Ok(serde_json::json!({
                "job_id": job_id,
                "outcome": if running { "steered" } else { "activated" },
                "note": if running {
                    "queued for this round's next boundary"
                } else {
                    "started a new round on the idle agent thread"
                }
            })
            .to_string())
        }
        other => anyhow::bail!("bg_append: unknown job kind {other}"),
    }
}

// ---------------------------------------------------------------------------
// bg_stop
// ---------------------------------------------------------------------------

fn bg_stop(sh: &JobShared, args: serde_json::Value) -> anyhow::Result<String> {
    let job_id = args
        .get("job_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if job_id.is_empty() {
        anyhow::bail!("bg_stop: 'job_id' is required");
    }
    let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);

    let Some(row) = sh.state.db.bg_get(&job_id)? else {
        anyhow::bail!("bg_stop: job {job_id} not found");
    };
    if row.session_id != owning_session(sh) {
        anyhow::bail!("bg_stop: job {job_id} belongs to another session");
    }
    if is_terminal(&row.status) {
        // v3.0.6 (I-46): a finished job can still own a live idle thread (it
        // waits up to 10 minutes for a re-activation) and that handle is not
        // counted against the concurrency cap. Stopping such a job now closes
        // the waiter instead of answering "nothing to stop" and leaking it.
        // v3.1.2 (audit P2 #17): ONLY an agent control block has an idle
        // waiter thread. A finished proc job may keep its handle for the
        // in-memory output — reporting that as a "closed idle waiter" was false.
        let closed_waiter = match get_handle(&job_id) {
            Some(h) if h.agent.is_some() => {
                h.cancel.store(true, Ordering::Relaxed);
                if let Some(ctl) = h.agent.as_ref() {
                    ctl.closed.store(true, Ordering::Relaxed);
                    ctl.cv.notify_all();
                }
                true
            }
            _ => false,
        };
        return Ok(serde_json::json!({
            "job_id": job_id,
            "status": row.status,
            "killed_pids": Vec::<u32>::new(),
            "closed_idle_waiter": closed_waiter,
            "note": if closed_waiter {
                "job already finished; its idle waiter thread is now closed"
            } else {
                "job already finished; nothing to stop"
            }
        })
        .to_string());
    }

    // v3.0.11 (audit C3): transition to "stopping" CONDITIONALLY. If a runner
    // finished (or another terminal status landed) between the read above and
    // here, do not overwrite it — report what actually won and release any idle
    // waiter instead.
    let moved = sh
        .state
        .db
        .bg_set_stopping_if_active(&job_id)
        .map_err(|e| anyhow::anyhow!("bg_stop: could not mark job stopping: {e}"))?;
    if !moved {
        let current = sh.state.db.bg_get(&job_id)?.unwrap_or(row);
        // v3.1.2 (audit P2 #17): ONLY an agent control block has an idle
        // waiter thread. A finished proc job may keep its handle for the
        // in-memory output — reporting that as a "closed idle waiter" was false.
        let closed_waiter = match get_handle(&job_id) {
            Some(h) if h.agent.is_some() => {
                h.cancel.store(true, Ordering::Relaxed);
                if let Some(ctl) = h.agent.as_ref() {
                    ctl.closed.store(true, Ordering::Relaxed);
                    ctl.cv.notify_all();
                }
                true
            }
            _ => false,
        };
        return Ok(serde_json::json!({
            "job_id": job_id,
            "status": current.status,
            "killed_pids": Vec::<u32>::new(),
            "closed_idle_waiter": closed_waiter,
            "note": if closed_waiter {
                "job already finished; its idle waiter thread is now closed"
            } else {
                "job already finished; nothing to stop"
            }
        })
        .to_string());
    }

    let task_id = format!("bgjob:{job_id}");
    let handle = get_handle(&job_id);

    // Cancel token: the runner's tools poll it (bg scope: ONLY this token).
    if let Some(h) = &handle {
        h.cancel.store(true, Ordering::Relaxed);
        if let Some(ctl) = h.agent.as_ref() {
            ctl.closed.store(true, Ordering::Relaxed);
            ctl.cv.notify_all();
        }
    }
    close_core::process_registry::request_cancel_task(&task_id);

    // SIGTERM first, then (only with force) the hard kill. Always scoped to
    // this job's own task id — never kill_processes_for_task on anything else.
    let pids = close_core::process_registry::pids_for_task(&task_id);
    for pid in &pids {
        sigterm_pid(*pid);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if close_core::process_registry::pids_for_task(&task_id).is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut still: Vec<u32> = close_core::process_registry::pids_for_task(&task_id);
    let mut forced_kill = false;
    if !still.is_empty() && force {
        forced_kill = true;
        for pid in &still {
            close_core::process_registry::kill_process_tree(*pid);
        }
        close_core::process_registry::kill_processes_for_task(&task_id);
        // Give the runner a moment to reap the killed tree so "canceled" is
        // only written once the processes are actually gone.
        let kill_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < kill_deadline {
            if close_core::process_registry::pids_for_task(&task_id).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        still = close_core::process_registry::pids_for_task(&task_id);
    }

    close_core::process_registry::close_stdin_for_task(&task_id);
    // v3.1.2 (audit P2 #17): "canceled" means the job is really stopped.
    // A SIGTERM-ignoring process without force=true (or an unkillable tree)
    // leaves the durable row in "stopping" — visible and still force-stoppable,
    // never a false "canceled" with a live process behind it.
    // v3.0.11 (audit C3): the final canceled write is conditional too. If the
    // runner reached a terminal status while we were signalling, that status
    // stays — a completed job is never rewritten as canceled.
    let confirmed_stopped = still.is_empty();
    let marked = if confirmed_stopped {
        sh.state
            .db
            .bg_set_canceled_if_active(&job_id, &now(), Some("stopped by bg_stop"))
            .unwrap_or(false)
    } else {
        false
    };
    let final_status = if marked {
        "canceled".to_string()
    } else {
        sh.state
            .db
            .bg_get(&job_id)?
            .map(|r| r.status)
            .unwrap_or_else(|| {
                if confirmed_stopped { "canceled" } else { "stopping" }.to_string()
            })
    };
    if marked {
        if let Some(h) = &handle {
            if !h.keeps_after_finish() {
                lock_handles().remove(&job_id);
            }
        } else {
            lock_handles().remove(&job_id);
        }
        // A stopped job does not wake the model: the caller is the model.
        let _ = sh.state.db.bg_claim_notification(&job_id, &now());
    } else if is_terminal(&final_status) {
        // The runner won the race. Release its idle waiter (if any) and leave
        // the notification bookkeeping to the winner.
        if let Some(h) = &handle {
            if h.agent.is_some() {
                h.cancel.store(true, Ordering::Relaxed);
                if let Some(ctl) = h.agent.as_ref() {
                    ctl.closed.store(true, Ordering::Relaxed);
                    ctl.cv.notify_all();
                }
            }
            if !h.keeps_after_finish() {
                lock_handles().remove(&job_id);
            }
        }
    }
    // else: still stopping with live processes — keep the handle and the
    // notification slot; a later bg_stop force=true can finish the job.
    let note = if !confirmed_stopped {
        if force {
            "process tree still present after kill; job left in stopping"
        } else {
            "SIGTERM did not stop it in 2s; job left in stopping (pass force=true to kill the tree)"
        }
        .to_string()
    } else if !marked {
        format!("job already finished as {final_status}; the late stop did not overwrite it")
    } else if forced_kill {
        "SIGTERM did not stop it in 2s; process tree killed".to_string()
    } else {
        "SIGTERM stopped the job's process tree".to_string()
    };

    Ok(serde_json::json!({
        "job_id": job_id,
        "status": final_status,
        "killed_pids": pids,
        "note": note
    })
    .to_string())
}

#[cfg(unix)]
fn sigterm_pid(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &format!("-{pid}"), &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(windows)]
fn sigterm_pid(pid: u32) {
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/T", "/PID", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    close_core::util::hide_console(&mut cmd);
    let _ = cmd.status();
}

// ---------------------------------------------------------------------------
// bg_list
// ---------------------------------------------------------------------------

fn bg_list(sh: &JobShared, args: serde_json::Value) -> anyhow::Result<String> {
    let status = args
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(s) = &status {
        if !matches!(
            s.as_str(),
            "queued" | "running" | "stopping" | "succeeded" | "failed" | "timed_out" | "canceled" | "blocked" | "lost"
        ) {
            anyhow::bail!(
                "bg_list: 'status' must be one of queued|running|stopping|succeeded|failed|timed_out|canceled|blocked|lost"
            );
        }
    }
    let session = owning_session(sh);
    let rows = sh.state.db.bg_list(&session, status.as_deref())?;
    let jobs: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "kind": r.kind,
                "tool": r.tool,
                "what": job_what(r),
                "status": r.status,
                "exit_code": r.exit_code,
                "started_at": r.started_at,
                "ended_at": r.ended_at,
                "elapsed_ms": elapsed_ms(r),
                "bytes_total": bytes_total(r),
                "summary": r.summary,
            })
        })
        .collect();
    let active = sh.state.db.bg_active_count(&session)?;
    Ok(serde_json::json!({
        "jobs": jobs,
        "active_jobs": active,
        "job_limit": close_core::tools::spawn_agent::subagent_cap(),
    })
    .to_string())
}

// ---------------------------------------------------------------------------
// API support (`GET /api/jobs`)
// ---------------------------------------------------------------------------

/// v1.0.123 (review P2): periodic orphan reconciliation.
///
/// A job row can say `running` while its runner thread no longer exists (a
/// panic, an OOM, a thread that died with a sub-process). `Db::init` only
/// catches the restart case; the watchdog calls this every 5s so a live process
/// cannot keep a dead job "running" forever.
///
/// A row is reaped only when ALL of these hold: active status, no live handle,
/// and its age exceeds twice its own deadline (or one hour when it has none).
/// Returns how many rows were converged.
pub fn reconcile_orphans(state: &Arc<ServerState>) -> usize {
    let Ok(rows) = state.db.bg_active_rows() else {
        return 0;
    };
    let mut n = 0usize;
    for row in rows {
        if get_handle(&row.id).is_some() {
            continue;
        }
        if elapsed_ms(&row) < orphan_threshold_ms(&row) {
            continue;
        }
        let _ = state.db.bg_mark_lost(&row.id, &now());
        let _ = reap_and_notify(state, &row.id);
        n += 1;
    }
    n
}

/// 2× the job's own deadline (min 60s), or 1h when no deadline was set.
fn orphan_threshold_ms(row: &BgJobRow) -> u64 {
    let start = chrono::DateTime::parse_from_rfc3339(&row.started_at)
        .ok()
        .map(|d| d.timestamp_millis());
    let deadline = row
        .deadline_at
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis());
    match (start, deadline) {
        (Some(s), Some(d)) if d >= s => (((d - s) as u64).saturating_mul(2)).max(60_000),
        _ => 3_600_000,
    }
}

/// One row for the UI panel: metadata only, never output.
pub fn api_jobs(state: &Arc<ServerState>, session: &str) -> serde_json::Value {
    let rows = state.db.bg_list(session, None).unwrap_or_default();
    let jobs: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "kind": r.kind,
                "tool": r.tool,
                "what": job_what(r),
                "status": r.status,
                "exit_code": r.exit_code,
                "elapsed_ms": elapsed_ms(r),
                "bytes_total": bytes_total(r),
                "summary": r.summary,
            })
        })
        .collect();
    let active = state.db.bg_active_count(session).unwrap_or(0);
    serde_json::json!({
        "ok": true,
        "active_jobs": active,
        "job_limit": close_core::tools::spawn_agent::subagent_cap(),
        "jobs": jobs,
    })
}

// === v311_gui6p1 jobs terminal-race tests ===
#[cfg(test)]
mod v311_gui6p1_race_tests {
    use super::*;
    use crate::db::{BgJobInsert, Db};
    use crate::events::AgentEvent;
    use crate::state::ServerState;
    use std::path::Path;
    use std::time::Duration;

    fn make_state(db_path: &Path) -> Arc<ServerState> {
        let db = Db::open_at(&db_path.to_path_buf()).unwrap();
        let (event_tx, _) = tokio::sync::broadcast::channel::<AgentEvent>(16);
        let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
        let state = Arc::new(ServerState::new_with_db_and_token(
            event_tx,
            command_tx,
            db,
            "race-token".to_string(),
        ));
        state
            .db
            .create_session("s1", "Race", "2026-01-01T00:00:00Z")
            .unwrap();
        state.set_active_session("s1".to_string());
        state
    }

    fn insert_running_job(state: &Arc<ServerState>, id: &str) {
        state
            .db
            .bg_insert_job(
                &BgJobInsert {
                    id: id.to_string(),
                    session_id: "s1".to_string(),
                    task_id: Some(format!("bgjob:{id}")),
                    parent_job_id: None,
                    depth: 0,
                    kind: "proc".to_string(),
                    tool: Some("run_shell".to_string()),
                    args_json: Some("{}".to_string()),
                    prompt: None,
                    started_at: now(),
                    deadline_at: None,
                    on_finish: "silent".to_string(),
                    on_deadline: "report".to_string(),
                    wake_prompt: None,
                    output_path: None,
                    read_only: false,
                    cwd: Some(".".to_string()),
                },
                None,
            )
            .unwrap();
        assert!(state.db.bg_mark_running(id, &now()).unwrap());
    }

    fn handle_for(id: &str) -> JobHandle {
        JobHandle {
            id: id.to_string(),
            session_id: "s1".to_string(),
            task_id: format!("bgjob:{id}"),
            kind: "proc".to_string(),
            tool: Some("run_shell".to_string()),
            cancel: Arc::new(AtomicBool::new(false)),
            deadline_fired: AtomicBool::new(false),
            capture: Mutex::new(Capture::FileTail),
            buffer: Mutex::new(Vec::new()),
            log_path: None,
            capture_note: Mutex::new(String::new()),
            bytes: AtomicU64::new(0),
            agent: None,
        }
    }

    /// Audit C3 (runner side): finish_job used to read the current status and
    /// then run an UNCONDITIONAL UPDATE. If another connection committed a
    /// terminal status (here: canceled) between the read and the write,
    /// finish_job overwrote it with "succeeded" and woke the model. The
    /// conditional UPDATE must see the committed canceled row and lose.
    #[test]
    fn finish_job_cannot_overwrite_a_terminal_status_committed_in_the_gap() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("race-finish.db");
        let state = make_state(&db_path);
        let id = format!("bg-{}", uuid::Uuid::new_v4());
        insert_running_job(&state, &id);

        // Hold the write lock while a terminal "canceled" is pending, so
        // finish_job's read sees "running" and its UPDATE has to wait.
        let blocker = rusqlite::Connection::open(&db_path).unwrap();
        blocker
            .busy_timeout(Duration::from_secs(5))
            .unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        blocker
            .execute(
                "UPDATE bg_jobs SET status='canceled', ended_at=?1 WHERE id=?2",
                rusqlite::params!["2026-01-01T00:00:01Z", id],
            )
            .unwrap();

        let st2 = state.clone();
        let id2 = id.clone();
        let join = std::thread::spawn(move || {
            let h2 = handle_for(&id2);
            finish_job(&st2, &h2, "succeeded", Some(0), Some("late success"))
        });
        std::thread::sleep(Duration::from_millis(200));
        blocker.execute_batch("COMMIT").unwrap();
        let won = join.join().unwrap();

        let row = state.db.bg_get(&id).unwrap().unwrap();
        assert_eq!(
            row.status, "canceled",
            "finish_job must not overwrite the terminal status that won the race"
        );
        assert!(!won, "finish_job must report that it did not win");
    }

    /// v3.1.1: bg_stop(force=false) on a process that has not exited inside its
    /// 2s wait leaves the row in "stopping" and RETURNS. The runner is then the
    /// only writer left; its terminal write used to be refused because the CAS
    /// excluded "stopping", so the job stayed "stopping" forever (no completion
    /// wake, still counted against the concurrency cap).
    #[test]
    fn a_late_runner_terminal_write_finalizes_a_job_left_stopping_by_bg_stop() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stopping-late.db");
        let state = make_state(&db_path);
        let id = format!("bg-{}", uuid::Uuid::new_v4());
        insert_running_job(&state, &id);
        assert!(
            state.db.bg_set_stopping_if_active(&id).unwrap(),
            "bg_stop's conditional move to stopping must succeed"
        );
        assert_eq!(state.db.bg_get(&id).unwrap().unwrap().status, "stopping");

        let h = handle_for(&id);
        let won = finish_job(&state, &h, "canceled", None, Some("cancelled"));
        assert!(won, "the runner must be able to finalize a stopping job");
        let row = state.db.bg_get(&id).unwrap().unwrap();
        assert_eq!(
            row.status, "canceled",
            "a job left in stopping by bg_stop must not stay non-terminal after the runner exits"
        );
        assert!(row.ended_at.is_some(), "a terminal job must carry ended_at: {row:?}");
    }

    /// Audit C3 (stop side): bg_stop used to read "running", then write
    /// "stopping" and "canceled" unconditionally. If the runner committed
    /// "succeeded" in between, the completed job was rewritten as canceled.
    #[test]
    fn bg_stop_cannot_overwrite_a_job_that_finished_in_the_gap() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("race-stop.db");
        let state = make_state(&db_path);
        let id = format!("bg-{}", uuid::Uuid::new_v4());
        insert_running_job(&state, &id);
        let sh = JobShared {
            state: state.clone(),
            tools: Arc::new(parking_lot::RwLock::new(ToolRegistry::new())),
            providers: Arc::new(ProviderRegistry::new()),
        };

        let blocker = rusqlite::Connection::open(&db_path).unwrap();
        blocker
            .busy_timeout(Duration::from_secs(5))
            .unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        blocker
            .execute(
                "UPDATE bg_jobs SET status='succeeded', ended_at=?1 WHERE id=?2",
                rusqlite::params!["2026-01-01T00:00:01Z", id],
            )
            .unwrap();

        let sh2 = sh.clone();
        let id2 = id.clone();
        let join = std::thread::spawn(move || {
            bg_stop(&sh2, serde_json::json!({ "job_id": id2 })).map(|s| s.to_string())
        });
        std::thread::sleep(Duration::from_millis(200));
        blocker.execute_batch("COMMIT").unwrap();
        let res = join.join().unwrap().expect("bg_stop returns");
        let json: serde_json::Value = serde_json::from_str(&res).unwrap();

        let row = state.db.bg_get(&id).unwrap().unwrap();
        assert_eq!(
            row.status, "succeeded",
            "bg_stop must not overwrite a job that finished in the gap"
        );
        assert_eq!(json["status"], "succeeded", "response: {json}");
    }

    /// v3.1.2 (audit P2 #16): a failing bg_jobs lookup was treated as "this
    /// handle is terminal" (unwrap_or(true)), so pruning could drop the live
    /// handle of a still-running job. A failed lookup must keep the handle.
    #[test]
    fn prune_terminal_handles_keeps_handles_when_the_lookup_fails() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("prune.db");
        let state = make_state(&db_path);
        let mut ids = Vec::new();
        for i in 0..130 {
            let id = format!("prune-{i}");
            insert_running_job(&state, &id);
            lock_handles().insert(id.clone(), Arc::new(handle_for(&id)));
            ids.push(id);
        }
        // Make the status lookup fail (schema drift / damaged file).
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("DROP TABLE bg_jobs").unwrap();
        drop(conn);

        prune_terminal_handles(&state);
        let survived = ids
            .iter()
            .filter(|id| lock_handles().contains_key(*id))
            .count();
        for id in &ids {
            lock_handles().remove(id);
        }
        assert_eq!(
            survived,
            ids.len(),
            "a failed status lookup must never prune a live job handle"
        );
    }
}
