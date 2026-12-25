//! Persistent, owner-isolated terminal sessions (the close-core counterpart of
//! reference packages/terminal + terminal-bash).
//!
//! Each session is a long-lived shell process with piped stdio: stdin stays
//! open across tool calls, stdout/stderr are drained by reader threads into a
//! bounded, ANSI-stripped scrollback buffer. That preserves shell state (cwd,
//! variables, REPL position) across calls on every platform without a platform
//! exclusive dependency. When the backend shell emits our prompt marker, a send
//! settles with waitReason stdin_read as soon as the marker returns; otherwise
//! output silence settles it as inferred_idle.
//!
//! Sessions are keyed by id and scoped to an owner string (the calling
//! agent/session), exactly like reference TerminalSessionService: another owner sees
//! FOREIGN_SESSION instead of the session.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Max bytes retained in one session's scrollback.
pub const MAX_SCROLLBACK_BYTES: usize = 512 * 1024;
/// Default line count returned by terminal_read.
pub const DEFAULT_READ_LINES: usize = 500;
const MAX_READ_LINES: usize = 2_000;
const IDLE_MS: u64 = 120;

/// Top-level process status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalStatus {
    Running,
    Exited {
        exit_code: Option<i32>,
        signal: Option<String>,
    },
}

impl TerminalStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, TerminalStatus::Running)
    }
    pub fn line(&self) -> String {
        match self {
            TerminalStatus::Running => "running".to_string(),
            TerminalStatus::Exited { exit_code, signal } => format!(
                "exited code={} signal={}",
                exit_code.map(|c| c.to_string()).unwrap_or_else(|| "null".to_string()),
                signal.clone().unwrap_or_else(|| "null".to_string())
            ),
        }
    }
}

/// Owner-visible summary of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub session_id: String,
    pub name: Option<String>,
    pub type_: String,
    pub pid: Option<u32>,
    pub status: TerminalStatus,
    pub control: Option<String>,
}

/// Result of terminal_open.
#[derive(Debug, Clone)]
pub struct TerminalSpawnResult {
    pub snapshot: TerminalSnapshot,
    pub motd: String,
}

/// Why a send returned control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    StdinRead,
    InferredIdle,
    Timeout,
    SessionExit,
}

impl WaitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            WaitReason::StdinRead => "stdin_read",
            WaitReason::InferredIdle => "inferred_idle",
            WaitReason::Timeout => "timeout",
            WaitReason::SessionExit => "session_exit",
        }
    }
}

/// Result of one foreground send.
#[derive(Debug, Clone)]
pub struct SendResult {
    pub viewport: String,
    pub wait_reason: WaitReason,
    pub session_status: TerminalStatus,
    pub truncated: bool,
}

/// Result of terminal_read.
#[derive(Debug, Clone)]
pub struct ReadResult {
    pub text: String,
    pub total_lines: usize,
    pub line_begin: usize,
    pub line_end: usize,
    pub truncated: bool,
}

/// Allowed signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalSignal {
    SIGINT,
    SIGTERM,
    SIGKILL,
    SIGTSTP,
    SIGHUP,
}

impl TerminalSignal {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "SIGINT" => Some(Self::SIGINT),
            "SIGTERM" => Some(Self::SIGTERM),
            "SIGKILL" => Some(Self::SIGKILL),
            "SIGTSTP" => Some(Self::SIGTSTP),
            "SIGHUP" => Some(Self::SIGHUP),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SIGINT => "SIGINT",
            Self::SIGTERM => "SIGTERM",
            Self::SIGKILL => "SIGKILL",
            Self::SIGTSTP => "SIGTSTP",
            Self::SIGHUP => "SIGHUP",
        }
    }
}

