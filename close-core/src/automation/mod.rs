//! v3.1.2 — automation and persistent orchestration (v312-automation-orchestration).
//!
//! One durable module group that mirrors Agent Runtime's goal / schedule /
//! agent-team / plan / workflow / ralph / webhook surfaces:
//!
//! * [`schedule`] — host-owned durable scheduled tasks and reminders (seven
//!   timing kinds, catch-up coalescing, delivery receipts, restart recovery);
//! * [`goal`] — one durable completion objective per session plus the round
//!   driver that admits automatic continuation rounds;
//! * [`team`] — the shared task board / DAG for a sub-agent tree with
//!   compare-and-set transitions and claim semantics;
//! * [`workflow`] — durable workflow definitions executed as a step DAG with a
//!   pluggable fresh-agent runner, and the fixed Ralph fresh-agent loop;
//! * [`webhook`] — trusted external-event rules with HMAC verification,
//!   actions (new session, chat message, workflow, goal) and durable notices.
//!
//! Every module is platform-neutral (std + serde + chrono only) and stores its
//! state as atomic JSON files under the Close data root, so CLI, TUI, GUI and
//! the model tools share one source of truth.

pub mod goal;
pub mod ralph;
pub mod schedule;
pub mod schedule_time;
pub mod team;
pub mod webhook;
pub mod workflow;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::de::DeserializeOwned;
use serde::Serialize;

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

// The session of the turn running on THIS thread (set by every front end).
thread_local! {
    static CURRENT_SESSION: RefCell<String> = const { RefCell::new(String::new()) };
    static CURRENT_AGENT: RefCell<String> = const { RefCell::new(String::new()) };
    static CURRENT_GOAL_ID: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Name the conversation the following tool calls belong to.
pub fn set_current_session(session: &str) {
    CURRENT_SESSION.with(|c| *c.borrow_mut() = session.to_string());
}

/// Name the acting agent (for Team ownership); defaults to `root`.
pub fn set_current_agent(agent: &str) {
    CURRENT_AGENT.with(|c| *c.borrow_mut() = agent.to_string());
}

/// Admit the goal id this thread's round belongs to (read by goal tools to
/// enforce the blocked-after-N-rounds policy without trusting model text).
pub fn set_current_goal_round(goal_id: Option<&str>) {
    CURRENT_GOAL_ID.with(|c| *c.borrow_mut() = goal_id.map(|s| s.to_string()));
}

pub fn current_goal_round() -> Option<String> {
    CURRENT_GOAL_ID.with(|c| c.borrow().clone())
}

/// The conversation of the current turn.
///
/// Order: the front-end thread-local, then the parent context's session id
/// (installed by the agent loop around every tool call), then `default` so a
/// direct tool call in a test or script still has one stable board.
pub fn current_session() -> String {
    let local = CURRENT_SESSION.with(|c| c.borrow().clone());
    if !local.trim().is_empty() {
        return local;
    }
    let ctx = crate::tools::spawn_agent::capture_parent_context();
    if !ctx.session_id.trim().is_empty() {
        return ctx.session_id;
    }
    "default".to_string()
}

/// The acting agent name for Team ownership (never empty).
pub fn current_agent_name() -> String {
    let agent = CURRENT_AGENT.with(|c| c.borrow().clone());
    if !agent.trim().is_empty() {
        return agent;
    }
    if crate::tools::spawn_agent::current_subagent_depth() > 0 {
        // Sub-agent threads without an explicit name still get a distinct owner.
        return format!("subagent-{}", std::process::id());
    }
    "root".to_string()
}

/// Root team id for the current session tree: the conversation id.
pub fn current_team_root() -> String {
    current_session()
}

/// Current wall-clock milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// RFC 3339 UTC instant with millisecond precision for `ms`.
pub fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000) as u32;
    let dt = chrono::DateTime::from_timestamp(secs, millis * 1_000_000).unwrap_or_default();
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Parse an RFC 3339 instant (millisecond precision output).
pub fn parse_rfc3339_ms(raw: &str) -> Result<i64, String> {
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .map(|d| d.timestamp_millis())
        .map_err(|e| format!("invalid RFC 3339 instant {raw:?}: {e}"))
}

/// Directory holding all automation state files (under the Close data root).
pub fn automation_dir() -> PathBuf {
    crate::paths::data_root().join("automation")
}

/// Directory for one subsystem (`schedule`, `goals`, `teams`, `workflows`,
/// `webhooks`).
pub fn subdir(name: &str) -> PathBuf {
    automation_dir().join(name)
}

/// Per-file process-local mutex so two threads in one process serialise their
/// read-modify-write of the same JSON state file. Cross-process access is
/// protected by the atomic temp-file + rename write; this mutex is what makes
/// concurrent compare-and-set claims deterministic inside the app/CLI.
fn path_lock(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Serialise `f` against every other access to the same state file in this
/// process. Recovers from a poisoned mutex: a panic in one caller must not
/// take the whole subsystem down.
pub fn with_file_lock<T>(path: &Path, f: impl FnOnce() -> T) -> T {
    let lock = path_lock(path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

/// Load a JSON state file. A missing file is `default`; malformed JSON is an
/// error (never silently reset a user's durable state).
pub fn load_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                return Ok(T::default());
            }
            serde_json::from_str(&text)
                .map_err(|e| format!("{} is corrupt: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Atomically persist a JSON state file (temp file in the same directory,
/// fsync, rename). Windows cannot rename over an existing file, so the rename
/// is retried after removing the destination only when the first attempt fails.
pub fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| format!("cannot serialise {}: {e}", path.display()))?;
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)
            .map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        file.sync_all().ok();
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first) => {
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path).map_err(|_| {
                let _ = std::fs::remove_file(&tmp);
                format!("cannot replace {}: {first}", path.display())
            })
        }
    }
}

/// Make a user-supplied id or name safe as one path segment (no separators or
/// parent traversal). Empty input becomes `default`.
pub fn safe_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// A short human-friendly id with a stable prefix (`sch_`, `goal_`, ...).
pub fn new_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", &raw[..12])
}
