//! unified_exec: request-driven, handle-based child process execution.
//!
//! The reference implementation's unified_exec splits "spawn -> poll state ->
//! fetch output -> finish" into a few repeatable steps instead of a one-shot
//! std::process::Command::output. This module is the minimal Close-side
//! implementation: the caller builds an [ExecRequest], receives an [ExecHandle],
//! then drives [poll] at its own pace, calls [kill] to abort, and can read the
//! output from the bounded buffers at any time.
//!
//! # Design constraints
//!
//! - **Non-blocking**: [poll] only does try_wait plus buffer reads and never
//!   reads the pipes directly, so it cannot deadlock on a child that "fills the
//!   pipe before doing any work". Pipes are pumped by two background threads
//!   (stdout / stderr); stdin is written by its own thread.
//! - **Bounded output**: each channel keeps the first half plus the last half of
//!   the bytes, with an explicit marker in between stating how many bytes were
//!   omitted (see [truncate_output]). UTF-8 boundaries are never cut.
//! - **No unwrap**: every function returns [Result]; pure logic (truncation,
//!   timeout math) never touches a process.
//!
//! # Platform boundaries and known limitations
//!
//! 0. **The platform-native backend is not compiled by default**. A real PTY
//!    depends on libc and is only built with the `platform-native` feature; in
//!    the default build pty = true uniformly returns [Error::Unsupported], all
//!    three platforms behave the same (pipes + path allowlist), and the non-PTY
//!    path is completely unaffected.
//! 1. **A real PTY where available** (platform-native + unix). On macOS / Linux
//!    pty = true uses a real PTY: posix_openpt + grantpt + unlockpt + ptsname
//!    provide master/slave, the child's stdin/stdout/stderr are all wired to the
//!    slave, and the parent only reads master (O_NONBLOCK + poll(2), pumped by a
//!    background thread into the same bounded buffer). Line buffering, terminal
//!    echo, isatty() and SIGWINCH are therefore all real. The window defaults to
//!    24x80 and can be changed with [ExecHandle::resize] (ioctl TIOCSWINSZ).
//!    Non-unix platforms still return [Error::Unsupported]: they have no PTY
//!    backend, and passing pipes off as a TTY is fake support, which this module
//!    refuses to do.
//! 2. **Process groups**: on unix [start] makes the child the leader of a new
//!    process group (pipe mode uses process_group(0), PTY mode has the child call
//!    setsid() itself; both guarantee pgid == pid), and [kill] uses
//!    kill(-pgid, SIGKILL) to take down the grandchildren it spawned as well.
//!    close-core does not depend on the libc crate, so that symbol is declared
//!    directly as extern "C" (on unix targets libc is always linked in by std;
//!    same-crate util::raise_fd_limit uses this exact pattern). When the process
//!    group is unavailable or the call fails, it degrades to
//!    std::process::Child::kill, which **kills only the direct child**;
//!    grandchildren survive. Non-unix targets have no process-group semantics
//!    and always take that degraded path.
//! 3. **SIGKILL only**: no graceful SIGTERM -> grace period -> SIGKILL escalation.
//! 4. **stdout / stderr are buffered separately** (pipe mode); their interleaved
//!    order is not preserved. In PTY mode the two already merge on master, all
//!    bytes go into the stdout buffer, and the stderr buffer stays empty.
//! 5. After the child exits, [poll] waits at most [DRAIN_GRACE] for the reader
//!    thread to move the remaining pipe bytes into the buffer; if a grandchild
//!    inherited stdout and keeps running, the remaining data keeps flowing in on
//!    later polls, **never blocking the caller**.
//! 6. background = true only turns off the deadline check; it does not change the
//!    process lifecycle or output collection: the caller still has to [kill]
//!    itself, or the handle dangles.
//! 7. **In pipe mode** the child's stdio are pipes, not a TTY, so isatty-based
//!    line buffering / color detection sees not-a-tty behavior; only pty = true
//!    is a real terminal. Under a PTY there is no "close master to signal EOF"
//!    path (closing master hangs up the whole session), so req.stdin content is
//!    just "bytes typed in", with no EOF attached.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// Cap on how long poll waits, after the child exits, for the reader thread to drain the remaining pipe bytes into the buffer.
///
/// A normal child EOFs well within this window. We do not wait forever because a
/// background grandchild that inherited stdout keeps the pipe open indefinitely,
/// and waiting forever would turn [poll] into a blocking call.
pub const DRAIN_GRACE: Duration = Duration::from_millis(250);

/// Default output cap (per channel, 64 KiB) when [start] is not told one.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// One execution request.
///
/// All fields are public; fill in what you need. [ExecRequest::new] gives usable defaults.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    /// Program name or path. Blank strings are rejected with [Error::EmptyProgram].
    pub program: String,
    /// Arguments for the program (no shell involved, passed as argv verbatim).
    pub args: Vec<String>,
    /// Working directory. When Some, it is verified to be an existing directory
    /// before spawn, returning [Error::Cwd] otherwise (easier to pin down than
    /// a generic NotFound from spawn).
    pub cwd: Option<PathBuf>,
    /// Key-value pairs appended to the child environment. The inherited environment
/// is **not cleared**; clearing it would drop even PATH.
    pub env: Vec<(String, String)>,
    /// Optional stdin content, written as UTF-8 bytes, then the pipe is closed at
/// once (the child sees EOF).
    pub stdin: Option<String>,
    /// Timeout in milliseconds. 0 means no timeout. A timeout is only reported by
    /// [poll] as [Poll::TimedOut]; the process is not killed automatically --
    /// the caller decides how to finish.
    pub timeout_ms: u64,
    /// Whether a PTY is requested. On unix (macOS / Linux) this is a real PTY (see
    /// the [start] docs); non-unix platforms return [Error::Unsupported].
    pub pty: bool,
    /// Run in the background: disables the [poll] deadline check (the process keeps
/// running and output is still collected).
    pub background: bool,
    /// Maximum bytes kept per output channel (stdout / stderr each count as one).
/// 0 keeps no output.
    pub max_output_bytes: usize,
}