/// Typed terminal failure with a stable code.
#[derive(Debug, Clone, thiserror::Error)]
pub enum TerminalError {
    #[error("no terminal backend registered for {0} (available: shell)")]
    NoBackend(String),
    #[error("terminal session name {0} already exists for this owner")]
    DuplicateName(String),
    #[error("unknown terminal session {0}")]
    NoSession(String),
    #[error("terminal session {0} belongs to another agent")]
    ForeignSession(String),
    #[error("terminal session {0} already has an active send")]
    SendActive(String),
    #[error("terminal session {0} is closing")]
    SessionClosing(String),
    #[error("sessionId must be a non-empty string")]
    EmptySessionId,
    #[error("terminal backend type must be non-empty")]
    EmptyType,
    #[error("terminal session name must be non-empty")]
    EmptyName,
    #[error("terminal startup failed: {0}")]
    Startup(String),
    #[error("terminal working directory is not usable: {0}")]
    Cwd(String),
    #[error("terminal spawn failed: {0}")]
    Spawn(String),
    #[error("signal {0} is not supported on this platform")]
    SignalUnsupported(String),
    #[error("SIGKILL is not delivered to a terminal shell; use terminal_close")]
    SigkillRejected,
    #[error("no such session for this owner: {0}")]
    CheckFailed(String),
}

impl TerminalError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoBackend(_) => "NO_BACKEND",
            Self::DuplicateName(_) => "DUPLICATE_NAME",
            Self::NoSession(_) => "NO_SESSION",
            Self::ForeignSession(_) => "FOREIGN_SESSION",
            Self::SendActive(_) => "SEND_ACTIVE",
            Self::SessionClosing(_) => "SESSION_CLOSING",
            Self::EmptySessionId => "INVALID_SESSION_ID",
            Self::EmptyType => "INVALID_TYPE",
            Self::EmptyName => "INVALID_NAME",
            Self::Startup(_) => "STARTUP_FAILED",
            Self::Cwd(_) => "INVALID_CWD",
            Self::Spawn(_) => "SPAWN_FAILED",
            Self::SignalUnsupported(_) => "SIGNAL_UNSUPPORTED",
            Self::SigkillRejected => "SIGKILL_REJECTED",
            Self::CheckFailed(_) => "CHECK_FAILED",
        }
    }
}

struct OutBuf {
    text: String,
    dropped: bool,
    version: u64,
}

impl OutBuf {
    fn new() -> Self {
        Self { text: String::new(), dropped: false, version: 0 }
    }
    fn append(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.text.push_str(chunk);
        if self.text.len() > MAX_SCROLLBACK_BYTES {
            let excess = self.text.len() - MAX_SCROLLBACK_BYTES;
            let mut cut = excess;
            while cut < self.text.len() && !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.dropped = true;
        }
        self.version = self.version.wrapping_add(1);
    }
}
struct Session {
    id: String,
    owner: String,
    name: Option<String>,
    type_: String,
    pid: u32,
    marker: String,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    out: Arc<Mutex<OutBuf>>,
    exited: AtomicBool,
    exit_info: Mutex<Option<(Option<i32>, Option<String>)>>,
    closing: Mutex<bool>,
    send_lock: Mutex<()>,
}

impl Session {
    fn try_refresh_exit(&self) {
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(Some(status)) = child.try_wait() {
            let code = status.code();
            #[cfg(unix)]
            let sig = {
                use std::os::unix::process::ExitStatusExt;
                status.signal().map(signal_name)
            };
            #[cfg(not(unix))]
            let sig: Option<String> = None;
            let mut info = self.exit_info.lock().unwrap_or_else(|e| e.into_inner());
            if info.is_none() {
                *info = Some((code, sig));
            }
            drop(info);
            drop(child);
            self.exited.store(true, Ordering::SeqCst);
        }
    }

    fn status(&self) -> TerminalStatus {
        self.try_refresh_exit();
        if self.exited.load(Ordering::SeqCst) {
            let info = self.exit_info.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let (exit_code, signal) = info.unwrap_or((None, None));
            TerminalStatus::Exited { exit_code, signal }
        } else {
            TerminalStatus::Running
        }
    }

