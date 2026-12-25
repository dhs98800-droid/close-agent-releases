//! File logging for the desktop shell (v1.0.109, rotation completed in v3.0 R8-H6).
//!
//! Why this exists: `close-app` installed **no `tracing` subscriber at all**.
//! Every `tracing::warn!` in the boot / workspace / server path was compiled
//! into the binary and then discarded, and a Finder launch points stdout and
//! stderr at `/dev/null`. So when the workspace panel stopped answering, there
//! was no evidence anywhere on disk — "the panel did not answer within 12 s" was
//! the only trace, and it lived in the chat transcript.
//!
//! v3.0 R8-H6: rotation used to happen only at start-up, so one long run could
//! still fill the disk (the check ran once, and the file kept growing past it).
//! The size limit is now enforced on every write, exactly one previous file is
//! kept, and `CLOSE_LOG_DIR` decides where both live.
//!
//! `tracing_subscriber::fmt().try_init()` is used on purpose: the CLI already
//! installs a stderr subscriber, and a test binary may install its own. The
//! first one wins and the rest degrade silently instead of panicking.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;

/// Rotate at 8 MB: weeks of a normal session, small enough to attach to a bug
/// report. Two files at most, so the ceiling is 16 MB.
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// `<CLOSE_LOG_DIR or data>/logs/close-app.log` — next to the database and
/// crash.log, so a user reporting a problem has one folder to look in.
pub fn log_file() -> PathBuf {
    if let Ok(dir) = std::env::var("CLOSE_LOG_DIR") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return PathBuf::from(dir).join("close-app.log");
        }
    }
    close_core::journal::data_root().join("logs").join("close-app.log")
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut previous = path.to_path_buf();
    previous.set_extension("log.1");
    previous
}

fn open_append(path: &Path) -> Option<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
}

/// The file, its path and how much has been written to it since it was opened.
struct Sink {
    file: Option<std::fs::File>,
    path: PathBuf,
    written: u64,
}

impl Sink {
    /// Move the current file aside and start a new one. Exactly one previous
    /// generation is kept: the oldest is deleted before the rename so disk use
    /// can never grow with the number of rotations.
    /// Move the current file aside and start a new one.
    ///
    /// v3.0.6 (I-45): the new file is opened BEFORE anything is deleted. The old
    /// order (drop, remove the previous generation, rename, then open) meant that
    /// a failed open — a read-only data directory, a full disk — left
    /// `file = None`, and every later log line was then swallowed by the
    /// "rotated away" branch in `write`, silently, until the process exited.
    fn rotate(&mut self) {
        self.file = None;
        let previous = rotated_path(&self.path);
        let _ = std::fs::remove_file(&previous);
        let _ = std::fs::rename(&self.path, &previous);
        // The successor is opened here, and `write` retries if this failed, so
        // the app never ends up silently writing nowhere for the rest of its
        // life.
        self.file = open_append(&self.path);
        if self.file.is_none() {
            eprintln!(
                "close-gui: log rotation could not reopen {}; will retry on the next line",
                self.path.display()
            );
        }
        self.written = 0;
    }
}

/// Install a file subscriber. Returns the log path when it was installed.
///
/// `None` means "someone else already owns `tracing`" (or the file could not be
/// opened) — never fatal, because losing logs must not stop the app.
pub fn init_file_logging() -> Option<PathBuf> {
    let path = log_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Rotate at start-up too: the previous run may have hit the limit on its
    // last write and never been checked again.
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            let previous = rotated_path(&path);
            let _ = std::fs::remove_file(&previous);
            let _ = std::fs::rename(&path, previous);
        }
    }
    let file = open_append(&path)?;
    let written = file.metadata().map(|m| m.len()).unwrap_or(0);
    let sink = Arc::new(Mutex::new(Sink { file: Some(file), path: path.clone(), written }));
    let writer = {
        let sink = sink.clone();
        move || SharedWriter(sink.clone())
    };
    let filter = std::env::var("RUST_LOG")
        // v3.0.7: `secrets` at info. The keychain lines that say a key WAS
        // written, or that the retry worked, are the ones a support log needs;
        // the target is "secrets" (close-core/src/secrets.rs), which the two
        // module filters above never matched, so a successful write left no
        // trace at all. Values are never logged — only the keyring:<id>.
        .unwrap_or_else(|_| "warn,close_gui=info,close_core=info,secrets=info".to_string());
    let installed = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(writer)
        .try_init()
        .is_ok();
    if installed {
        tracing::info!(path = %path.display(), limit_bytes = MAX_BYTES, "file logging started");
        Some(path)
    } else {
        None
    }
}

/// One log line, written through the shared sink.
struct SharedWriter(Arc<Mutex<Sink>>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut sink = self.0.lock();
        if sink.file.is_none() {
            // v3.0.6 (I-45): a failed rotation (read-only directory, full disk)
            // used to make every later line disappear with no signal at all.
            // Retry the open on each write — logging must never panic the app,
            // and it must never pretend to succeed either.
            sink.file = open_append(&sink.path);
            if sink.file.is_none() {
                eprintln!(
                    "close-gui: log line dropped: {} is not writable",
                    sink.path.display()
                );
                return Ok(buf.len());
            }
        }
        let Some(file) = sink.file.as_mut() else {
            return Ok(buf.len());
        };
        let n = file.write(buf)?;
        sink.written += n as u64;
        if sink.written > MAX_BYTES {
            sink.rotate();
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut sink = self.0.lock();
        match sink.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}