impl Default for ExecRequest {
    fn default() -> Self {
        Self {
            program: String::new(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            stdin: None,
            timeout_ms: 0,
            pty: false,
            background: false,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl ExecRequest {
    /// Build a request that only names the program; all other fields take their
/// defaults (no timeout, no pty, foreground, 64 KiB cap).
    pub fn new(program: impl Into<String>) -> Self {
        Self { program: program.into(), ..Self::default() }
    }
}

/// The unified_exec error type.
///
/// Every variant carries enough context for the caller (or the model) to fix the
/// problem directly: empty command, unsupported platform, unusable cwd, spawn
/// failure, and the remaining IO faults.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The program is empty or all whitespace.
    #[error("unified_exec: program must not be empty")]
    EmptyProgram,
    /// The current platform / build does not support this capability (pty only, for now).
    #[error("unified_exec: this build does not support {0}")]
    Unsupported(&'static str),
    /// The cwd does not exist or is not a directory.
    #[error("unified_exec: working directory {path} is unavailable: {source}")]
    Cwd {
        /// The requested directory (echoed back for comparison).
        path: String,
        /// The underlying IO error (NotFound / not a directory).
        #[source]
        source: std::io::Error,
    },
    /// The process could not start (missing program, no execute permission, ...).
    #[error("unified_exec: failed to start {program}: {source}")]
    Spawn {
        /// The requested program name.
        program: String,
        /// The error returned by spawn.
        #[source]
        source: std::io::Error,
    },
    /// Reading output or creating a background thread failed.
    #[error("unified_exec: {0}")]
    Io(#[from] std::io::Error),
    /// A background thread could not be started (e.g. the thread limit was hit).
    #[error("unified_exec: failed to create the {what} thread: {source}")]
    Thread {
        /// What the thread was for (stdout / stderr / stdin).
        what: &'static str,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },
}

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, Error>;

/// One observation returned by [poll].
///
/// [Poll::TimedOut] means "still running, but past its deadline" and is not
/// final: the process may exit on its own afterwards, and the next poll turns
/// into [Poll::Exited].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poll {
    /// The process is still running and (when a deadline is set) has not expired.
    Running,
    /// The process exited. A None code means it was terminated by a signal (common
/// on unix).
    Exited {
        /// Exit code; None when killed by a signal.
        code: Option<i32>,
    },
    /// timeout_ms has passed but the process is still running. The caller usually
/// calls [kill] next.
    TimedOut,
}

impl Poll {
    /// Whether a final exit observation is already available.
    pub fn is_exited(&self) -> bool {
        matches!(self, Poll::Exited { .. })
    }

    /// Exit code (Some only for [Poll::Exited] with a normal exit).
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            Poll::Exited { code } => *code,
            _ => None,
        }
    }
}

/// Output after truncation.
///
/// text already carries the omission marker; kept_bytes / omitted_bytes are the
/// byte-level accounting so the caller can decide upstream (e.g. nudge the model
/// to read a file instead of scrolling logs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncatedOutput {
    /// Display-ready text (head + omission marker + tail).
    pub text: String,
    /// Bytes actually kept (already reduced by bytes dropped to align to UTF-8
/// boundaries).
    pub kept_bytes: usize,
    /// Bytes omitted; matches the number shown in the text marker.
    pub omitted_bytes: usize,
}

impl TruncatedOutput {
    /// Whether truncation happened.
    pub fn is_truncated(&self) -> bool {
        self.omitted_bytes > 0
    }
}

/// A handle to a running (or already finished) execution.
///
/// stdout / stderr are separate bounded buffers, readable at any time via
/// [ExecHandle::stdout] / [ExecHandle::stderr], without waiting for the process
/// to exit.
///
/// Dropping the handle does not kill the process: the documented
/// std::process::Child semantics are "no wait, no kill". Call [kill] explicitly
/// to finish, or an orphan process and two reader threads are left behind.
#[derive(Debug)]
pub struct ExecHandle {
    /// Unique id for this execution (exec-<pid>-<seq>), handy for log correlation.
    pub id: String,
    /// The direct child. Public so the caller can grab the pid or run try_wait
/// itself when needed.
    pub child: Child,
    /// Wall-clock start time.
    pub started_at: SystemTime,
    /// Wall-clock exit time; None until exited.
    pub ended_at: Option<SystemTime>,
    /// Monotonic clock start, used for deadline comparison (the wall clock can be
/// shifted by NTP).
    start_instant: Instant,
    /// Actual run duration (set once exited).
    ran_for: Option<Duration>,
    /// The requested timeout (0 = none).
    timeout_ms: u64,
    /// Whether the request declared background execution (deadline check off).
    background: bool,
    /// Whether this execution runs on a PTY (the materialized [ExecRequest::pty]).
    ///
    /// When true, stdout / stderr merge on master, all bytes go into the stdout
    /// buffer and the stderr buffer stays empty; only such handles support
    /// [ExecHandle::resize].
    pub pty: bool,
    /// PTY master (platform-native + unix only). Held for as long as the handle
    /// lives; [ExecHandle::resize] takes its fd. It also stands for "the session
    /// is still connected" -- dropping it hangs up the terminal.
    pty_master: Option<std::fs::File>,
    /// Bounded stdout buffer, shared with the reader thread.
    stdout_buf: Arc<Mutex<OutputBuffer>>,
    /// Bounded stderr buffer, shared with the reader thread.
    stderr_buf: Arc<Mutex<OutputBuffer>>,
    /// Background pump threads (stdout / stderr / stdin).
    threads: Vec<ThreadSlot>,
    /// Cached exit state so that poll stays idempotent.
    status: Option<ExitStatus>,
}

impl ExecHandle {
    /// Process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Run time so far: the full duration after exit, still growing before that.
    pub fn duration(&self) -> Duration {
        self.ran_for.unwrap_or_else(|| self.start_instant.elapsed())
    }

    /// Resize the window (rows x cols) via ioctl(master, TIOCSWINSZ).
    ///
    /// Only pty = true handles can resize; pipe mode returns [Error::Unsupported]
    /// (pipes have no window concept, and silently succeeding would be a lie).
    /// The default build and non-unix platforms have no PTY backend and also
    /// return [Error::Unsupported]. The kernel allows 0, which makes the window
    /// 0x0 (many programs treat that as "unknown"); this function does not clamp
    /// and passes the values through as given.
    ///
    /// Side note: resizing itself makes the kernel send SIGWINCH to the foreground
    /// process group, but a shell in -c mode usually installs no handler, so do
    /// not expect the target program to necessarily redraw.
    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        pty::resize(self.pty_master.as_ref(), rows, cols)
    }

    /// Current stdout content (bounded, with the omission marker). Readable at any
/// time; the process need not have exited.
    pub fn stdout(&self) -> TruncatedOutput {
        lock(&self.stdout_buf).rendered()
    }

    /// Current stderr content (bounded, with the omission marker).
    pub fn stderr(&self) -> TruncatedOutput {
        lock(&self.stderr_buf).rendered()
    }

    /// Total bytes ever received on stdout (before truncation).
    pub fn captured_stdout_bytes(&self) -> u64 {
        lock(&self.stdout_buf).total
    }

    /// Total bytes ever received on stderr (before truncation).
    pub fn captured_stderr_bytes(&self) -> u64 {
        lock(&self.stderr_buf).total
    }

    /// Record the final state and drain whatever pipe bytes remain.
    fn finish(&mut self, status: ExitStatus) {
        self.status = Some(status);
        self.ended_at = Some(SystemTime::now());
        self.ran_for = Some(self.start_instant.elapsed());
        self.drain(DRAIN_GRACE);
    }

    /// Wait for the reader thread to finish with a bound, then join it.
    ///
    /// The bound exists because the child may have handed stdout to a background
    /// grandchild, keeping the pipe open indefinitely. When the bound expires we
    /// give up waiting; the remaining data is left to the lazy settle performed
    /// by later polls.
    fn drain(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        loop {
            for slot in self.threads.iter_mut() {
                slot.try_join();
            }
            if self.threads.iter().all(|slot| slot.is_joined()) {
                return;
            }
            if Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Only joins threads that already finished; never waits.
    fn settle(&mut self) {
        for slot in self.threads.iter_mut() {
            slot.try_join();
        }
    }
}

/// Start a process and return its handle. The caller then drives [poll] itself
/// and calls [kill] to abort.
///
/// # PTY (pty = true)
///
/// On unix (macOS / Linux) this is a **real PTY**: posix_openpt + grantpt +
/// unlockpt + ptsname provide master/slave, all three stdio point at the slave,
/// and the child runs setsid() before exec plus ioctl(TIOCSCTTY) on stdin, so
/// it becomes the leader of a new session that owns the controlling terminal
/// and isatty(0/1/2) are all true. master is set O_NONBLOCK and pumped by a
/// background thread via poll(2) + read into a bounded buffer, so [poll] stays
/// non-blocking. The initial window is 24x80, changeable afterwards with
/// [ExecHandle::resize].
///
/// We do not use openpty(3) because on glibc < 2.34 it lives in libutil and
/// linking libc only would fail; the posix_openpt family lives entirely in
/// libc, which macOS and Linux both provide out of the box.
///
/// Non-unix platforms return [Error::Unsupported] right away: they have no PTY
/// backend, and pipes posing as a terminal only fool yourself (line buffering,
/// SIGWINCH, terminal echo and isatty() would all be lies).
///
/// # Errors
///
/// - [Error::EmptyProgram]: the program is empty or all whitespace.
/// - [Error::Cwd]: the cwd does not exist or is not a directory.
/// - [Error::Spawn]: the program could not start (missing, no execute permission, ...).
/// - [Error::Unsupported]: pty = true on a non-unix platform (unix uses a real PTY).
/// - [Error::Thread]: a pump thread could not be created (the child is reaped in
///   that case, so nothing leaks).
pub fn start(req: ExecRequest) -> Result<ExecHandle> {
    let program = req.program.trim().to_string();
    if program.is_empty() {
        return Err(Error::EmptyProgram);
    }
    if let Some(dir) = req.cwd.as_ref() {
        ensure_dir(dir)?;
    }

    let mut cmd = Command::new(&program);
    cmd.args(&req.args);
    if let Some(dir) = req.cwd.as_ref() {
        cmd.current_dir(dir);
    }
    spawn_handle(cmd, req)
}

/// Adapter: start from a [Command] the caller has **already built**; all other
/// semantics match [start] exactly.
///
/// Rationale: policy must be baked into the Command at construction time.
/// `sandbox::command` applies the program allowlist, script screening and
/// environment scrubbing (env_clear + allowlisted env), all of which live on the
/// Command itself and cannot be copied onto another Command afterwards. If
/// unified_exec ran its own `Command::new`, the sandbox would be bypassed. So
/// this entry point accepts a ready-made Command: whoever needs policy is
/// responsible for applying it at construction time.
///
/// Fields of req that still apply: cwd (overriding any working directory already
/// on the Command), env, stdin, timeout_ms, background, max_output_bytes and
/// pty (see the [start] docs). Ignored fields: program / args (cmd wins) and
/// the stdio configuration already on cmd -- PTY mode must take over all three
/// stdio or the child never sees the slave.
pub fn start_prepared(mut cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
    if let Some(dir) = req.cwd.as_ref() {
        ensure_dir(dir)?;
        cmd.current_dir(dir);
    }
    spawn_handle(cmd, req)
}

/// Shared tail of [start] and [start_prepared]: dispatch to one of the two real
/// implementations based on pty.
///
/// Both paths honor the same outward contract: start the process, pump output
/// from background threads, hand the handle back to the caller; the only
/// difference is whether the child sees pipes or a terminal.
fn spawn_handle(cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
    if req.pty {
        return pty::start(cmd, req);
    }
    spawn_handle_pipe(cmd, req)
}

/// Pipe mode: configure stdio, join a process group, spawn, start the three pump
/// threads (stdout / stderr / stdin), then hand the handle to the caller.
fn spawn_handle_pipe(mut cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    cmd.stdin(if req.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in &req.env {
        cmd.env(key, value);
    }
    process_group::configure(&mut cmd);

    let started_at = SystemTime::now();
    let start_instant = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|source| Error::Spawn { program, source })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdin_pipe = child.stdin.take();

    let max_bytes = req.max_output_bytes;
    let stdout_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));
    let stderr_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));

    let mut threads: Vec<ThreadSlot> = Vec::with_capacity(3);
    if let Some(pipe) = stdout_pipe {
        let slot = bind_thread(&mut child, spawn_reader("stdout", pipe, Arc::clone(&stdout_buf)))?;
        threads.push(slot);
    }
    if let Some(pipe) = stderr_pipe {
        let slot = bind_thread(&mut child, spawn_reader("stderr", pipe, Arc::clone(&stderr_buf)))?;
        threads.push(slot);
    }
    if let (Some(payload), Some(pipe)) = (req.stdin, stdin_pipe) {
        let slot = bind_thread(&mut child, spawn_stdin_writer(payload, pipe))?;
        threads.push(slot);
    }

    Ok(ExecHandle {
        id: next_id(),
        child,
        started_at,
        ended_at: None,
        start_instant,
        ran_for: None,
        timeout_ms: req.timeout_ms,
        background: req.background,
        pty: false,
        pty_master: None,
        stdout_buf,
        stderr_buf,
        threads,
        status: None,
    })
}

