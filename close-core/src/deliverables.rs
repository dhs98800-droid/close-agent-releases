//! Presented deliverables — durable records written by the present tool.
//!
//! The model declares final files with present; hosts show them after the
//! turn ends. Core owns the validation and the in-memory truth + listener seam;
//! the GUI installs a listener that persists rows and pushes an SSE event, and
//! the CLI/TUI installs one that mirrors the record into its transcript.

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// One delivered file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliverableFile {
    /// Canonical absolute path of the existing regular file.
    pub path: String,
    /// Optional short description for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// File size in bytes at presentation time.
    #[serde(default)]
    pub bytes: u64,
}

/// One successful present call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliverableRecord {
    pub session_id: String,
    pub turn: u64,
    pub call_id: String,
    pub files: Vec<DeliverableFile>,
    #[serde(default)]
    pub created_at: String,
}

type Listener = Arc<dyn Fn(&DeliverableRecord) + Send + Sync>;

fn store() -> &'static RwLock<Vec<DeliverableRecord>> {
    static STORE: std::sync::OnceLock<RwLock<Vec<DeliverableRecord>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| RwLock::new(Vec::new()))
}

fn listener_slot() -> &'static RwLock<Option<Listener>> {
    static LISTENER: std::sync::OnceLock<RwLock<Option<Listener>>> =
        std::sync::OnceLock::new();
    LISTENER.get_or_init(|| RwLock::new(None))
}

/// Install the process-wide sink invoked after each record. Replaces any prior sink.
pub fn set_listener(listener: Option<Listener>) {
    *listener_slot().write() = listener;
}

/// Record one presentation and notify the installed listener (outside the lock).
pub fn record(record: DeliverableRecord) -> DeliverableRecord {
    store().write().push(record.clone());
    let listener = listener_slot().read().clone();
    if let Some(f) = listener {
        // A broken host sink must never fail the tool call.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&record)));
        if result.is_err() {
            tracing::warn!("deliverables: listener panicked");
        }
    }
    record
}

/// Every presentation for one session, in call order.
pub fn list_for_session(session_id: &str) -> Vec<DeliverableRecord> {
    store()
        .read()
        .iter()
        .filter(|r| r.session_id == session_id)
        .cloned()
        .collect()
}

/// Every presentation, in call order.
pub fn list_all() -> Vec<DeliverableRecord> {
    store().read().clone()
}

/// Clear the in-memory records (test isolation).
pub fn clear() {
    store().write().clear();
}

/// The presented files of one session with duplicates collapsed (a later
/// presentation of the same path replaces its description).
pub fn delivered_files(session_id: &str) -> Vec<DeliverableFile> {
    let mut out: Vec<DeliverableFile> = Vec::new();
    for record in list_for_session(session_id) {
        for file in record.files {
            if let Some(existing) = out.iter_mut().find(|f| f.path == file.path) {
                *existing = file;
            } else {
                out.push(file);
            }
        }
    }
    out
}
