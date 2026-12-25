//! stdio transport: a child process speaks newline-delimited JSON-RPC.
//!
//! This is the transport every MCP revision supports and the one used by
//! `npx`/`uvx`-style servers. Framing is one JSON-RPC message per line. Big
//! servers write a single line per message, so a line-oriented reader is enough
//! -- but the reader runs on its own thread so that (a) a caller can bound its
//! wait with a deadline and (b) the dispatcher stays responsive while the server
//! is quiet.
//!
//! # Process lifetime
//!
//! A server that exits is reported, never ignored: the stdout pump notices EOF,
//! reaps the child and forwards a reason that includes the exit status and the
//! last few stderr lines. That reason becomes the error of every request still
//! waiting, so a crashed server can never hang an agent turn. Dropping the
//! transport (or calling Teardown) kills the child, which unblocks the pump.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Teardown, Transport, TransportError};

/// How many trailing stderr lines are quoted in an error message.
const STDERR_TAIL: usize = 12;

/// How long `describe_exit` watches for a child that closed stdout but has not
/// exited yet. Bounded so a lingering server cannot park the reader thread, and
/// short because the usual case is an immediate reap.
const EXIT_OBSERVE_TIMEOUT: Duration = Duration::from_millis(300);

/// One item produced by the stdout pump.
enum Event {
    Line(String),
    Closed(String),
}

struct ChildSlot {
    child: Option<Child>,
    exit: Option<String>,
}

/// A spawnable handle that can kill the child from another thread (the session
/// thread owns the transport; the owner thread holds this).
#[derive(Clone)]
struct ProcessHandle {
    slot: Arc<Mutex<ChildSlot>>,
    tail: Arc<Mutex<VecDeque<String>>>,
}

impl ProcessHandle {
    fn kill(&self) {
        let mut slot = match self.slot.lock() {
            Ok(s) => s,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(mut child) = slot.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            slot.exit.get_or_insert_with(|| "stdio server killed by client".to_string());
        }
    }

