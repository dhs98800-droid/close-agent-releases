//! Child-process plumbing shared by every tool that SPAWNS a program.
//!
//! Two defects of one shape were found in this directory (tool audit T-P1-12 /
//! T-P1-13):
//!
//! 1. `process_registry::kill_process_tree` kills `-<pid>` on POSIX, which only
//!    works when the child LEADS its own process group. Nothing made it one, so
//!    the group kill was a silent no-op and only the direct child died — a
//!    grandchild (rustc under cargo, a forked python, a background job started
//!    by the script) kept running and kept holding the pipes.
//!
//! 2. The reader threads were joined unconditionally. A reader owns the READ end
//!    of a pipe and only sees EOF when EVERY holder of the WRITE end has closed
//!    it, so one surviving grandchild turns `join()` into an unbounded wait: the
//!    tool never returns, the turn never ends, and Stop cannot reach it because
//!    the thread is not the one waiting on the child. The same wait happens on
//!    the NORMAL path — `cargo run` leaves the program it started holding the
//!    same pipe long after cargo itself exits.
//!
//! [`own_process_group`] fixes (1) by making the child a group leader at spawn.
//! [`OutputCollector`] fixes (2) by never joining: readers append to a shared
//! buffer and mark themselves done through a drop guard, and the caller takes a
//! snapshot after a SHORT grace period. A stuck pipe then costs milliseconds
//! instead of the turn.
//!
//! Platform neutrality: the POSIX branch is `CommandExt::process_group(0)`,
//! available on every Unix; the Windows branch is a no-op because `taskkill /T`
//! already walks the tree from the root pid. Both branches compile everywhere —
//! there is no platform-only dependency and no `cfg`-gated feature.

use std::io::{BufRead, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Make `cmd` the leader of its own process group (POSIX) so the tree kill in
/// [`crate::process_registry::kill_process_tree`] actually reaches the
/// grandchildren.
pub fn own_process_group(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 0 means "use my own pid as the group id", so `kill -<pid>` works.
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        // Windows: `taskkill /F /T /PID` walks the tree from the root pid, so
        // there is nothing to set here. The branch is written out so the
        // difference is visible and every platform still compiles this file.
        let _ = cmd;
    }
}

/// Decrements the open-reader count however the thread ends.
struct ReaderDone(Arc<AtomicUsize>);

impl Drop for ReaderDone {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One pipe's output, read on a detached thread.
///
/// The caller never blocks on EOF: [`take`](Self::take) waits at most `grace`
/// and then returns whatever has arrived. Everything is captured, nothing is
/// joined.
pub struct OutputCollector {
    text: Arc<Mutex<String>>,
    open: Arc<AtomicUsize>,
    cap: usize,
    /// P1-42: set once any byte of the stream was dropped at `cap`, so callers
    /// can say the output was truncated instead of presenting a prefix as the
    /// complete output.
    truncated: Arc<std::sync::atomic::AtomicBool>,
}

impl OutputCollector {
    /// Start reading `pipe` on a detached thread.
    ///
    /// `cap` bounds the bytes kept in memory (the old code used 2 MiB);
    /// `on_line` receives every complete line so a caller can stream it live.
    pub fn spawn(
        pipe: impl Read + Send + 'static,
        cap: usize,
        on_line: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        let text = Arc::new(Mutex::new(String::new()));
        let open = Arc::new(AtomicUsize::new(1));
        let truncated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_text = Arc::clone(&text);
        let thread_open = Arc::clone(&open);
        let thread_truncated = Arc::clone(&truncated);
        std::thread::spawn(move || {
            let _done = ReaderDone(thread_open);
            let mut reader = std::io::BufReader::new(pipe);
            let mut raw: Vec<u8> = Vec::new();
            loop {
                raw.clear();
                // v3.1.1: read_until keeps the terminator exactly as it arrived
                // (LF or CRLF) and leaves the final unterminated chunk without
                // one. split(b'\n') + "\n" used to INVENT a trailing newline for
                // a command whose last line had none.
                match reader.read_until(b'\n', &mut raw) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
                let decoded = crate::util::decode_text(&raw);
                // v3.0.10 (core hunt III): an empty line is output too. Skipping
                // it collapsed every blank line in cargo/git/python output, and
                // the cap was only checked before appending a whole line, so a
                // single long line could exceed the byte bound arbitrarily.
                on_line(&decoded);
                let mut buffer = thread_text.lock().unwrap_or_else(|e| e.into_inner());
                if append_capped_chunk(&mut buffer, &decoded, cap) {
                    thread_truncated.store(true, Ordering::Release);
                }
            }
        });
        Self { text, open, cap, truncated }
    }

