//! P20 task 1: per-task read tracking for the "read before edit" discipline.
//!
//! `read_file` marks canonical paths as read; `edit_file` refuses to edit a file
//! that has not been read in this task.
//!
//! P25 task 2: also remembers the LAST known bytes of each touched file (from
//! read_file / write_file / edit_file) so `edit_file` can do a compare-and-swap
//! ("file changed since you read it") check. The store is process-global so it
//! survives parallel read-only tool execution.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

/// P22 task 2: directories hard-excluded from recursive scans.
pub const IGNORED_DIRS: &[&str] = &[
    ".git", "node_modules", "target", "dist", "build", "__pycache__",
    ".venv", "venv", ".next", ".cache", ".idea", ".vscode",
];

/// Whether a directory name is on the hard ignore list.
pub fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

// P25 task 4: read-before-edit tracking must survive parallel (read-only) tool
// execution, so it lives in a process-global set rather than a thread-local.
fn read_files() -> &'static Mutex<HashSet<String>> {
    static READ_FILES: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    READ_FILES.get_or_init(|| Mutex::new(HashSet::new()))
}

// P25 task 2: last-known bytes per path, for the CAS check in edit_file.
fn known_bytes() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    static KNOWN: std::sync::OnceLock<Mutex<HashMap<String, Vec<u8>>>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Normalize a path to a comparable canonical string.
///
/// v1.0.70 (audit B-11): case handling is delegated to
/// [`crate::path_policy::identity_key`], which folds case only on case-
/// insensitive filesystems. Lower-casing unconditionally meant `Foo.rs` and
/// `foo.rs` shared one read-baseline slot on Linux and case-sensitive APFS, so
/// editing one could satisfy the "read before edit" gate — or trip the CAS
/// check — for the other.
fn key(path: &Path) -> String {
    crate::path_policy::identity_key(path)
}

/// The session/task this process thread is currently acting for.
///
/// P1-41: the maps below were process-global keyed only by path, so two
/// concurrent conversations shared one CAS baseline — session B writing a file
/// overwrote session A's known bytes, and B's task-start reset wiped A's
/// read-before-edit records. Every entry is now scoped by the current task id
/// (the per-run, per-session id already used by the journal); callers that run
/// without a task id keep the old shared "" scope.
fn current_session() -> String {
    crate::journal::current_task()
}

fn scope_prefix(session: &str) -> String {
    format!("{}\u{1f}", session)
}

fn scoped_key(path: &Path, session: &str) -> String {
    format!("{}{}", scope_prefix(session), key(path))
}

/// How many bytes of a file the CAS baseline keeps (T-P2-42).
///
/// The map used to hold the COMPLETE bytes of every file the task touched, for
/// the life of the process: reading a 60 MB log left 60 MB resident, and a long
/// task that read a hundred files left all of them. Above this ceiling no
/// baseline is kept at all — `known_content` then answers `None`, and the edit
/// tools adopt the current bytes (they lose the stale check for that file, which
/// is the right trade: a check that costs more memory than the file is worth is
/// not a check).
const MAX_BASELINE_BYTES: usize = 16 * 1024 * 1024;

/// Record that a file was read this task, remembering the bytes returned to the
/// model (the CAS baseline for subsequent edits).
pub fn mark_read(path: &Path, bytes: &[u8]) {
    let k = scoped_key(path, &current_session());
    crate::util::lock_recover(read_files()).insert(k.clone());
    let mut known = crate::util::lock_recover(known_bytes());
    if bytes.len() <= MAX_BASELINE_BYTES {
        known.insert(k, bytes.to_vec());
    } else {
        known.remove(&k);
    }
}

/// Record that a file was read WITHOUT storing bytes.
///
/// v3.0.6 tool audit (T-P1-19): `read_file` caps how much of a huge file it
/// reads. The read-before-edit gate must still be satisfied (the model did read
/// the file), but a PARTIAL byte baseline would make every later edit report
/// "stale" against content the model was never shown.
pub fn mark_read_without_baseline(path: &Path) {
    let k = scoped_key(path, &current_session());
    crate::util::lock_recover(read_files()).insert(k.clone());
    crate::util::lock_recover(known_bytes()).remove(&k);
}

/// Record that the agent wrote a file (its own change must not trip CAS).
pub fn record_write(path: &Path, bytes: &[u8]) {
    let k = scoped_key(path, &current_session());
    crate::util::lock_recover(read_files()).insert(k.clone());
    let mut known = crate::util::lock_recover(known_bytes());
    if bytes.len() <= MAX_BASELINE_BYTES {
        known.insert(k, bytes.to_vec());
    } else {
        known.remove(&k);
    }
}

/// Whether a file was read (or written) this task.
pub fn was_read(path: &Path) -> bool {
    crate::util::lock_recover(read_files()).contains(&scoped_key(path, &current_session()))
}

/// P25 task 2: the bytes the model last saw for this path (read or written by
/// the agent this task). `None` if unknown.
pub fn known_content(path: &Path) -> Option<Vec<u8>> {
    crate::util::lock_recover(known_bytes())
        .get(&scoped_key(path, &current_session()))
        .cloned()
}

/// Reset tracking for the CURRENT session only (fresh task).
///
/// P1-41: this used to clear the whole process map, so a second session
/// starting a task deleted every baseline the first session held.
pub fn reset() {
    let prefix = scope_prefix(&current_session());
    crate::util::lock_recover(read_files()).retain(|k| !k.starts_with(&prefix));
    crate::util::lock_recover(known_bytes()).retain(|k, _| !k.starts_with(&prefix));
}

/// Snapshot of the current task's read/CAS tracking, used to isolate sub-agent
/// runs (a sub-agent's `reset()` would otherwise wipe the parent's state).
pub struct SessionSnapshot {
    session: String,
    reads: HashSet<String>,
    known: HashMap<String, Vec<u8>>,
}

/// Capture the current session's read-tracking so a sub-agent run can be
/// isolated and the parent's read-before-edit / CAS baselines restored
/// afterwards. Other sessions are neither captured nor touched.
pub fn snapshot() -> SessionSnapshot {
    let session = current_session();
    let prefix = scope_prefix(&session);
    SessionSnapshot {
        reads: crate::util::lock_recover(read_files())
            .iter()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect(),
        known: crate::util::lock_recover(known_bytes())
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        session,
    }
}

impl SessionSnapshot {
    /// Restore the caller's tracking, discarding whatever ran in between FOR
    /// THIS SESSION only (P1-41: clearing the whole map discarded concurrent
    /// sessions' baselines too).
    pub fn restore(self) {
        let prefix = scope_prefix(&self.session);
        {
            let mut r = crate::util::lock_recover(read_files());
            r.retain(|k| !k.starts_with(&prefix));
            r.extend(self.reads);
        }
        let mut k = crate::util::lock_recover(known_bytes());
        k.retain(|key, _| !key.starts_with(&prefix));
        k.extend(self.known);
    }
}