    fn snapshot(&self) -> TerminalSnapshot {
        TerminalSnapshot {
            session_id: self.id.clone(),
            name: self.name.clone(),
            type_: self.type_.clone(),
            pid: Some(self.pid),
            status: self.status(),
            control: Some("agent".to_string()),
        }
    }

    fn strip_marker(&self, text: &str) -> String {
        if self.marker.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.marker, "")
        }
    }

    fn scrollback(&self) -> (String, bool) {
        let out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        (self.strip_marker(&out.text), out.dropped)
    }

    fn send_inner(
        &self,
        text: &str,
        submit: bool,
        timeout: Duration,
        progress: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<SendResult, TerminalError> {
        if *self.closing.lock().unwrap_or_else(|e| e.into_inner()) {
            return Err(TerminalError::SessionClosing(self.id.clone()));
        }
        let _send_guard = self
            .send_lock
            .try_lock()
            .map_err(|_| TerminalError::SendActive(self.id.clone()))?;
        self.try_refresh_exit();
        if self.exited.load(Ordering::SeqCst) {
            return Ok(SendResult {
                viewport: String::new(),
                wait_reason: WaitReason::SessionExit,
                session_status: self.status(),
                truncated: false,
            });
        }
        let (start_len, had_drop_at_start) = {
            let out = self.out.lock().unwrap_or_else(|e| e.into_inner());
            (out.text.len(), out.dropped)
        };
        {
            let mut stdin_guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
            let Some(stdin) = stdin_guard.as_mut() else {
                return Err(TerminalError::Startup("session stdin is closed".to_string()));
            };
            let mut payload = String::with_capacity(text.len() + 1);
            payload.push_str(text);
            if submit {
                payload.push('\n');
            }
            stdin
                .write_all(payload.as_bytes())
                .and_then(|_| stdin.flush())
                .map_err(|e| TerminalError::Startup(format!("stdin write failed: {e}")))?;
        }
        let started = Instant::now();
        let mut last_version: u64 = 0;
        let mut last_change = Instant::now();
        let mut progress_cursor = start_len;
        let reason = loop {
            self.try_refresh_exit();
            if self.exited.load(Ordering::SeqCst) {
                break WaitReason::SessionExit;
            }
            let (delta, version) = {
                let out = self.out.lock().unwrap_or_else(|e| e.into_inner());
                let delta = if start_len <= out.text.len() {
                    out.text[start_len..].to_string()
                } else {
                    out.text.clone()
                };
                (delta, out.version)
            };
            if let Some(cb) = progress {
                let (chunk, new_cursor) = {
                    let out = self.out.lock().unwrap_or_else(|e| e.into_inner());
                    if progress_cursor <= out.text.len() && progress_cursor >= start_len {
                        let mut end = out.text.len();
                        while end > progress_cursor && !out.text.is_char_boundary(end) {
                            end -= 1;
                        }
                        (out.text[progress_cursor..end].to_string(), end)
                    } else {
                        (String::new(), out.text.len())
                    }
                };
                progress_cursor = new_cursor;
                let visible = self.strip_marker(&chunk);
                if !visible.is_empty() {
                    cb(&visible);
                }
            }
            if !self.marker.is_empty() && delta.contains(&self.marker) {
                break WaitReason::StdinRead;
            }
            if version != last_version {
                last_version = version;
                last_change = Instant::now();
            } else if !delta.is_empty() && last_change.elapsed() >= Duration::from_millis(IDLE_MS) {
                break WaitReason::InferredIdle;
            } else if delta.is_empty() && started.elapsed() >= Duration::from_millis(IDLE_MS + 80) {
                break WaitReason::InferredIdle;
            }
            if started.elapsed() >= timeout {
                break WaitReason::Timeout;
            }
            std::thread::sleep(Duration::from_millis(12));
        };
        std::thread::sleep(Duration::from_millis(15));
        let (raw, dropped) = {
            let out = self.out.lock().unwrap_or_else(|e| e.into_inner());
            let delta = if start_len <= out.text.len() {
                out.text[start_len..].to_string()
            } else {
                out.text.clone()
            };
            (delta, out.dropped)
        };
        let mut viewport = self.strip_marker(&raw);
        viewport = viewport.replace("\r\n", "\n").replace('\r', "");
        let truncated = (dropped && !had_drop_at_start) || viewport.len() > 256 * 1024;
        if viewport.len() > 256 * 1024 {
            let mut cut = viewport.len() - 256 * 1024;
            while cut < viewport.len() && !viewport.is_char_boundary(cut) {
                cut += 1;
            }
            viewport = viewport[cut..].to_string();
        }
        Ok(SendResult {
            viewport,
            wait_reason: reason,
            session_status: self.status(),
            truncated,
        })
    }

    fn read_page(&self, offset: usize, count: usize) -> ReadResult {
        let (text, dropped) = self.scrollback();
        let lines: Vec<&str> = if text.is_empty() { Vec::new() } else { text.lines().collect() };
        let total = lines.len();
        let count = count.max(1).min(MAX_READ_LINES);
        let offset = offset.min(total);
        let end = total.saturating_sub(offset);
        let begin = end.saturating_sub(count);
        let returned = &lines[begin..end];
        let page = returned.join("\n");
        ReadResult {
            text: page,
            total_lines: total,
            line_begin: offset,
            line_end: offset + returned.len(),
            truncated: dropped || begin > 0,
        }
    }

    fn signal(&self, sig: TerminalSignal) -> Result<u32, TerminalError> {
        if sig == TerminalSignal::SIGKILL {
            return Err(TerminalError::SigkillRejected);
        }
        self.try_refresh_exit();
        if self.exited.load(Ordering::SeqCst) {
            return Ok(self.pid);
        }
        send_signal(self.pid, sig)?;
        Ok(self.pid)
    }

    fn close(&self) -> Result<(), TerminalError> {
        {
            let mut closing = self.closing.lock().unwrap_or_else(|e| e.into_inner());
            *closing = true;
        }
        crate::process_registry::kill_process_tree(self.pid);
        self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
        {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = child.kill();
            if let Ok(status) = child.wait() {
                let mut info = self.exit_info.lock().unwrap_or_else(|e| e.into_inner());
                if info.is_none() {
                    let code = status.code();
                    #[cfg(unix)]
                    let sig = {
                        use std::os::unix::process::ExitStatusExt;
                        status.signal().map(signal_name)
                    };
                    #[cfg(not(unix))]
                    let sig: Option<String> = None;
                    *info = Some((code, sig));
                }
            }
        }
        self.exited.store(true, Ordering::SeqCst);
        Ok(())
    }
}
pub struct TerminalManager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    reserved_names: Mutex<HashMap<String, Vec<String>>>,
    next_id: AtomicU64,
}