    /// The configured byte cap (for callers that report truncation).
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Whether bytes after `cap` were dropped while collecting (P1-42).
    pub fn is_truncated(&self) -> bool {
        self.truncated.load(Ordering::Acquire)
    }

    /// Whether the reader has reached EOF (the write end is fully closed).
    pub fn is_closed(&self) -> bool {
        self.open.load(Ordering::Acquire) == 0
    }

    /// Wait at most `grace` for EOF, then return what has been collected.
    ///
    /// A reader blocked on a pipe that a surviving grandchild still holds stays
    /// blocked; this call does NOT wait for it. Its thread is detached, holds no
    /// lock while blocked, and its buffer is simply no longer consulted.
    pub fn take(&self, grace: Duration) -> String {
        let deadline = Instant::now() + grace;
        while !self.is_closed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.text.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Like [`take`](Self::take), and appends an explicit truncation marker when
    /// the stream exceeded `cap` while being captured (P1-42 family).
    pub fn take_with_truncation_note(&self, grace: Duration) -> String {
        let mut out = self.take(grace);
        if self.is_truncated() {
            out.push_str(&format!(
                "\n[output was truncated at {} bytes during capture; the rest was NOT captured or returned.]",
                self.cap
            ));
        }
        out
    }
}

/// Append one decoded chunk (line + its own terminator, when it had one)
/// without ever letting the buffer grow past `cap` bytes or splitting a UTF-8
/// character.
fn append_capped_chunk(buffer: &mut String, decoded: &str, cap: usize) -> bool {
    if decoded.is_empty() {
        return false;
    }
    let remaining = cap.saturating_sub(buffer.len());
    if remaining == 0 {
        return true;
    }
    if decoded.len() <= remaining {
        buffer.push_str(decoded);
        false
    } else {
        let mut cut = remaining;
        while cut > 0 && !decoded.is_char_boundary(cut) {
            cut -= 1;
        }
        buffer.push_str(&decoded[..cut]);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v3.0.10 (core hunt III): blank lines are part of the output.
    #[test]
    fn blank_lines_survive_collection() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let collector = OutputCollector::spawn(reader, 1024, Arc::new(|_: &str| {}));
        use std::io::Write;
        writer.write_all(b"alpha\n\nbeta\n").expect("write");
        drop(writer);
        let out = collector.take(Duration::from_secs(5));
        assert_eq!(out, "alpha\n\nbeta\n", "blank lines must not vanish");
    }

    /// v3.0.10 (core hunt III): the byte cap is a bound even for one very long
    /// line (the old check appended the whole line once buffer.len() < cap).
    #[test]
    fn the_byte_cap_holds_for_a_single_long_line() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let collector = OutputCollector::spawn(reader, 8, Arc::new(|_: &str| {}));
        use std::io::Write;
        writer.write_all(b"0123456789\n").expect("write");
        drop(writer);
        let out = collector.take(Duration::from_secs(5));
        assert!(out.len() <= 8, "cap 8 exceeded by a single line: {:?} ({} bytes)", out, out.len());
        assert_eq!(out, "01234567");
    }

    #[test]
    fn a_closed_pipe_is_collected_in_full() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let collector = OutputCollector::spawn(reader, 1024, Arc::new(|_: &str| {}));
        use std::io::Write;
        writer.write_all(b"alpha\nbeta\n").expect("write");
        drop(writer);
        let out = collector.take(Duration::from_secs(5));
        assert!(out.contains("alpha"), "{out}");
        assert!(out.contains("beta"), "{out}");
        assert!(collector.is_closed());
    }