    /// Describe why the child is gone, without ever blocking on the slot lock.
    ///
    /// The old version called `wait()` while holding the slot, so a child that
    /// closed stdout but kept running made this block forever - and `kill()`
    /// needs the same slot to take the child out, so it blocked behind it and the
    /// process could never be terminated (MCP-007). Now the lock is only held
    /// around a non-blocking `try_wait`, and the wait itself is bounded.
    fn describe_exit(&self) -> String {
        let deadline = std::time::Instant::now() + EXIT_OBSERVE_TIMEOUT;
        loop {
            let observed = {
                let mut slot = match self.slot.lock() {
                    Ok(s) => s,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if let Some(reason) = &slot.exit {
                    return reason.clone();
                }
                match slot.child.as_mut() {
                    None => Some("stdio server closed its stdout".to_string()),
                    Some(child) => match child.try_wait() {
                        Ok(Some(status)) => Some(format!("stdio server exited ({status})")),
                        Ok(None) => None,
                        Err(e) => Some(format!("stdio server could not be reaped: {e}")),
                    },
                }
            };
            if let Some(described) = observed {
                let mut slot = match self.slot.lock() {
                    Ok(s) => s,
                    Err(poisoned) => poisoned.into_inner(),
                };
                slot.exit.get_or_insert_with(|| described.clone());
                return described;
            }
            if std::time::Instant::now() >= deadline {
                // It closed stdout but is still alive; saying so is honest, and
                // kill() can still take it out between two polls.
                return "stdio server closed its stdout but is still running".to_string();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn tail(&self) -> Vec<String> {
        match self.tail.lock() {
            Ok(t) => t.iter().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().iter().cloned().collect(),
        }
    }

    /// "...; stderr: line1 | line2" or an empty string when stderr was silent.
    fn diagnostics(&self) -> String {
        let tail = self.tail();
        if tail.is_empty() {
            return String::new();
        }
        format!("; stderr: {}", tail.join(" | "))
    }
}

/// MCP server over a child process's stdin/stdout.
pub struct StdioTransport {
    stdin: ChildStdin,
    rx: Receiver<Event>,
    process: ProcessHandle,
    /// The reason reported the last time the stream ended, replayed for later
    /// reads so a caller that polls twice sees the same cause.
    closed: Option<String>,
}

impl StdioTransport {
    /// Spawn a server and start pumping its stdout.
    ///
    /// `env` entries are added to the inherited environment (the MCP spec says
    /// servers inherit the client's environment).
    pub fn spawn(command: &str, args: &[String], env: &[(String, String)]) -> anyhow::Result<Self> {
        Self::spawn_with_cwd(command, args, env, None)
    }

    /// Spawn a server with an optional working directory.
    pub fn spawn_with_cwd(
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&str>,
    ) -> anyhow::Result<Self> {
        if command.trim().is_empty() {
            anyhow::bail!("mcp: refusing to spawn a server with an empty command");
        }
        let mut cmd = Command::new(command);
        if let Some(dir) = cwd.filter(|d| !d.trim().is_empty()) {
            cmd.current_dir(dir);
        }
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // stderr is piped so a crash reason can quote it instead of vanishing.
            .stderr(Stdio::piped());
        // v3.0 R8-H4: the server inherits our environment by spec, so inherited
        // credentials are removed here. Explicit per-server `env` entries are
        // applied AFTER the scrub so user configuration survives even when the
        // key name looks like a secret (v3.1 P1): a GITHUB_TOKEN the user put in
        // mcp.json must reach the server, while an inherited GITHUB_TOKEN from
        // the parent shell is still removed.
        close_core::util::scrub_secret_env(&mut cmd);
        for (key, value) in env {
            cmd.env(key, value);
        }
        crate::util_hide_console(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("mcp: spawning '{command}' failed: {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("mcp: no stdin pipe"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("mcp: no stdout pipe"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow::anyhow!("mcp: no stderr pipe"))?;

        let process = ProcessHandle {
            slot: Arc::new(Mutex::new(ChildSlot { child: Some(child), exit: None })),
            tail: Arc::new(Mutex::new(VecDeque::new())),
        };

        // stderr pump: keep a bounded tail for diagnostics.
        {
            let handle = process.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let line = line.trim_end().to_string();
                    if line.is_empty() {
                        continue;
                    }
                    tracing::debug!(target: "close_mcp::stdio", "server stderr: {line}");
                    let mut tail = match handle.tail.lock() {
                        Ok(t) => t,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if tail.len() == STDERR_TAIL {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            });
        }

        // stdout pump: announce EOF (with the exit reason) instead of going quiet.
        let (tx, rx) = channel();
        {
            let handle = process.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut buf = String::new();
                    match reader.read_line(&mut buf) {
                        Ok(0) => {
                            let reason = format!("{}{}", handle.describe_exit(), handle.diagnostics());
                            let _ = tx.send(Event::Closed(reason));
                            return;
                        }
                        Ok(_) => {
                            let line = buf.trim_end_matches(['\n', '\r']).to_string();
                            if line.is_empty() {
                                continue;
                            }
                            if tx.send(Event::Line(line)).is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            let reason = format!("reading the stdio server failed: {e}{}", handle.diagnostics());
                            let _ = tx.send(Event::Closed(reason));
                            return;
                        }
                    }
                }
            });
        }

        Ok(Self { stdin, rx, process, closed: None })
    }

    /// The last few stderr lines the server wrote (for diagnostics and tests).
    pub fn stderr_tail(&self) -> Vec<String> {
        self.process.tail()
    }

    /// The child's exit description once it has been observed.
    pub fn exit_description(&self) -> String {
        self.process.describe_exit()
    }

    fn send_error(&self, context: &str, err: std::io::Error) -> anyhow::Error {
        anyhow::anyhow!("mcp: {context} ({err}){}", self.process.diagnostics())
    }
}

impl Transport for StdioTransport {
    fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
        // A write to a dead child fails with EPIPE; quote stderr so the caller
        // learns *why* the server died instead of just "broken pipe".
        self.stdin
            .write_all(line.as_bytes())
            .map_err(|e| self.send_error("writing to the stdio server failed", e))?;
        self.stdin
            .write_all(b"\n")
            .map_err(|e| self.send_error("writing to the stdio server failed", e))?;
        self.stdin
            .flush()
            .map_err(|e| self.send_error("writing to the stdio server failed", e))
    }

    fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
        self.recv_line_timeout(super::RECV_TIMEOUT)
    }

    fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
        if let Some(reason) = &self.closed {
            return Err(TransportError::closed(reason.clone()).into());
        }
        match self.rx.recv_timeout(timeout) {
            Ok(Event::Line(line)) => Ok(Some(line)),
            Ok(Event::Closed(reason)) => {
                self.closed = Some(reason.clone());
                Err(TransportError::closed(reason).into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err(TransportError::timeout(timeout).into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let reason = self
                    .closed
                    .clone()
                    .unwrap_or_else(|| "stdio reader stopped".to_string());
                self.closed = Some(reason.clone());
                Err(TransportError::closed(reason).into())
            }
        }
    }

    fn teardown(&self) -> Option<Teardown> {
        let handle = self.process.clone();
        Some(Box::new(move || handle.kill()))
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // Idempotent: teardown may already have killed it.
        self.process.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_empty_command_is_rejected_before_spawning() {
        let err = match StdioTransport::spawn("   ", &[], &[]) {
            Ok(_) => panic!("an empty command must be rejected"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("empty command"), "{err}");
    }

    #[test]
    fn a_missing_binary_reports_the_command_it_tried() {
        let err = match StdioTransport::spawn("/nonexistent/close-mcp-test", &[], &[]) {
            Ok(_) => panic!("a missing binary must be rejected"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("/nonexistent/close-mcp-test"), "{err}");
    }

    /// MCP-007: a child that closes stdout but keeps running must not hang the
    /// exit observer - and must still be killable afterwards.
    ///
    /// Unix-only fixture by necessity (`exec 1>&-` has no Windows equivalent);
    /// the code under test is the same on every platform and holds no platform
    /// specific behaviour.
    #[cfg(unix)]
    #[test]
    fn a_child_that_closed_stdout_does_not_block_the_exit_observer() {
        use std::sync::mpsc::channel as std_channel;
        use std::time::{Duration as StdDuration, Instant};
        let transport = StdioTransport::spawn(
            "sh",
            &args(&["-c", "exec 1>&-; sleep 30"]),
            &[],
        )
        .expect("spawn sh");
        let (tx, rx) = std_channel();
        std::thread::spawn(move || {
            let started = Instant::now();
            let described = transport.exit_description();
            let teardown = transport.teardown();
            let killed = teardown.map(|t| {
                t();
                Instant::now()
            });
            let _ = tx.send((described, started.elapsed(), killed.map(|k| k.elapsed())));
        });
        let (described, waited, kill_took) = match rx.recv_timeout(StdDuration::from_secs(3)) {
            Ok(v) => v,
            Err(_) => panic!("exit observation blocked for more than 3s on a live child (MCP-007)"),
        };
        assert!(waited < StdDuration::from_secs(1), "the observer must not wait on the child: {waited:?}");
        assert!(
            described.contains("still running") || described.contains("closed its stdout"),
            "{described}"
        );
        if let Some(took) = kill_took {
            assert!(took < StdDuration::from_secs(1), "kill must not wait behind the slot lock: {took:?}");
        }
    }

    // The fixture is `/bin/cat`; no POSIX path exists on Windows.
    #[cfg(unix)]
    #[test]
    fn teardown_is_idempotent_and_reports_a_kill() {
        // `cat` echoes stdin, so it stays alive until killed.
        let transport = StdioTransport::spawn("/bin/cat", &args(&[]), &[]).expect("spawn cat");
        let teardown = transport.teardown().expect("stdio has a teardown handle");
        teardown();
        teardown();
        assert!(transport.exit_description().contains("killed"), "{}", transport.exit_description());
    }
}