/// Observe progress once. **Non-blocking**: only try_wait plus one read of the in-memory buffers.
///
/// After the process exits, returns [Poll::Exited]; the result can be taken
/// repeatedly (idempotent). On exit it also waits up to [DRAIN_GRACE] for the
/// reader thread to finish moving the remaining pipe bytes, so the first
/// Exited observation usually already carries the complete output.
///
/// If timeout_ms is set, has already passed, and the process is still running,
/// returns [Poll::TimedOut] -- it does not kill the process; the caller decides
/// whether to keep waiting or to [kill]. Requests with background = true skip
/// this check.
///
/// PTY mode works the same way: a background thread pumps master via poll(2) +
/// non-blocking read into the stdout buffer, and [poll] only reads the in-memory
/// buffer without touching the fd, so a silent terminal cannot stall it.
pub fn poll(handle: &mut ExecHandle) -> Result<Poll> {
    if let Some(status) = handle.status {
        // Already settled: do the non-blocking lazy collect only, so every poll
        // does not sleep the full DRAIN_GRACE.
        handle.settle();
        return Ok(Poll::Exited { code: status.code() });
    }

    match handle.child.try_wait() {
        Ok(Some(status)) => {
            handle.finish(status);
            Ok(Poll::Exited { code: status.code() })
        }
        Ok(None) => {
            let elapsed = handle.start_instant.elapsed();
            if !handle.background && has_timed_out(elapsed, handle.timeout_ms) {
                Ok(Poll::TimedOut)
            } else {
                Ok(Poll::Running)
            }
        }
        Err(source) => Err(Error::Io(source)),
    }
}

/// Terminate the process and finish (wait + reap + drain the output).
///
/// On unix it first SIGKILLs the process group (see module doc item 2) and falls
/// back to killing only the direct child if that fails; non-unix targets go
/// straight to the fallback. Calling it on an **already exited** handle is a
/// no-op (idempotent) that just performs one non-blocking settle.
///
/// In PTY mode the whole process group is killed too -- which is exactly the
/// mechanism behind "after Ctrl-C the shell's grandchildren go away as well".
/// One corner case: right after spawn returns, before the child has reached its
/// setsid, kill(-pid) gets ESRCH, and we automatically fall back to Child::kill
/// (direct child only).
///
/// kill sends SIGKILL only; there is no SIGTERM grace period.
pub fn kill(handle: &mut ExecHandle) -> Result<()> {
    if handle.status.is_some() {
        handle.settle();
        return Ok(());
    }

    let group = process_group::terminate(&mut handle.child);
    // Regardless of how the process-group step went, follow up with a direct
    // kill: in the corner case where the group is gone but the child lives, it
    // is the only action that keeps the handle from dangling.
    let direct = handle.child.kill();
    match (group, direct) {
        (Ok(()), _) => {}
        // Process-group kill failed but the direct kill succeeded: degraded and acceptable.
        (Err(_), Ok(())) => {}
        (Err(_), Err(source)) => return Err(Error::Io(source)),
    }

    let status = handle.child.wait().map_err(Error::Io)?;
    handle.finish(status);
    Ok(())
}

/// Pure function: keep **head + tail** within the byte cap, inserting a marker
/// in the middle that states how many bytes were omitted.
///
/// - When bytes.len() <= max_bytes the input is returned as-is, no marker.
/// - Otherwise the head keeps max_bytes / 2 and the tail keeps the rest; to
///   avoid cutting a UTF-8 character, the cut points move inward to character
///   boundaries and the dropped bytes count into omitted_bytes.
/// - With max_bytes = 0 nothing is kept and omitted_bytes equals the full length.
///
/// Depends on no process; pure logic, unit-testable on its own.
pub fn truncate_output(bytes: &[u8], max_bytes: usize) -> TruncatedOutput {
    if bytes.len() <= max_bytes {
        return TruncatedOutput {
            text: String::from_utf8_lossy(bytes).into_owned(),
            kept_bytes: bytes.len(),
            omitted_bytes: 0,
        };
    }
    let head_cap = max_bytes / 2;
    let tail_cap = max_bytes - head_cap;
    let head = &bytes[..head_cap];
    let tail = &bytes[bytes.len() - tail_cap..];
    render_truncated(head, tail, bytes.len())
}

/// Pure function: whether elapsed has passed timeout_ms. timeout_ms = 0 means no
/// timeout, always false.
pub fn has_timed_out(elapsed: Duration, timeout_ms: u64) -> bool {
    if timeout_ms == 0 {
        return false;
    }
    elapsed >= Duration::from_millis(timeout_ms)
}

/// Pure function: how long until the timeout hits. Returns None when no timeout
/// (0) is set or it already expired.
///
/// Consistent with [has_timed_out]: for timeout_ms > 0, has_timed_out is true if
/// and only if timeout_remaining is None.
pub fn timeout_remaining(elapsed: Duration, timeout_ms: u64) -> Option<Duration> {
    if timeout_ms == 0 {
        return None;
    }
    Duration::from_millis(timeout_ms).checked_sub(elapsed)
}

// ---------------------------------------------------------------------------
// Output buffers
// ---------------------------------------------------------------------------

/// A bounded byte buffer that keeps head + tail.
///
/// Writes fill head first; once full they spill into the tail ring queue,
/// evicting from its front. Memory stays bounded at head_cap + tail_cap, so a
/// chatty child can never OOM the caller.
#[derive(Debug)]
struct OutputBuffer {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_cap: usize,
    tail_cap: usize,
    /// Total bytes received (the truth before truncation).
    total: u64,
}

impl OutputBuffer {
    fn new(max_bytes: usize) -> Self {
        let head_cap = max_bytes / 2;
        let tail_cap = max_bytes - head_cap;
        Self {
            head: Vec::with_capacity(head_cap),
            tail: VecDeque::with_capacity(tail_cap),
            head_cap,
            tail_cap,
            total: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total = self.total.saturating_add(chunk.len() as u64);

        let mut rest = chunk;
        let head_room = self.head_cap.saturating_sub(self.head.len());
        if head_room > 0 {
            let take = head_room.min(rest.len());
            self.head.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        if rest.is_empty() || self.tail_cap == 0 {
            return;
        }
        self.tail.extend(rest.iter().copied());
        let overflow = self.tail.len().saturating_sub(self.tail_cap);
        if overflow > 0 {
            self.tail.drain(..overflow);
        }
    }

    fn rendered(&self) -> TruncatedOutput {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let total = usize::try_from(self.total).unwrap_or(usize::MAX);
        if self.head.len() + tail.len() >= total {
            // v3.0.6 (P1): the head ends at an arbitrary BYTE (half the budget),
            // so a multi-byte character can straddle head/tail. Decoding the two
            // halves separately turned that character into replacement glyphs --
            // a CJK word came out as three U+FFFD -- even though nothing was omitted.
            // Nothing is lost here, so the bytes are joined and decoded ONCE.
            let mut all = Vec::with_capacity(self.head.len() + tail.len());
            all.extend_from_slice(&self.head);
            all.extend_from_slice(&tail);
            return TruncatedOutput {
                text: String::from_utf8_lossy(&all).into_owned(),
                kept_bytes: total,
                omitted_bytes: 0,
            };
        }
        render_truncated(&self.head, &tail, total)
    }
}

/// Assemble "head + omission marker + tail" with cut points aligned to UTF-8
/// character boundaries.
fn render_truncated(head: &[u8], tail: &[u8], total_len: usize) -> TruncatedOutput {
    let head = utf8_head_prefix(head);
    let tail = utf8_tail_suffix(tail);
    let kept = head.len() + tail.len();
    let omitted = total_len.saturating_sub(kept);

    let mut text = String::from_utf8_lossy(head).into_owned();
    text.push_str(&format!("\n...[unified_exec truncated: {omitted} bytes omitted]...\n"));
    text.push_str(&String::from_utf8_lossy(tail));

    TruncatedOutput { text, kept_bytes: kept, omitted_bytes: omitted }
}

/// Take the longest prefix of bytes that ends on a valid UTF-8 character boundary.
fn utf8_head_prefix(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(e) => &bytes[..e.valid_up_to()],
    }
}

/// Take the longest suffix of bytes that starts on a valid UTF-8 character boundary.
///
/// The discard point falls within the first 1..=3 bytes (the remains of a
/// truncated multibyte character). If the whole thing is not valid UTF-8
/// (binary output), return an empty slice -- better to count it all as omitted
/// than to stuff replacement characters into the text pretending it is content.
fn utf8_tail_suffix(bytes: &[u8]) -> &[u8] {
    let max_skip = bytes.len().min(3);
    for skip in 0..=max_skip {
        if std::str::from_utf8(&bytes[skip..]).is_ok() {
            return &bytes[skip..];
        }
    }
    &bytes[bytes.len()..]
}

// ---------------------------------------------------------------------------
// Pipe pump threads
// ---------------------------------------------------------------------------

/// A background thread's "finished" flag plus its join handle.
///
/// A flag instead of a bare join lets us tell "the thread already ended on its
/// own, join returns at once" from "the thread is still stuck on the pipe" --
/// the latter must never be joined, or the caller gets dragged down with it.
#[derive(Debug)]
struct ThreadSlot {
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ThreadSlot {
    fn is_joined(&self) -> bool {
        self.handle.is_none()
    }

    /// Join only after the thread declared itself finished (so it cannot block).
    fn try_join(&mut self) {
        if self.handle.is_some() && self.done.load(Ordering::Acquire) {
            if let Some(handle) = self.handle.take() {
                // A panic inside the thread body only affects that reader thread;
                // it must not infect the caller.
                let _ = handle.join();
            }
        }
    }
}

/// Spawn a thread that reads a pipe into the shared buffer.
fn spawn_reader<R>(what: &'static str, mut pipe: R, sink: Arc<Mutex<OutputBuffer>>) -> Result<ThreadSlot>
where
    R: Read + Send + 'static,
{
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name(format!("unified_exec-{what}"))
        .spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => lock(&sink).push(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    // Pipe closed (child exited or killed): keep what was read;
                    // the thread ends normally.
                    Err(_) => break,
                }
            }
            flag.store(true, Ordering::Release);
        })
        .map_err(|source| Error::Thread { what, source })?;
    Ok(ThreadSlot { done, handle: Some(handle) })
}