fn manager_slot() -> &'static TerminalManager {
    static MGR: OnceLock<TerminalManager> = OnceLock::new();
    MGR.get_or_init(|| TerminalManager {
        sessions: Mutex::new(HashMap::new()),
        reserved_names: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
    })
}

/// The process-wide terminal session registry.
pub fn manager() -> &'static TerminalManager {
    manager_slot()
}

fn send_timeout() -> Duration {
    let ms = std::env::var("CLOSE_TERMINAL_SEND_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 50)
        .unwrap_or(30_000);
    Duration::from_millis(ms)
}

fn startup_timeout() -> Duration {
    let ms = std::env::var("CLOSE_TERMINAL_STARTUP_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 50)
        .unwrap_or(4_000);
    Duration::from_millis(ms)
}

fn shell_program() -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        return (comspec, Vec::new());
    }
    #[cfg(not(windows))]
    {
        if Path::new("/bin/bash").exists() {
            return (
                "/bin/bash".to_string(),
                vec!["--noprofile".to_string(), "--norc".to_string(), "-i".to_string()],
            );
        }
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        (shell, vec!["-i".to_string()])
    }
}

fn marker_for(id: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("__CLOSE_READY_{}_{}__", id.replace('-', "_"), nanos % 1_000_000)
}

fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

