//! Where diagnostics go while the TUI owns the screen.
//!
//! The earlier fix for "a `tracing` WARN paints over the frame" redirected
//! **fd 2** with `dup`/`dup2`. That is a Unix-only syscall, and it was the
//! reason `close-cli` did not compile for Windows at all — the source package
//! was not neutral even though nothing in the TUI needs a Unix.
//!
//! This is the same guarantee without touching a descriptor: the subscriber
//! writes through `MakeSink`, which consults a process-global sink **at write
//! time**. Before `install` (and after `uninstall`) that sink is empty and the
//! writer is stderr, so ordinary commands behave exactly as before.
//!
//! What it does not cover: `eprintln!` and writes from C libraries bypass the
//! subscriber. Before 1.1.19 neither did `dup2` help on Windows, and on Unix
//! the redirect covered them — losing that is the price of not having a
//! platform-specific syscall here, and it is written down rather than implied.

use parking_lot::Mutex;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::OnceLock;

static SINK: OnceLock<Mutex<Option<File>>> = OnceLock::new();

fn cell() -> &'static Mutex<Option<File>> {
    SINK.get_or_init(|| Mutex::new(None))
}

/// Point the subscriber at `<data_root>/logs/tui.log`.
///
/// Returns the path so the caller can report it. Losing the log file is not a
/// reason to refuse to start: the caller ignores the error and the terminal
/// keeps the diagnostics.
pub fn install() -> io::Result<PathBuf> {
    let path = close_core::paths::data_root().join("logs").join("tui.log");
    install_at(&path)?;
    Ok(path)
}

/// Same, at an explicit path. Tests use it: a test must never append to the
/// live `tui.log`, and `data_root` is the user's directory.
pub fn install_at(path: &std::path::Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    *cell().lock() = Some(file);
    Ok(())
}

/// Back to stderr. Called on the teardown path, before the alternate screen
/// is left, so a line logged during shutdown still reaches the user.
pub fn uninstall() {
    *cell().lock() = None;
}

/// The subscriber's writer factory.
pub struct MakeSink;

/// One event's writer. Cheap: no allocation, no lock until `write`.
pub struct SinkWriter;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeSink {
    type Writer = SinkWriter;

    fn make_writer(&'a self) -> Self::Writer {
        SinkWriter
    }
}

impl Write for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(file) = cell().lock().as_mut() {
            return file.write(buf);
        }
        io::stderr().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = cell().lock().as_mut() {
            return file.flush();
        }
        io::stderr().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, on purpose: the sink is process-global, so two tests touching
    /// it would race and the failure would look like flakiness rather than a
    /// bug. This is the whole contract — installed, writes land in the file;
    /// uninstalled, the writer is stderr again.
    #[test]
    fn diagnostics_go_to_the_file_while_installed() {
        use tracing_subscriber::fmt::MakeWriter;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("logs").join("tui.log");
        uninstall();
        assert!(cell().lock().is_none(), "inert until something installs it");

        install_at(&path).expect("install");
        {
            let mut w = MakeSink.make_writer();
            w.write_all(b"a warning that must not paint over the frame\n")
                .expect("write");
            w.flush().expect("flush");
        }
        uninstall();

        let body = std::fs::read_to_string(&path).expect("the sink wrote a file");
        assert!(body.contains("must not paint over the frame"), "{body:?}");
        assert!(cell().lock().is_none(), "uninstall puts stderr back");

        // With no sink the writer must still work: every non-TUI command runs
        // in that state.
        let mut w = MakeSink.make_writer();
        assert_eq!(w.write(b"").expect("stderr write"), 0);
    }
}