/// Spawn a thread that writes stdin and then closes the pipe so the child sees EOF.
///
/// Must be async: if the child never reads stdin, a synchronous write_all
/// blocks once the pipe buffer (usually 64 KiB) fills, and start would never
/// return.
fn spawn_stdin_writer(payload: String, mut pipe: std::process::ChildStdin) -> Result<ThreadSlot> {
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name("unified_exec-stdin".to_string())
        .spawn(move || {
            // The write fails when the child exits early; that is a normal
            // settling path, not an error to propagate upward.
            let _ = pipe.write_all(payload.as_bytes());
            let _ = pipe.flush();
            drop(pipe);
            flag.store(true, Ordering::Release);
        })
        .map_err(|source| Error::Thread { what: "stdin", source })?;
    Ok(ThreadSlot { done, handle: Some(handle) })
}

/// Reap the already-spawned child when a thread could not be started, so no
/// process is left without an exit path.
fn bind_thread(child: &mut Child, spawned: Result<ThreadSlot>) -> Result<ThreadSlot> {
    spawned.or_else(|err| {
        let _ = child.kill();
        let _ = child.wait();
        Err(err)
    })
}

// ---------------------------------------------------------------------------
// Process group (unix only; both the PTY and pipe paths use it)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod process_group {
    use super::*;

    /// Put the child into its own process group (the child is the leader), so one
    /// kill(-pgid) also takes down the grandchildren it spawned.
    pub(crate) fn configure(cmd: &mut Command) {
        use std::os::unix::process::CommandExt;
        let _ = cmd.process_group(0);
    }

    /// unix: SIGKILL the whole process group.
    ///
    /// kill(2) is a C symbol; close-core does not depend on the libc crate, so it is
    /// declared directly as extern "C" -- on unix targets libc is always linked
    /// in by std, no extra dependency needed (the same-crate util::raise_fd_limit
    /// does exactly this with getrlimit). If the group is gone or the call fails,
    /// an IO error is returned and [kill] falls back to killing the child directly.
    pub(crate) fn terminate(child: &mut Child) -> Result<()> {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        /// On POSIX SIGKILL is 9 in both the macOS and Linux ABIs.
        const SIGKILL: i32 = 9;

        let pid = child.id();
        let signed = i32::try_from(pid)
            .map_err(|_| Error::Unsupported("process id is outside the i32 range of kill(2)"))?;
        if signed == 0 {
            return Err(Error::Unsupported("process id is 0, so the process group cannot be resolved"));
        }

        // start used process_group(0), so the group id equals the child pid; target -pid.
        let rc = unsafe { kill(-signed, SIGKILL) };
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::Io(std::io::Error::last_os_error()))
        }
    }
}

/// Non-unix targets have no process-group semantics: configure does nothing,
/// terminate returns [Error::Unsupported], and [kill] falls back to Child::kill.
#[cfg(not(unix))]
mod process_group {
    use super::*;

    pub(crate) fn configure(_cmd: &mut Command) {}

    pub(crate) fn terminate(_child: &mut Child) -> Result<()> {
        Err(Error::Unsupported("non-unix targets have no process groups; kill falls back to Child::kill"))
    }
}

// ---------------------------------------------------------------------------
// PTY backend
// ---------------------------------------------------------------------------
//
// A real PTY depends on libc (an optional dependency only enabled by
// platform-native), so the whole implementation compiles only on
// unix + platform-native. Other combinations (unix without the feature,
// Windows) get a stub with the same names and signatures that always returns
// [Error::Unsupported]: pipes posing as a terminal make isatty / line
// buffering / SIGWINCH all lie.
//
// Platform-specific symbols in this file are only allowed inside the two
// modules below; not a single one lives outside them -- that is the invariant
// platform-audit.py enforces.

#[cfg(unix)]
mod pty {
    #[cfg(feature = "platform-native")]
    mod imp {
        use std::fs::File;
        use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};

        use super::super::*;

        // ---- Real PTY: spawn (all three stdio on the slave, master pumped non-blocking) ----

        /// PTY mode (unix): spawn via a real PTY, master pumped by a background thread without blocking.
        ///
        /// Three key differences from pipe mode:
        ///
        /// 1. **No process_group(0)**. The child runs setsid() itself before exec,
        ///    and setsid() fails with EPERM for a process that is already a group
        ///    leader -- pre-making it a leader on the parent side would step right
        ///    on that rake. After setsid pgid == pid, so process_group::terminate's
        ///    kill(-pid) still holds.
        /// 2. **stderr is not split out**: all three stdio are the slave, the kernel
        ///    merges stdout and stderr on master, so only one reader thread runs and
        ///    all bytes land in the stdout buffer.
        /// 3. **stdin content is written to master**, like a human typing; no EOF is
        ///    attached (see module doc item 7).
        pub(crate) fn start(mut cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
            use std::os::unix::process::CommandExt;

            let program = cmd.get_program().to_string_lossy().into_owned();
            let started_at = SystemTime::now();
            let start_instant = Instant::now();
            let stdin_payload = req.stdin.clone();

            let (master, slave) = open_pty_pair()?;
            let master_fd = master.as_raw_fd();
            apply_winsize(master_fd, DEFAULT_PTY_ROWS, DEFAULT_PTY_COLS)?;

            for (key, value) in &req.env {
                cmd.env(key, value);
            }

            // All three stdio point at the same slave terminal instance. Use
            // try_clone (dup) instead of opening again: re-opening yields three
            // "different" terminal-instance semantics and makes controlling-
            // terminal detection flaky.
            let slave_out = slave.try_clone().map_err(Error::Io)?;
            let slave_err = slave.try_clone().map_err(Error::Io)?;
            cmd.stdin(Stdio::from(slave))
                .stdout(Stdio::from(slave_out))
                .stderr(Stdio::from(slave_err));

            // SAFETY: the closure only calls the async-signal-safe setsid(2) and
            // ioctl(2); no allocation, no touching Rust runtime state -- that is
            // all that is allowed between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // std already dup2'd the slave onto 0/1/2 before running
                    // pre_exec, so TIOCSCTTY on fd 0 is equivalent to login_tty():
                    // making the slave the controlling terminal.
                    if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }

            let mut child = cmd.spawn().map_err(|source| Error::Spawn { program, source })?;