fn signal_name(sig: i32) -> String {
    match sig {
        1 => "SIGHUP".to_string(),
        2 => "SIGINT".to_string(),
        9 => "SIGKILL".to_string(),
        15 => "SIGTERM".to_string(),
        20 => "SIGTSTP".to_string(),
        other => format!("SIG{other}"),
    }
}

#[cfg(unix)]
fn send_signal(pid: u32, sig: TerminalSignal) -> Result<(), TerminalError> {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let num: i32 = match sig {
        TerminalSignal::SIGHUP => 1,
        TerminalSignal::SIGINT => 2,
        TerminalSignal::SIGTERM => 15,
        TerminalSignal::SIGTSTP => 20,
        TerminalSignal::SIGKILL => 9,
    };
    let rc = unsafe { kill(-(pid as i32), num) };
    if rc == 0 {
        return Ok(());
    }
    let rc2 = unsafe { kill(pid as i32, num) };
    if rc2 == 0 {
        Ok(())
    } else {
        Err(TerminalError::SignalUnsupported(sig.as_str().to_string()))
    }
}

#[cfg(not(unix))]
fn send_signal(_pid: u32, sig: TerminalSignal) -> Result<(), TerminalError> {
    Err(TerminalError::SignalUnsupported(sig.as_str().to_string()))
}

/// Strip ANSI escape sequences and non-printable control characters from a
/// terminal byte chunk, keeping newlines and tabs intact.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            if matches!(chars.peek(), Some('\\')) {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\r' => {}
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

impl TerminalManager {
    /// Spawn one owner-scoped persistent shell session.
    pub fn spawn(
        &self,
        owner: &str,
        type_: &str,
        name: Option<&str>,
        cwd: &Path,
    ) -> Result<TerminalSpawnResult, TerminalError> {
        let type_trim = type_.trim();
        if type_trim.is_empty() {
            return Err(TerminalError::EmptyType);
        }
        if !matches!(type_trim, "shell" | "bash" | "sh" | "pwsh" | "powershell") {
            return Err(TerminalError::NoBackend(type_trim.to_string()));
        }
        if let Some(n) = name {
            if n.is_empty() {
                return Err(TerminalError::EmptyName);
            }
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if sessions
                .values()
                .any(|s| s.owner == owner && s.name.as_deref() == Some(n))
            {
                return Err(TerminalError::DuplicateName(n.to_string()));
            }
            let mut reserved = self.reserved_names.lock().unwrap_or_else(|e| e.into_inner());
            let list = reserved.entry(owner.to_string()).or_default();
            if list.iter().any(|x| x == n) {
                return Err(TerminalError::DuplicateName(n.to_string()));
            }
            list.push(n.to_string());
        }
        let result = self.spawn_inner(owner, type_trim, name, cwd);
        if let Some(n) = name {
            let mut reserved = self.reserved_names.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = reserved.get_mut(owner) {
                list.retain(|x| x != n);
            }
        }
        result
    }