    #[test]
    fn a_pipe_held_open_does_not_block_the_caller() {
        // The exact defect: the write end stays open (a grandchild holding it),
        // so EOF never comes. The old `join()` waited forever; `take` returns
        // what arrived, after the grace period.
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let collector = OutputCollector::spawn(reader, 1024, Arc::new(|_: &str| {}));
        use std::io::Write;
        writer.write_all(b"before-the-hang\n").expect("write");
        writer.flush().expect("flush");
        let started = Instant::now();
        let out = collector.take(Duration::from_millis(150));
        assert!(started.elapsed() < Duration::from_secs(3), "take must not wait for EOF");
        assert!(out.contains("before-the-hang"), "{out}");
        assert!(!collector.is_closed(), "the pipe is still held open");
        drop(writer);
    }

    /// T-P1-12/13, the hang itself: `sh` exits but the background job it left
    /// behind still holds the write end, so EOF never comes. The OLD code
    /// joined the reader thread and blocked for as long as that job lived (in
    /// the real reports: forever, because the model's Stop cannot kill a
    /// thread that is not the child).
    ///
    /// Unix-only because it needs a shell that leaves a background job behind;
    /// the collection behaviour it pins is platform-neutral.
    #[cfg(unix)]
    #[test]
    fn a_grandchild_holding_the_pipe_does_not_hang_the_caller() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("echo before-the-hang; sleep 20 & exit 0")
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn sh");
        let stdout = child.stdout.take().expect("piped stdout");
        let collector = OutputCollector::spawn(stdout, 1024, Arc::new(|_: &str| {}));
        let status = child.wait().expect("sh exits at once");
        assert!(status.success());
        let started = Instant::now();
        let out = collector.take(Duration::from_millis(500));
        assert!(started.elapsed() < Duration::from_secs(5), "take must not wait for the grandchild");
        assert!(out.contains("before-the-hang"), "the child's own output must be kept: {out}");
    }

    /// T-P1-12, the other half: `kill_process_tree` kills `-<pid>`, which only
    /// reaches the grandchildren when the child LEADS its own process group.
    /// Before this, the group kill was a silent no-op and rustc survived cargo.
    #[cfg(unix)]
    #[test]
    fn the_tree_kill_reaches_a_grandchild_because_the_child_leads_a_group() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 30 & echo $!; wait")
            .stdout(Stdio::piped());
        own_process_group(&mut cmd);
        let mut child = cmd.spawn().expect("spawn sh");
        let pid = child.id();
        let stdout = child.stdout.take().expect("piped stdout");
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .expect("the grandchild pid");
        let grandchild: i32 = line.trim().parse().expect("a numeric pid");
        let alive = || {
            Command::new("kill")
                .args(["-0", &grandchild.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        assert!(alive(), "the grandchild must be running before the kill");
        crate::process_registry::kill_process_tree(pid);
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!alive(), "the group kill must reach the grandchild (pid {grandchild})");
    }

    /// v3.1.1: a command whose last line has NO newline must come back without
    /// one; split(b'\n') + "\n" used to append a newline the process never wrote.
    #[test]
    fn an_unterminated_final_line_get_no_invented_newline() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = Arc::clone(&seen);
        let collector = OutputCollector::spawn(
            reader,
            1024,
            Arc::new(move |line: &str| seen_cb.lock().unwrap().push(line.to_string())),
        );
        use std::io::Write;
        writer.write_all(b"tail-without-newline").expect("write");
        drop(writer);
        let out = collector.take(Duration::from_secs(5));
        assert_eq!(out, "tail-without-newline", "the collector invented a trailing newline");
        let streamed = seen.lock().unwrap().join("");
        assert_eq!(streamed, "tail-without-newline", "progress callback invented a trailing newline");
    }

    /// v3.1.1: Windows CRLF reaches the buffer byte-for-byte (not normalised and
    /// not doubled).
    #[test]
    fn crlf_lines_are_kept_verbatim() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let collector = OutputCollector::spawn(reader, 1024, Arc::new(|_: &str| {}));
        use std::io::Write;
        writer.write_all(b"one\r\ntwo\r\n").expect("write");
        drop(writer);
        let out = collector.take(Duration::from_secs(5));
        assert_eq!(out, "one\r\ntwo\r\n");
    }

    #[test]
    fn the_byte_cap_holds() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        let collector = OutputCollector::spawn(reader, 8, Arc::new(|_: &str| {}));
        use std::io::Write;
        writer.write_all(b"0123456789\n").expect("write");
        drop(writer);
        let out = collector.take(Duration::from_secs(5));
        assert!(out.len() <= 16, "cap must bound the buffer, got {} bytes", out.len());
    }
}