            let max_bytes = req.max_output_bytes;
            let stdout_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));
            let stderr_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));

            // A try_clone failure (EMFILE and friends) also goes through
            // bind_thread: the child is already running by then and must be
            // reaped, or the handle gets Err while an orphan process tree lives on.
            let mut threads: Vec<ThreadSlot> = Vec::with_capacity(2);
            let reader = master
                .try_clone()
                .map_err(Error::Io)
                .and_then(|m| spawn_pty_reader(m, Arc::clone(&stdout_buf)));
            threads.push(bind_thread(&mut child, reader)?);

            if let Some(payload) = stdin_payload {
                let writer = master
                    .try_clone()
                    .map_err(Error::Io)
                    .and_then(|m| spawn_pty_stdin_writer(payload, m));
                threads.push(bind_thread(&mut child, writer)?);
            }

            Ok(ExecHandle {
                id: next_id(),
                child,
                started_at,
                ended_at: None,
                start_instant,
                ran_for: None,
                timeout_ms: req.timeout_ms,
                background: req.background,
                pty: true,
                pty_master: Some(master),
                stdout_buf,
                stderr_buf,
                threads,
                status: None,
            })
        }

        /// Resize the window: the single entry point behind ExecHandle::resize.
        ///
        /// master = None means this handle runs on pipes (no window concept):
        /// error out instead of silently succeeding.
        pub(crate) fn resize(master: Option<&File>, rows: u16, cols: u16) -> Result<()> {
            let master = master.ok_or(Error::Unsupported(
                "resize (this handle is not a PTY; a pipe has no window size)",
            ))?;
            apply_winsize(master.as_raw_fd(), rows, cols)
        }

        // ---- Real PTY: plumbing (open pty, fcntl, ioctl, reader thread, writer thread) ----

        /// Initial window when the PTY request does not specify one: 24 rows x 80
        /// columns, the classic terminal size.
        ///
        /// The value must be non-zero: 0x0 makes a bunch of TUIs compute negative
        /// layouts on startup and panic or draw garbage.
        const DEFAULT_PTY_ROWS: u16 = 24;
        /// See [DEFAULT_PTY_ROWS]. For the 80 columns: common knowledge beyond Cargo --
        /// the default since VT100.
        const DEFAULT_PTY_COLS: u16 = 80;

        /// How long the reader thread's poll(2) may block at most while waiting for
        /// master to become readable.
        ///
        /// 50ms is the compromise between "after the child exits, settling must
        /// always fit inside [DRAIN_GRACE] (250ms)" and "idle must not burn CPU":
        /// when poll returns 0 the thread just waits another round without any
        /// read, so an idle PTY wakes 20 times per second.
        const PTY_POLL_TIMEOUT_MS: i32 = 50;

        /// Wrap errno into an IO error carrying the syscall name, so the caller does
        /// not see a bare EIO.
        fn pty_io(what: &'static str) -> Error {
            let source = std::io::Error::last_os_error();
            Error::Io(std::io::Error::new(
                source.kind(),
                format!("pty {what} failed: {source}"),
            ))
        }

        /// Open a (master, slave) pair.
        ///
        /// Use posix_openpt rather than openpty(3): the latter lives in libutil on
        /// glibc < 2.34 and linking libc only would fail; posix_openpt / grantpt /
        /// unlockpt / ptsname all live in libc, which macOS and Linux provide.
        fn open_pty_pair() -> Result<(File, File)> {
            use std::ffi::CString;

            // O_NOCTTY: master must not become this process's controlling terminal;
            // we only read and write it.
            let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
            if master_fd < 0 {
                return Err(pty_io("posix_openpt"));
            }
            // Take ownership of the fd first: any later failure gets closed by
            // File::drop, so nothing leaks.
            let master = unsafe { File::from_raw_fd(master_fd) };
            set_cloexec(master_fd)?;

            // grantpt/unlockpt failure means this PTY is unobtainable (permission
            // or kernel resource problem). Error out here instead of trying to
            // open a slave path that cannot open.
            if unsafe { libc::grantpt(master_fd) } != 0 {
                return Err(pty_io("grantpt"));
            }
            if unsafe { libc::unlockpt(master_fd) } != 0 {
                return Err(pty_io("unlockpt"));
            }

            let name = slave_name(master_fd)?;
            let c_name = CString::new(name)
                .map_err(|_| Error::Unsupported("NUL byte in the slave pty path"))?;
            let slave_fd = unsafe { libc::open(c_name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
            if slave_fd < 0 {
                return Err(pty_io("open(slave)"));
            }
            let slave = unsafe { File::from_raw_fd(slave_fd) };

            // master must be non-blocking: that is the precondition for "poll does
            // not block and read never blocks either".
            set_nonblocking(master_fd)?;
            Ok((master, slave))
        }

        /// Get the slave's /dev path.
        ///
        /// ptsname(3) returns a static buffer inside the library and POSIX does not
        /// guarantee thread safety; serialize it with a process-wide lock and copy
        /// into a String immediately. Linux has ptsname_r but it is not POSIX and
        /// its macOS availability varies by version; lock + copy is the simplest
        /// uniform approach.
        fn slave_name(master_fd: RawFd) -> Result<String> {
            static NAME_LOCK: Mutex<()> = Mutex::new(());
            let _guard = NAME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let ptr = unsafe { libc::ptsname(master_fd) };
            if ptr.is_null() {
                return Err(pty_io("ptsname"));
            }
            let name = unsafe { std::ffi::CStr::from_ptr(ptr) };
            name.to_str()
                .map(str::to_string)
                .map_err(|_| Error::Unsupported("slave pty path is not valid UTF-8"))
        }

        /// Mark the fd close-on-exec.
        ///
        /// The fd from posix_openpt does **not** carry CLOEXEC by default. Left
        /// alone, the child would inherit master: the leak is the small problem;
        /// the real one is that reasoning about "who closes the last slave"
        /// becomes impossible.
        fn set_cloexec(fd: RawFd) -> Result<()> {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags < 0 {
                return Err(pty_io("fcntl(F_GETFD)"));
            }
            if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
                return Err(pty_io("fcntl(F_SETFD, FD_CLOEXEC)"));
            }
            Ok(())
        }

        /// Turn on O_NONBLOCK for the fd.
        fn set_nonblocking(fd: RawFd) -> Result<()> {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(pty_io("fcntl(F_GETFL)"));
            }
            if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err(pty_io("fcntl(F_SETFL, O_NONBLOCK)"));
            }
            Ok(())
        }

        /// Set the window size via ioctl(TIOCSWINSZ). rows/cols pass through as given, no clamping.
        fn apply_winsize(fd: RawFd, rows: u16, cols: u16) -> Result<()> {
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // The third argument is passed as a pointer: the kernel only reads the struct, no writeback.
            let rc = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &size as *const libc::winsize) };
            if rc == 0 {
                Ok(())
            } else {
                Err(pty_io("ioctl(TIOCSWINSZ)"))
            }
        }

        /// PTY reader thread: poll(2) for readability -> non-blocking read -> bounded buffer, until EOF.
        ///
        /// Why poll + non-blocking read rather than a blocking read: a blocking read
        /// nails the thread inside the kernel while the child is silent, and
        /// [ExecHandle] settle-time cannot tell "should this thread exit now"; a
        /// non-blocking read alone would busy-wait. Combining the two neither
        /// busy-waits nor prevents a clean exit once all slaves are closed.
        fn spawn_pty_reader(mut master: File, sink: Arc<Mutex<OutputBuffer>>) -> Result<ThreadSlot> {
            let done = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&done);
            let handle = thread::Builder::new()
                .name("unified_exec-pty".to_string())
                .spawn(move || {
                    let fd = master.as_raw_fd();
                    let mut chunk = [0u8; 8192];
                    loop {
                        let mut pfd = libc::pollfd {
                            fd,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        let rc = unsafe { libc::poll(&mut pfd, 1, PTY_POLL_TIMEOUT_MS) };
                        if rc < 0 {
                            if std::io::Error::last_os_error().kind()
                                == std::io::ErrorKind::Interrupted
                            {
                                continue;
                            }
                            break;
                        }
                        if rc == 0 {
                            // Timeout: no data and no hangup. Interactive shells sit
                            // silent for minutes all the time; keep waiting, no
                            // accounting to do.
                            continue;
                        }
                        let hung_up = pfd.revents & libc::POLLHUP != 0;
                        // POLLHUP / POLLERR still warrant one more read: master often
                        // still holds the last few bytes, and only after reading
                        // empty does read give 0 (macOS) or EIO (Linux).
                        match master.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => lock(&sink).push(&chunk[..n]),
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            // Non-blocking + hangup = really nothing left; without
                            // this check a persistent POLLHUP spins in place.
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                if hung_up {
                                    break;
                                }
                                continue;
                            }
                            // Other errors (all slaves closed gives EIO on Linux) mean end of stream.
                            Err(_) => break,
                        }
                    }
                    flag.store(true, Ordering::Release);
                })
                .map_err(|source| Error::Thread { what: "pty-master", source })?;
            Ok(ThreadSlot { done, handle: Some(handle) })
        }

        /// Write req.stdin content to master, i.e. "a human typed these lines into the terminal".
        ///
        /// Three rules that differ from pipe mode:
        ///
        /// - master is non-blocking; writing when full (the child is not reading)
        ///   yields EAGAIN, so poll-and-retry here instead of one write_all like
        ///   the pipe path.
        /// - **No extra EOF**: a terminal has no "close one half" way to express
        ///   EOF; closing master hangs up the whole session. To end an interactive
        ///   program, put the exit command / Ctrl-D equivalent into the payload.
        /// - A hard 5-second cap: the child may never read stdin, and the thread
        ///   must not hang on that forever.
        fn spawn_pty_stdin_writer(payload: String, mut master: File) -> Result<ThreadSlot> {
            const WRITE_BUDGET: Duration = Duration::from_secs(5);
            let done = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&done);
            let handle = thread::Builder::new()
                .name("unified_exec-pty-stdin".to_string())
                .spawn(move || {
                    let deadline = Instant::now() + WRITE_BUDGET;
                    let mut rest = payload.as_bytes();
                    while !rest.is_empty() {
                        match master.write(rest) {
                            Ok(0) => break,
                            Ok(n) => rest = &rest[n..],
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(2));
                            }
                            // Child already exited or the terminal hung up: normal settling, do not propagate.
                            Err(_) => break,
                        }
                    }
                    let _ = master.flush();
                    flag.store(true, Ordering::Release);
                })
                .map_err(|source| Error::Thread { what: "pty-stdin", source })?;
            Ok(ThreadSlot { done, handle: Some(handle) })
        }
    }

    /// unix without platform-native: libc and the PTY APIs are not compiled in;
    /// same names, same signatures, always [Error::Unsupported].
    #[cfg(not(feature = "platform-native"))]
    mod imp {
        use super::super::*;

        pub(crate) fn start(_cmd: Command, _req: ExecRequest) -> Result<ExecHandle> {
            Err(Error::Unsupported("PTY requires platform-native on unix"))
        }

        pub(crate) fn resize(
            _master: Option<&std::fs::File>,
            _rows: u16,
            _cols: u16,
        ) -> Result<()> {
            Err(Error::Unsupported("PTY requires platform-native on unix"))
        }
    }

    pub(crate) use imp::*;
}