    fn spawn_inner(
        &self,
        owner: &str,
        _type_: &str,
        name: Option<&str>,
        cwd: &Path,
    ) -> Result<TerminalSpawnResult, TerminalError> {
        if !cwd.is_dir() {
            return Err(TerminalError::Cwd(cwd.display().to_string()));
        }
        let id = format!("pty-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let marker = marker_for(&id);
        let (program, args) = shell_program();
        let policy = crate::sandbox::Policy::new(crate::sandbox::mode(), cwd);
        let mut cmd = match crate::sandbox::command(&policy, &program, &args) {
            Ok(c) => c,
            Err(e) => return Err(TerminalError::Spawn(e.to_string())),
        };
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_process_group(&mut cmd);
        cmd.env("TERM", "dumb")
            .env("PAGER", "cat")
            .env("GIT_PAGER", "cat")
            .env("BASH_SILENCE_DEPRECATION_WARNING", "1");
        #[cfg(windows)]
        {
            cmd.env("PROMPT", format!("{} ", marker));
        }
        #[cfg(not(windows))]
        {
            cmd.env("PS1", format!("{} ", marker));
            cmd.env("PROMPT_COMMAND", format!("PS1='{} '", marker));
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| TerminalError::Spawn(format!("{program}: {e}")))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();
        let out = Arc::new(Mutex::new(OutBuf::new()));
        if let Some(stdout) = stdout {
            spawn_reader(stdout, Arc::clone(&out));
        }
        if let Some(stderr) = stderr {
            spawn_reader(stderr, Arc::clone(&out));
        }
        let session = Arc::new(Session {
            id: id.clone(),
            owner: owner.to_string(),
            name: name.map(|s| s.to_string()),
            type_: "shell".to_string(),
            pid,
            marker,
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            out: Arc::clone(&out),
            exited: AtomicBool::new(false),
            exit_info: Mutex::new(None),
            closing: Mutex::new(false),
            send_lock: Mutex::new(()),
        });
        let started = Instant::now();
        let startup = startup_timeout();
        let mut last_len = 0usize;
        let mut quiet_since = Instant::now();
        loop {
            session.try_refresh_exit();
            if session.exited.load(Ordering::SeqCst) {
                return Err(TerminalError::Startup(
                    "shell exited during startup".to_string(),
                ));
            }
            let (text, _version) = {
                let o = out.lock().unwrap_or_else(|e| e.into_inner());
                (o.text.clone(), o.version)
            };
            if text.contains(&session.marker) {
                break;
            }
            if text.len() != last_len {
                last_len = text.len();
                quiet_since = Instant::now();
            } else if started.elapsed() >= Duration::from_millis(700)
                && quiet_since.elapsed() >= Duration::from_millis(120)
            {
                break;
            }
            if started.elapsed() >= startup {
                if text.is_empty() {
                    let _ = session.close();
                    return Err(TerminalError::Startup(
                        "shell did not reach readiness before startup timeout".to_string(),
                    ));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        let motd = session.strip_marker(&session.scrollback().0).trim().to_string();
        let snapshot = session.snapshot();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), session.clone());
        Ok(TerminalSpawnResult { snapshot, motd })
    }

    fn owned(&self, owner: &str, id: &str) -> Result<Arc<Session>, TerminalError> {
        if id.trim().is_empty() {
            return Err(TerminalError::EmptySessionId);
        }
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = sessions.get(id).cloned() else {
            return Err(TerminalError::NoSession(id.to_string()));
        };
        if session.owner != owner {
            return Err(TerminalError::ForeignSession(id.to_string()));
        }
        Ok(session)
    }

    /// Send text to a session and wait for a prompt/idle/timeout/exit.
    pub fn send(
        &self,
        owner: &str,
        id: &str,
        text: &str,
        submit: bool,
    ) -> Result<SendResult, TerminalError> {
        let session = self.owned(owner, id)?;
        session.send_inner(text, submit, send_timeout(), None)
    }

    /// Send with a streaming progress callback (background job output).
    pub fn send_with_progress(
        &self,
        owner: &str,
        id: &str,
        text: &str,
        submit: bool,
        timeout: Duration,
        progress: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<SendResult, TerminalError> {
        let session = self.owned(owner, id)?;
        session.send_inner(text, submit, timeout, Some(progress))
    }

    /// Read a bounded newest-relative page from retained scrollback.
    pub fn read(
        &self,
        owner: &str,
        id: &str,
        offset: Option<usize>,
        count: Option<usize>,
    ) -> Result<ReadResult, TerminalError> {
        let session = self.owned(owner, id)?;
        Ok(session.read_page(
            offset.unwrap_or(0),
            count.unwrap_or(DEFAULT_READ_LINES),
        ))
    }

    /// Deliver an allowed signal to the session's foreground process group.
    pub fn signal(
        &self,
        owner: &str,
        id: &str,
        sig: TerminalSignal,
    ) -> Result<u32, TerminalError> {
        let session = self.owned(owner, id)?;
        session.signal(sig)
    }

    /// Close one owned session and wait until its process tree is gone.
    pub fn close(&self, owner: &str, id: &str) -> Result<bool, TerminalError> {
        let session = self.owned(owner, id)?;
        let mut closing = session.closing.lock().unwrap_or_else(|e| e.into_inner());
        if *closing {
            return Ok(false);
        }
        *closing = true;
        drop(closing);
        session.close()?;
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        Ok(true)
    }

    /// Owner-visible snapshots in publication order (by numeric id).
    pub fn list(&self, owner: &str) -> Vec<TerminalSnapshot> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<Arc<Session>> = sessions
            .values()
            .filter(|s| s.owner == owner)
            .cloned()
            .collect();
        list.sort_by_key(|s| {
            s.id.rsplit('-')
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(u64::MAX)
        });
        list.iter().map(|s| s.snapshot()).collect()
    }

    /// Close every session of one owner (agent teardown).
    pub fn dispose_owner(&self, owner: &str) -> usize {
        let ids: Vec<String> = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions
                .values()
                .filter(|s| s.owner == owner)
                .map(|s| s.id.clone())
                .collect()
        };
        let mut closed = 0;
        for id in ids {
            if self.close(owner, &id).unwrap_or(false) {
                closed += 1;
            }
        }
        closed
    }

    /// Close every session in the process (test isolation / shutdown).
    pub fn dispose_all(&self) {
        let entries: Vec<(String, String)> = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.values().map(|s| (s.owner.clone(), s.id.clone())).collect()
        };
        for (owner, id) in entries {
            let _ = self.close(&owner, &id);
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(mut reader: R, out: Arc<Mutex<OutBuf>>) {
    let _ = std::thread::Builder::new().name("close-terminal-reader".to_string()).spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let sanitized = sanitize_terminal_text(&raw);
                    out.lock().unwrap_or_else(|e| e.into_inner()).append(&sanitized);
                }
                Err(_) => break,
            }
        }
    });
}