/// Non-unix: no PTY backend (Windows needs the whole ConPTY handle + thread
/// model), so honestly return [Error::Unsupported] instead of passing pipes off
/// as a terminal.
#[cfg(not(unix))]
mod pty {
    use super::*;

    pub(crate) fn start(_cmd: Command, _req: ExecRequest) -> Result<ExecHandle> {
        Err(Error::Unsupported("PTY requires platform-native on unix"))
    }

    pub(crate) fn resize(
        _master: Option<&std::fs::File>,
        _rows: u16,
        _cols: u16,
    ) -> Result<()> {
        Err(Error::Unsupported("PTY requires platform-native on unix"))
    }
}

// ---------------------------------------------------------------------------
// Small utilities
// ---------------------------------------------------------------------------

/// Lock a buffer, tolerating poisoning (a reader-thread panic must not make the
/// whole handle unusable; the buffer itself stays self-consistent).
fn lock(buffer: &Arc<Mutex<OutputBuffer>>) -> std::sync::MutexGuard<'_, OutputBuffer> {
    buffer.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cwd must be confirmed usable before spawn; otherwise spawn only gives a
/// NotFound without a path.
fn ensure_dir(dir: &Path) -> Result<()> {
    let meta = std::fs::metadata(dir).map_err(|source| Error::Cwd {
        path: dir.display().to_string(),
        source,
    })?;
    if !meta.is_dir() {
        return Err(Error::Cwd {
            path: dir.display().to_string(),
            source: std::io::Error::other("this path is not a directory"),
        });
    }
    Ok(())
}

/// Generate the handle id: exec-<pid>-<seq> with a process-local counter. No
/// uuid dependency; good enough and easy to read.
fn next_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    format!("exec-{}-{n}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Default test request: 10s timeout, 8 KiB output cap, no pty, foreground.
    fn spec(program: &str, args: &[&str]) -> ExecRequest {
        ExecRequest {
            program: program.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            timeout_ms: 10_000,
            max_output_bytes: 8 * 1024,
            ..ExecRequest::default()
        }
    }

    /// Poll until not Running, or until the deadline.
    fn poll_until_done(handle: &mut ExecHandle, limit: Duration) -> Poll {
        let deadline = Instant::now() + limit;
        loop {
            let seen = poll(handle).expect("poll must not fail on a normal child");
            if !matches!(seen, Poll::Running) {
                return seen;
            }
            if Instant::now() >= deadline {
                return Poll::Running;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    // -- Pure logic: truncation --------------------------------------------

    #[test]
    fn truncate_keeps_short_output_intact() {
        let out = truncate_output(b"hello", 16);
        assert_eq!(out.text, "hello");
        assert_eq!(out.omitted_bytes, 0);
        assert_eq!(out.kept_bytes, 5);
        assert!(!out.is_truncated());
    }

    #[test]
    fn truncate_keeps_head_and_tail_with_omitted_count() {
        let body: Vec<u8> = (0..100u8).map(|i| b'a' + (i % 26)).collect();
        let out = truncate_output(&body, 20);

        assert_eq!(out.omitted_bytes, 100 - 20);
        assert_eq!(out.kept_bytes, 20);
        assert!(out.is_truncated());
        // The first and last 10 bytes must survive verbatim.
        let head = String::from_utf8(body[..10].to_vec()).expect("ascii head");
        let tail = String::from_utf8(body[90..].to_vec()).expect("ascii tail");
        assert!(out.text.starts_with(&head), "head corrupted: {:?}", out.text);
        assert!(out.text.ends_with(&tail), "tail corrupted: {:?}", out.text);
        assert!(out.text.contains("80 bytes omitted"), "marker must state the omitted amount: {:?}", out.text);
    }
    /// v3.0.6 (P1): the head stops at an arbitrary BYTE (half the budget), so a
    /// multi-byte character can straddle head/tail. Decoding the halves
    /// separately turned that one character into replacement glyphs.
    #[test]
    fn a_character_split_at_the_head_boundary_is_not_mangled() {
        let mut buf = OutputBuffer::new(32 * 1024);
        // head_cap is 16 KiB; stop one byte short so 1 byte of a CJK char lands in
        // the head and the other 2 in the tail.
        let mut body = vec![b'a'; 16 * 1024 - 1];
        body.extend_from_slice("\u{4e2d}".as_bytes());
        let len = body.len();
        buf.push(&body);
        let out = buf.rendered();
        assert_eq!(out.omitted_bytes, 0, "nothing was dropped");
        assert!(
            !out.text.contains('\u{FFFD}'),
            "a character split across the buffer boundary must not become U+FFFD: {:?}",
            &out.text[out.text.len().saturating_sub(12)..]
        );
        assert!(out.text.ends_with('\u{4e2d}'), "the character must survive whole");
        assert_eq!(out.text.len(), len);
    }

    #[test]
    fn truncate_does_not_split_utf8_characters() {
        // 8 three-byte characters, 24 bytes total; the cut must land mid-character.
        let body = "\u{4e16}\u{754c}\u{4e16}\u{754c}\u{4e16}\u{754c}\u{4e16}\u{754c}".as_bytes();
        let out = truncate_output(body, 8);

        assert!(!out.text.contains('\u{FFFD}'), "must not contain replacement characters: {:?}", out.text);
        assert!(out.text.starts_with('\u{4e16}'), "head must start on a whole character: {:?}", out.text);
        assert!(out.text.ends_with('\u{754c}'), "tail must end on a whole character boundary: {:?}", out.text);
        assert!(out.omitted_bytes > 0);
    }

    #[test]
    fn truncate_with_zero_budget_reports_everything_omitted() {
        let out = truncate_output(b"abcdef", 0);
        assert_eq!(out.kept_bytes, 0);
        assert_eq!(out.omitted_bytes, 6);
        assert!(out.text.contains("6 bytes omitted"));
    }

    #[test]
    fn truncate_at_exact_boundary_is_not_truncated() {
        let out = truncate_output(b"12345678", 8);
        assert_eq!(out.text, "12345678");
        assert_eq!(out.omitted_bytes, 0);
        assert!(!out.text.contains("omitted"));
    }

    // -- Pure logic: timeouts ----------------------------------------------

    #[test]
    fn has_timed_out_treats_zero_as_unlimited() {
        assert!(!has_timed_out(Duration::from_secs(3600), 0));
        assert_eq!(timeout_remaining(Duration::from_secs(3600), 0), None);
    }

    #[test]
    fn timeout_arithmetic_boundaries() {
        assert!(!has_timed_out(Duration::from_millis(99), 100));
        assert!(has_timed_out(Duration::from_millis(100), 100));
        assert_eq!(
            timeout_remaining(Duration::from_millis(40), 100),
            Some(Duration::from_millis(60))
        );
        assert_eq!(timeout_remaining(Duration::from_millis(140), 100), None);
        // The two pure functions must agree.
        assert_eq!(
            has_timed_out(Duration::from_millis(140), 100),
            timeout_remaining(Duration::from_millis(140), 100).is_none()
        );
    }

    // -- Real processes ----------------------------------------------------

    #[test]
    fn echo_stdout_is_captured_and_exit_zero() {
        let mut handle = start(spec("echo", &["hello-close"])).expect("echo should start");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(matches!(seen, Poll::Exited { code: Some(0) }), "got: {seen:?}");
        assert!(handle.stdout().text.contains("hello-close"));
        assert_eq!(handle.stderr().text, "");
        assert!(handle.duration() > Duration::ZERO);
        assert!(handle.ended_at.is_some());
    }

    #[test]
    fn non_zero_exit_code_is_reported() {
        let mut handle = start(spec("sh", &["-c", "exit 3"])).expect("sh should start");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(3), "got: {seen:?}");
        assert!(seen.is_exited());
    }

    #[test]
    fn stderr_is_captured_separately() {
        let mut handle = start(spec("sh", &["-c", "printf err-text >&2"])).expect("sh should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(
            handle.stderr().text.contains("err-text"),
            "stderr: {:?}",
            handle.stderr().text
        );
        assert_eq!(handle.stdout().text, "");
        assert_eq!(handle.captured_stdout_bytes(), 0);
        assert!(handle.captured_stderr_bytes() > 0);
    }

    #[test]
    fn sleep_past_timeout_reports_timed_out() {
        let mut request = spec("sleep", &["5"]);
        request.timeout_ms = 150;
        let mut handle = start(request).expect("sleep should start");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut timed_out = false;
        while Instant::now() < deadline {
            match poll(&mut handle).expect("poll") {
                Poll::TimedOut => {
                    timed_out = true;
                    break;
                }
                Poll::Running => thread::sleep(Duration::from_millis(5)),
                Poll::Exited { code } => panic!("sleep 5 must not exit within 150ms: {code:?}"),
            }
        }
        assert!(timed_out, "TimedOut must be reported after 150ms");
        assert!(handle.ended_at.is_none(), "TimedOut is not final; no exit time should be recorded");

        kill(&mut handle).expect("kill should succeed");
        match poll(&mut handle).expect("poll after kill") {
            Poll::Exited { code } => assert_ne!(code, Some(0), "a SIGKILLed process must not report 0"),
            other => panic!("after kill the state must be Exited, got {other:?}"),
        }
    }

    #[test]
    fn kill_preserves_output_produced_before_it() {
        // Use /bin/echo (an external program; its write does not go through the
        // shell's stdio buffering) to make sure the line is already in the pipe
        // before the kill.
        let mut handle =
            start(spec("sh", &["-c", "/bin/echo before-sleep; sleep 5"])).expect("sh should start");
        thread::sleep(Duration::from_millis(150));
        kill(&mut handle).expect("kill should succeed");

        match poll(&mut handle).expect("poll") {
            Poll::Exited { code } => assert_ne!(code, Some(0)),
            other => panic!("after kill the state must be Exited, got {other:?}"),
        }
        assert!(
            handle.stdout().text.contains("before-sleep"),
            "output produced before the kill must be kept, got: {:?}",
            handle.stdout().text
        );
    }

    #[test]
    fn kill_after_exit_is_a_noop() {
        let mut handle = start(spec("echo", &["done"])).expect("echo should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        // Already exited: kill must be idempotent and must not lose output.
        kill(&mut handle).expect("kill on an exited handle should be a no-op");
        assert!(handle.stdout().text.contains("done"));
        assert!(matches!(poll(&mut handle).expect("poll"), Poll::Exited { code: Some(0) }));
    }

    #[test]
    fn large_output_is_truncated_with_marker() {
        let mut request = spec(
            "sh",
            &[
                "-c",
                "i=0; while [ $i -lt 3000 ]; do echo \"line $i pppppppppppppppppppp\"; i=$((i+1)); done",
            ],
        );
        request.max_output_bytes = 1024;
        let mut handle = start(request).expect("sh should start");
        let seen = poll_until_done(&mut handle, Duration::from_secs(20));
        assert_eq!(seen.exit_code(), Some(0), "got: {seen:?}");

        let out = handle.stdout();
        assert!(handle.captured_stdout_bytes() > 1024, "total must far exceed the cap");
        assert!(out.is_truncated(), "truncation must be flagged");
        assert!(out.kept_bytes <= 1024, "kept bytes must not exceed the cap: {}", out.kept_bytes);
        assert!(out.text.contains("line 0 "), "head must keep the first line");
        assert!(out.text.contains("line 2999"), "tail must keep the last line");
        assert!(out.text.contains("omitted"), "an omission marker is required");
    }

    #[test]
    fn unicode_output_survives_round_trip() {
        let mut handle = start(spec("echo", &["h\u{e9}llo \u{4e16}\u{754c} \u{2713}"])).expect("echo should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        let text = handle.stdout().text;
        assert!(text.contains("h\u{e9}llo \u{4e16}\u{754c} \u{2713}"), "actual: {text:?}");
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn empty_program_is_rejected() {
        assert!(matches!(start(spec("", &[])), Err(Error::EmptyProgram)));
    }

    #[test]
    fn whitespace_program_is_rejected() {
        assert!(matches!(start(spec("   ", &[])), Err(Error::EmptyProgram)));
    }

    #[test]
    fn missing_cwd_is_rejected() {
        let mut request = spec("echo", &["x"]);
        request.cwd = Some(PathBuf::from("/tmp/close-unified-exec-missing-dir-9f3a"));
        assert!(matches!(start(request), Err(Error::Cwd { .. })));
    }

    #[test]
    fn missing_program_is_a_spawn_error() {
        match start(spec("close-no-such-binary-xyz", &[])) {
            Err(Error::Spawn { program, source }) => {
                assert_eq!(program, "close-no-such-binary-xyz");
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("expected a Spawn error, got: {other:?}"),
        }
    }

    #[test]
    fn env_is_passed_to_the_child() {
        let mut request = spec("sh", &["-c", "printf %s \"$CLOSE_UNIFIED_EXEC_PROBE\""]);
        request.env =
            vec![("CLOSE_UNIFIED_EXEC_PROBE".to_string(), "probe-value".to_string())];
        let mut handle = start(request).expect("sh should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(
            handle.stdout().text.contains("probe-value"),
            "stdout: {:?}",
            handle.stdout().text
        );
    }

    #[test]
    fn stdin_is_written_to_the_child() {
        let mut request = spec("sh", &["-c", "cat"]);
        request.stdin = Some("ping-pong\n".to_string());
        let mut handle = start(request).expect("sh should start");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "cat should exit normally once stdin closes");
        assert!(
            handle.stdout().text.contains("ping-pong"),
            "stdout: {:?}",
            handle.stdout().text
        );
    }

    #[test]
    fn cwd_is_honoured() {
        let dir = tempfile::Builder::new()
            .prefix("close-unified-exec-cwd-")
            .tempdir_in("/tmp")
            .expect("create temp dir under /tmp");
        let mut request = spec("sh", &["-c", "pwd -P"]);
        request.cwd = Some(dir.path().to_path_buf());

        let mut handle = start(request).expect("sh should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));

        let expected = std::fs::canonicalize(dir.path()).expect("canonicalize temp dir");
        let printed = handle.stdout().text.trim().to_string();
        assert_eq!(
            Path::new(&printed),
            expected.as_path(),
            "pwd should land in the requested cwd, got: {printed:?}"
        );
    }

    #[test]
    fn background_execution_ignores_the_deadline() {
        let mut request = spec("sleep", &["5"]);
        request.timeout_ms = 50;
        request.background = true;
        let mut handle = start(request).expect("sleep should start");

        thread::sleep(Duration::from_millis(200));
        assert!(
            matches!(poll(&mut handle).expect("poll"), Poll::Running),
            "background runs must not report TimedOut for a passed deadline"
        );

        kill(&mut handle).expect("kill should succeed");
    }

    #[test]
    fn three_concurrent_processes_finish_independently() {
        let mut handles: Vec<ExecHandle> = Vec::new();
        for i in 0..3u32 {
            let token = format!("worker-{i}");
            let request = spec("echo", &[token.as_str()]);
            handles.push(start(request).expect("concurrent starts should succeed"));
        }

        for (i, mut handle) in handles.into_iter().enumerate() {
            let seen = poll_until_done(&mut handle, Duration::from_secs(10));
            assert_eq!(seen.exit_code(), Some(0), "process {i}: {seen:?}");
            let expected = format!("worker-{i}");
            assert!(
                handle.stdout().text.contains(&expected),
                "output of process {i} got crossed: {:?}",
                handle.stdout().text
            );
        }
    }

    // -- PTY (unix uses a real PTY; non-unix must be Unsupported) -----------

    /// Turn on pty on the default request: all other fields (10s timeout, 8 KiB
/// cap, foreground) stay unchanged.
    fn pty_spec(program: &str, args: &[&str]) -> ExecRequest {
        ExecRequest { pty: true, ..spec(program, args) }
    }

    /// Use ps to check whether the process is alive. A zombie (stat starts with Z)
    /// counts as dead -- after SIGKILL the process briefly exists as a zombie
    /// until the parent reaps it; that is not a survivor.
    #[cfg(all(feature = "platform-native", unix))]
    fn process_is_running(pid: u32) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps should be available");
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    /// Wait until the pid file holds a parseable pid and return it; None on timeout.
    #[cfg(all(feature = "platform-native", unix))]
    fn read_pid_file(path: &Path, limit: Duration) -> Option<u32> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    return Some(pid);
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_echo_runs_and_captures_output() {
        let mut handle = start(pty_spec("sh", &["-c", "echo hello"])).expect("PTY should start");
        assert!(handle.pty, "the handle must remember this is a PTY");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "got: {seen:?}");
        assert!(
            handle.stdout().text.contains("hello"),
            "stdout: {:?}",
            handle.stdout().text
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_children_see_a_real_tty() {
        // test -t is isatty(3). This fails forever in pipe mode, which also proves
        // the "no lying" property.
        let mut handle = start(pty_spec("sh", &["-c", "test -t 0 && test -t 1 && echo tty-ok"]))
            .expect("PTY should start");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(
            seen.exit_code(),
            Some(0),
            "isatty says false, so stdio is not on the slave: {:?}",
            handle.stdout().text
        );
        assert!(handle.stdout().text.contains("tty-ok"));
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_has_a_controlling_terminal_and_default_window_size() {
        // tty prints the controlling terminal path; stty size reads rows/columns.
        let mut handle = start(pty_spec("sh", &["-c", "tty; stty size"])).expect("PTY should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        let text = handle.stdout().text.clone();
        assert!(text.contains("/dev/tty"), "controlling terminal not available: {text:?}");
        assert!(text.contains("24 80"), "default window should be 24x80, got: {text:?}");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_interactive_shell_reads_stdin_and_exits_on_exit() {
        // The output must differ from the echo: terminal echo repeats the input
        // verbatim, and "pty-ran" only appears when printf actually ran.
        let mut request = pty_spec("sh", &[]);
        request.stdin = Some("printf 'pty-ran %s\\n' ok\nexit\n".to_string());
        let mut handle = start(request).expect("interactive sh should start");

        let seen = poll_until_done(&mut handle, Duration::from_secs(10));
        assert!(seen.is_exited(), "must exit after the exit input, got: {seen:?}");
        assert_eq!(seen.exit_code(), Some(0), "exit should return 0");
        assert!(
            handle.stdout().text.contains("pty-ran ok"),
            "stdin did not reach the child: {:?}",
            handle.stdout().text
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_resize_updates_the_window_size() {
        let mut handle =
            start(pty_spec("sh", &["-c", "sleep 0.4; stty size"])).expect("PTY should start");
        handle.resize(30, 100).expect("resize should succeed");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "got: {seen:?}");
        assert!(
            handle.stdout().text.contains("30 100"),
            "resize did not take effect: {:?}",
            handle.stdout().text
        );
        // 0x0 is a kernel-allowed boundary value: it must not panic and must not
        // be silently rejected.
        assert!(
            handle.resize(0, 0).is_ok(),
            "0 rows x 0 cols must pass through as given instead of erroring"
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_timeout_reports_timed_out_then_kill_ends_it() {
        let mut request = pty_spec("sh", &["-c", "sleep 5"]);
        request.timeout_ms = 200;
        let mut handle = start(request).expect("PTY should start");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut timed_out = false;
        while Instant::now() < deadline {
            match poll(&mut handle).expect("poll") {
                Poll::TimedOut => {
                    timed_out = true;
                    break;
                }
                Poll::Running => thread::sleep(Duration::from_millis(5)),
                Poll::Exited { code } => panic!("sleep 5 must not exit within 200ms: {code:?}"),
            }
        }
        assert!(timed_out, "TimedOut must be reported once past the deadline");
        assert!(handle.ended_at.is_none(), "TimedOut is not final");

        kill(&mut handle).expect("kill should succeed");
        let seen = poll(&mut handle).expect("poll after kill");
        assert!(seen.is_exited(), "state after kill must be final: {seen:?}");
        assert_ne!(seen.exit_code(), Some(0), "a SIGKILLed process must not report 0");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_kill_takes_down_the_whole_process_group() {
        let dir = tempfile::Builder::new()
            .prefix("close-unified-exec-pty-pg-")
            .tempdir_in("/tmp")
            .expect("create temp dir under /tmp");
        let pidfile = dir.path().join("grandchild.pid");
        // A non-interactive sh does not enable job control, so the background sleep
        // shares sh's group; after sh runs setsid itself the group id == sh's pid,
        // so kill(-pid) must take it down too.
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let mut handle = start(pty_spec("sh", &["-c", &script])).expect("PTY should start");

        let grandchild = read_pid_file(&pidfile, Duration::from_secs(5)).expect("grandchild did not write its pid");
        assert!(
            process_is_running(grandchild),
            "grandchild {grandchild} should be alive before the kill"
        );

        kill(&mut handle).expect("kill should succeed");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if !process_is_running(grandchild) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "grandchild {grandchild} still running after the process-group kill (kill only took the direct child)"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_unicode_output_round_trips() {
        let mut handle =
            start(pty_spec("sh", &["-c", "printf 'h\u{e9}llo \u{4e16}\u{754c} \u{2713}\\n'"])).expect("PTY should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        let text = handle.stdout().text.clone();
        assert!(text.contains("h\u{e9}llo \u{4e16}\u{754c} \u{2713}"), "actual: {text:?}");
        assert!(!text.contains('\u{FFFD}'), "must not contain replacement characters: {text:?}");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_folds_stderr_into_the_master() {
        let mut handle =
            start(pty_spec("sh", &["-c", "printf err-only >&2"])).expect("PTY should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(
            handle.stdout().text.contains("err-only"),
            "under a PTY stderr must merge into master: {:?}",
            handle.stdout().text
        );
        assert_eq!(
            handle.stderr().text, "",
            "PTY mode has no separate stderr channel; it must not be recorded twice"
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_kill_after_exit_is_a_noop() {
        let mut handle = start(pty_spec("sh", &["-c", "echo done"])).expect("PTY should start");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "got: {seen:?}");
        kill(&mut handle).expect("kill on an exited PTY handle should be a no-op");
        assert!(handle.stdout().text.contains("done"));
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_background_ignores_the_deadline() {
        let mut request = pty_spec("sh", &["-c", "sleep 5"]);
        request.timeout_ms = 50;
        request.background = true;
        let mut handle = start(request).expect("PTY should start");

        thread::sleep(Duration::from_millis(200));
        assert!(
            matches!(poll(&mut handle).expect("poll"), Poll::Running),
            "background runs must not report TimedOut for a passed deadline"
        );
        kill(&mut handle).expect("kill should succeed");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_env_and_cwd_are_honoured() {
        let dir = tempfile::Builder::new()
            .prefix("close-unified-exec-pty-cwd-")
            .tempdir_in("/tmp")
            .expect("create temp dir under /tmp");
        let mut request =
            pty_spec("sh", &["-c", "printf '%s@%s\\n' \"$CLOSE_PTY_PROBE\" \"$(pwd -P)\""]);
        request.env = vec![("CLOSE_PTY_PROBE".to_string(), "pty-env".to_string())];
        request.cwd = Some(dir.path().to_path_buf());

        let mut handle = start(request).expect("PTY should start");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));

        let text = handle.stdout().text.clone();
        assert!(text.contains("pty-env@"), "env did not reach the child: {text:?}");
        let expected = std::fs::canonicalize(dir.path()).expect("canonicalize temp dir");
        assert!(
            text.contains(expected.to_string_lossy().as_ref()),
            "cwd did not take effect (got: {text:?}, expected to contain {})",
            expected.display()
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_works_through_start_prepared() {
        // Policy must be applied while constructing the Command, so start_prepared
        // + pty is a real call path.
        let mut cmd = Command::new(TEST_SHELL);
        cmd.arg("-c").arg("echo prepared-pty");
        let mut handle = start_prepared(cmd, pty_spec("ignored", &[]))
            .expect("start_prepared should support pty");
        assert!(handle.pty);
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "got: {seen:?}");
        assert!(handle.stdout().text.contains("prepared-pty"));
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_poll_reports_running_before_exit() {
        let mut handle = start(pty_spec("sh", &["-c", "sleep 0.3"])).expect("PTY should start");
        assert!(matches!(poll(&mut handle).expect("poll"), Poll::Running));
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "got: {seen:?}");
    }

    /// Regression for the non-PTY path: in pipe mode isatty must be false and the
/// pty flag must be false.
    #[test]
    fn pipe_mode_is_not_a_tty() {
        let mut handle = start(spec("sh", &["-c", "test -t 1 || echo pipe-ok"]))
            .expect("sh should start");
        assert!(!handle.pty, "a pipe handle must not claim to be a PTY");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(handle.stdout().text.contains("pipe-ok"));
    }

    /// A pipe handle has no window to resize: it must be Unsupported, not fake success.
    #[test]
    fn resize_on_a_pipe_handle_is_unsupported() {
        let mut handle = start(spec("sleep", &["5"])).expect("sleep should start");
        match handle.resize(24, 80) {
            Err(Error::Unsupported(_)) => {}
            other => panic!("pipe-handle resize must be Unsupported, got: {other:?}"),
        }
        kill(&mut handle).expect("kill should succeed");
    }

    /// With the feature enabled but on non-unix: a pty request must be honestly
/// rejected (a guard paired with the unix real implementation).
    #[cfg(all(feature = "platform-native", not(unix)))]
    #[test]
    fn pty_is_unsupported_off_unix() {
        match start(pty_spec("sh", &["-c", "echo hi"])) {
            Err(Error::Unsupported(_)) => {}
            other => panic!("pty on a non-unix platform must be Unsupported, got: {other:?}"),
        }
    }

    /// Default build: no PTY backend compiled in, so a pty request must fail naming
    /// the missing feature; the non-PTY path in the same build keeps working
    /// (covered by pipe_mode_is_not_a_tty below).
    #[cfg(not(feature = "platform-native"))]
    #[test]
    fn pty_without_the_feature_is_an_explicit_error() {
        let request = ExecRequest { pty: true, ..spec("sh", &["-c", "echo hi"]) };
        match start(request) {
            Err(Error::Unsupported(message)) => assert!(
                message.contains("platform-native"),
                "the error must name the missing feature, got: {message}"
            ),
            other => panic!("pty without platform-native must be Unsupported, got: {other:?}"),
        }
        // resize is equally honest: without a PTY backend there is no window to resize.
        let mut handle = start(spec("echo", &["ok"])).expect("the non-PTY path must keep working");
        match handle.resize(24, 80) {
            Err(Error::Unsupported(message)) => {
                assert!(message.contains("platform-native"), "actual: {message}")
            }
            other => panic!("resize in the default build must report Unsupported, got: {other:?}"),
        }
        kill(&mut handle).expect("kill should succeed");
    }

    #[test]
    fn poll_is_idempotent_after_exit() {
        let mut handle = start(spec("echo", &["stable"])).expect("echo should start");
        let first = poll_until_done(&mut handle, Duration::from_secs(5));
        let second = poll(&mut handle).expect("repeated poll should not fail");

        assert_eq!(first, second);
        assert_eq!(second.exit_code(), Some(0));
        assert_eq!(handle.captured_stdout_bytes(), 7, "stable\\n is 7 bytes total");
    }
}

// Portable shell for the unit tests: the pair keeps every target compiling,
// which is what platform-audit.py requires.
#[cfg(unix)]
const TEST_SHELL: &str = "/bin/sh";
#[cfg(not(unix))]
const TEST_SHELL: &str = "cmd";