/// Start a background send as a core job; returns the job id immediately.
pub fn start_background_send(
    owner: &str,
    session_id: &str,
    text: &str,
    submit: bool,
) -> Result<String, TerminalError> {
    let _ = manager().owned(owner, session_id)?;
    let label = format!("{}: {}", session_id, if text.is_empty() { "(input)" } else { text });
    let owner = owner.to_string();
    let session_id = session_id.to_string();
    let text = text.to_string();
    let owner_for_job = owner.clone();
    let cancel_owner = owner.clone();
    let cancel_session = session_id.clone();
    let cancel_hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = manager().signal(&cancel_owner, &cancel_session, TerminalSignal::SIGINT);
    });
    let job_id = crate::jobs::start_job_with_cancel(
        "pty-send",
        &label,
        &owner_for_job,
        Some(cancel_hook),
        move |job| {
        if job.is_cancelled() {
            return;
        }
        let mgr = manager();
        let out_job = job.clone();
        let progress = move |chunk: &str| {
            out_job.append_output(chunk);
        };
        let result = mgr.send_with_progress(
            &owner,
            &session_id,
            &text,
            submit,
            Duration::from_secs(600),
            &progress,
        );
        match result {
            Ok(send) => {
                job.append_output(&format!(
                    "\n[wait: {}]\n[session: {}][exit: {}]\n",
                    send.wait_reason.as_str(),
                    if send.session_status.is_running() { "running" } else { "exited" },
                    match &send.session_status {
                        TerminalStatus::Running => "null".to_string(),
                        TerminalStatus::Exited { exit_code, signal } => format!(
                            "code={} signal={}",
                            exit_code.map(|c| c.to_string()).unwrap_or_else(|| "null".to_string()),
                            signal.clone().unwrap_or_else(|| "null".to_string())
                        ),
                    }
                ));
                if job.is_cancelled() {
                    job.finish(crate::jobs::JobStatus::Killed, send.wait_reason.as_str());
                } else {
                    job.finish(crate::jobs::JobStatus::Completed, send.wait_reason.as_str());
                }
            }
            Err(e) => {
                job.finish(crate::jobs::JobStatus::Failed, e.to_string());
            }
        }
        },
    );
    Ok(job_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    static LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close-terminal-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[cfg(unix)]
    #[test]
    fn a_session_keeps_shell_state_across_calls_and_reads_scrollback() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        manager().dispose_all();
        let dir = temp_dir();
        let spawned = manager()
            .spawn("owner-a", "shell", Some("main"), &dir)
            .expect("spawn");
        assert_eq!(spawned.snapshot.name.as_deref(), Some("main"));
        assert!(spawned.snapshot.status.is_running());

        let r1 = manager()
            .send("owner-a", &spawned.snapshot.session_id, "X=41", true)
            .expect("send 1");
        assert!(r1.session_status.is_running(), "session must stay alive");
        let r2 = manager()
            .send("owner-a", &spawned.snapshot.session_id, "echo ANSWER=$((X+1))", true)
            .expect("send 2");
        assert!(
            r2.viewport.contains("ANSWER=42"),
            "shell variable must survive: {:?}",
            r2.viewport
        );
        let read = manager()
            .read("owner-a", &spawned.snapshot.session_id, None, None)
            .expect("read");
        assert!(read.text.contains("ANSWER=42"), "scrollback: {:?}", read.text);
        assert!(read.total_lines >= 1);
        let err = manager()
            .read("owner-b", &spawned.snapshot.session_id, None, None)
            .expect_err("foreign owner must be refused");
        assert!(matches!(err, TerminalError::ForeignSession(_)));
        assert_eq!(manager().list("owner-a").len(), 1);
        assert!(matches!(
            manager().spawn("owner-a", "shell", Some("main"), &dir),
            Err(TerminalError::DuplicateName(_))
        ));
        assert!(manager().close("owner-a", &spawned.snapshot.session_id).expect("close"));
        assert!(matches!(
            manager().read("owner-a", &spawned.snapshot.session_id, None, None),
            Err(TerminalError::NoSession(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_reaches_the_shell_and_sigkill_is_rejected() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        manager().dispose_all();
        let dir = temp_dir();
        let spawned = manager().spawn("owner-s", "shell", None, &dir).expect("spawn");
        let id = spawned.snapshot.session_id.clone();
        assert!(matches!(
            manager().signal("owner-s", &id, TerminalSignal::SIGKILL),
            Err(TerminalError::SigkillRejected)
        ));
        manager().signal("owner-s", &id, TerminalSignal::SIGINT).expect("sigint");
        let r = manager().send("owner-s", &id, "echo STILL_ALIVE", true).expect("send");
        assert!(r.viewport.contains("STILL_ALIVE"), "{:?}", r.viewport);
        manager().close("owner-s", &id).expect("close");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizer_strips_ansi_and_keeps_lines() {
        let s = sanitize_terminal_text("\u{001b}[31mred\u{001b}[0m\r\nline\ttwo\n");
        assert_eq!(s, "red\nline\ttwo\n");
    }
}
