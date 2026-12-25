//! Durable agent-loop event log and checkpoint seam.
//!
//! The loop state machine (turn/step lifecycle), the inbox (followup/steer/
//! inject queues) and the retry policy produce durable facts. This module is
//! the ONE place that records them:
//!
//! * [LoopRecord] is the append-only vocabulary (turn/start, step/start,
//!   step/end, turn/end, tool/call, tool/result, llm/retry, llm/retry-started,
//!   inbox splice).
//! * [LoopLogSink] is the write seam. The shipped implementations are
//!   [NoopLoopLog], [MemoryLoopLog] (tests / inspection) and [JsonlLoopLog]
//!   (one JSONL file per session under `<data>/loop_log/`). A future
//!   append-only session-event store can implement the same trait without the
//!   loop knowing its storage shape.
//! * [LoopCheckpoint] is the resumable snapshot (turn, step, phase, inbox
//!   queues and claims, retry counters). [CheckpointStore] persists it with an
//!   atomic rename so a crash never leaves a half-written file.
//!
//! No platform-only API is used here: paths come from [crate::paths] and the
//! file operations are plain std.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::loop_state::TurnEndReason;

/// One durable agent-loop fact, appended in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LoopRecord {
    /// A turn opened before its first input was claimed.
    TurnStart { turn: u64 },
    /// A step opened after `agent/pre-step` accepted input.
    StepStart { turn: u64, step: u64 },
    /// A step closed (always emitted, success or failure).
    StepEnd {
        turn: u64,
        step: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_end: Option<String>,
    },
    /// A turn closed; the reason is the structured ending.
    TurnEnd { turn: u64, reason: TurnEndReason },
    /// A model tool call entered the batch.
    ToolCall {
        turn: u64,
        step: u64,
        call_id: String,
        name: String,
        arguments: String,
    },
    /// A tool call returned a result (model-ordered).
    ToolResult {
        turn: u64,
        step: u64,
        call_id: String,
        name: String,
        ok: bool,
        content: String,
    },
    /// A provider-routed model request retry was scheduled BEFORE its wait.
    LlmRetry {
        retry_id: String,
        turn: u64,
        step: u64,
        provider: String,
        mode: String,
        policy_key: String,
        retry: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        delay_ms: u64,
        code: String,
        message: String,
    },
    /// The retry wait finished and the next attempt starts now.
    LlmRetryStarted {
        retry_id: String,
        turn: u64,
        step: u64,
        retry: u32,
    },
    /// One normalized inbox splice.
    InboxSpliced {
        target: String,
        start: usize,
        removed_count: usize,
        inserted: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<String>,
    },
    /// The loop phase moved (mirrors the in-memory state machine).
    TurnPhase {
        turn: u64,
        step: u64,
        phase: String,
    },
}

impl LoopRecord {
    /// Stable discriminant for logs and assertions.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TurnStart { .. } => "turn/start",
            Self::StepStart { .. } => "step/start",
            Self::StepEnd { .. } => "step/end",
            Self::TurnEnd { .. } => "turn/end",
            Self::ToolCall { .. } => "tool/call",
            Self::ToolResult { .. } => "tool/result",
            Self::LlmRetry { .. } => "llm/retry",
            Self::LlmRetryStarted { .. } => "llm/retry-started",
            Self::InboxSpliced { .. } => "agent/inbox/spliced",
            Self::TurnPhase { .. } => "agent/turn-phase",
        }
    }

    /// One-line JSON encoding used by the JSONL sink.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Write seam for durable loop facts.
pub trait LoopLogSink: Send + Sync {
    /// Append one record; must never panic on IO failure (log and continue).
    fn append(&self, record: LoopRecord);
    /// Read back the records when the sink keeps them (memory sink / tests).
    fn snapshot(&self) -> Vec<LoopRecord> {
        Vec::new()
    }
}

/// Sink that records nothing (default when the caller brings no sink).
#[derive(Debug, Default)]
pub struct NoopLoopLog;

impl LoopLogSink for NoopLoopLog {
    fn append(&self, _record: LoopRecord) {}
}

/// In-memory sink used by tests and in-process inspectors.
#[derive(Debug, Default, Clone)]
pub struct MemoryLoopLog {
    records: Arc<Mutex<Vec<LoopRecord>>>,
}

impl MemoryLoopLog {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.records.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn clear(&self) {
        self.records.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl LoopLogSink for MemoryLoopLog {
    fn append(&self, record: LoopRecord) {
        self.records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record);
    }
    fn snapshot(&self) -> Vec<LoopRecord> {
        self.records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Append-only JSONL sink: one line per durable fact, flushed immediately.
pub struct JsonlLoopLog {
    path: PathBuf,
    file: Mutex<Option<File>>,
}

impl JsonlLoopLog {
    /// Open (or create) the JSONL log at `path`. Parent directories are
    /// created lazily on the first append.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            file: Mutex::new(None),
        }
    }

    /// Open the per-session log under `<data>/loop_log/<session>.jsonl`.
    pub fn for_session(session_id: &str) -> Self {
        Self::new(crate::paths::loop_log_path(session_id))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read back every decodable record (corrupt lines are skipped, never fatal).
    pub fn read_all(&self) -> Vec<LoopRecord> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<LoopRecord>(line).ok())
            .collect()
    }
}

impl LoopLogSink for JsonlLoopLog {
    fn append(&self, record: LoopRecord) {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match OpenOptions::new().create(true).append(true).open(&self.path) {
                Ok(f) => *guard = Some(f),
                Err(e) => {
                    tracing::warn!(path = %self.path.display(), error = %e, "loop log open failed");
                    return;
                }
            }
        }
        if let Some(file) = guard.as_mut() {
            let mut line = record.to_json();
            line.push('\n');
            if let Err(e) = file.write_all(line.as_bytes()).and_then(|_| file.flush()) {
                tracing::warn!(path = %self.path.display(), error = %e, "loop log append failed");
            }
        }
    }
    fn snapshot(&self) -> Vec<LoopRecord> {
        self.read_all()
    }
}

/// Fan-out sink: every record goes to each child in registration order.
pub struct CompositeLoopLog {
    sinks: Vec<Arc<dyn LoopLogSink>>,
}

impl CompositeLoopLog {
    pub fn new(sinks: Vec<Arc<dyn LoopLogSink>>) -> Self {
        Self { sinks }
    }
}

impl LoopLogSink for CompositeLoopLog {
    fn append(&self, record: LoopRecord) {
        for sink in &self.sinks {
            sink.append(record.clone());
        }
    }
    fn snapshot(&self) -> Vec<LoopRecord> {
        self.sinks
            .first()
            .map(|s| s.snapshot())
            .unwrap_or_default()
    }
}

/// Debug-printable shared sink handle (AgentConfig derives Debug + Clone).
#[derive(Clone)]
pub struct SharedLoopLog(pub Arc<dyn LoopLogSink>);

impl std::fmt::Debug for SharedLoopLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedLoopLog")
    }
}

/// Debug-printable shared checkpoint store handle.
#[derive(Clone)]
pub struct SharedCheckpointStore(pub Arc<dyn CheckpointStore>);

impl std::fmt::Debug for SharedCheckpointStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedCheckpointStore")
    }
}

/// Debug-printable shared inbox handle.
#[derive(Clone)]
pub struct SharedInbox(pub Arc<crate::inbox::AgentInbox>);

impl std::fmt::Debug for SharedInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedInbox")
    }
}

/// One provider+policy retry counter persisted across resumptions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryCheckpoint {
    pub retry: u32,
    pub retry_id: String,
}

/// Resumable snapshot of the loop position, inbox and retry counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopCheckpoint {
    pub session_id: String,
    pub turn: u64,
    pub step: u64,
    pub phase: String,
    #[serde(default)]
    pub next_turn: Vec<String>,
    #[serde(default)]
    pub next_step: Vec<String>,
    #[serde(default)]
    pub pending_claims: Vec<String>,
    #[serde(default)]
    pub interrupted_claims: Vec<String>,
    #[serde(default)]
    pub retry_state: BTreeMap<String, RetryCheckpoint>,
    /// v4.0.0 (P2-6): full inbox message bodies (id + text + source) so a
    /// restarted process can re-deliver queued followup/steer prompts, not just
    /// their ids. The id lists above stay for backward compatibility.
    #[serde(default)]
    pub inbox_snapshot: crate::inbox::InboxSnapshot,
    pub updated_at_ms: u64,
}

/// Persistence seam for [LoopCheckpoint].
pub trait CheckpointStore: Send + Sync {
    fn save(&self, checkpoint: &LoopCheckpoint);
    fn load(&self) -> Option<LoopCheckpoint>;
}

/// No-op checkpoint store.
#[derive(Debug, Default)]
pub struct NoopCheckpointStore;

impl CheckpointStore for NoopCheckpointStore {
    fn save(&self, _checkpoint: &LoopCheckpoint) {}
    fn load(&self) -> Option<LoopCheckpoint> {
        None
    }
}

/// In-memory checkpoint store for tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryCheckpointStore {
    slot: Arc<Mutex<Option<LoopCheckpoint>>>,
}

impl MemoryCheckpointStore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn snapshot(&self) -> Option<LoopCheckpoint> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl CheckpointStore for MemoryCheckpointStore {
    fn save(&self, checkpoint: &LoopCheckpoint) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(checkpoint.clone());
    }
    fn load(&self) -> Option<LoopCheckpoint> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Atomic JSON checkpoint file (write to `.tmp`, then rename).
pub struct FileCheckpointStore {
    path: PathBuf,
}

impl FileCheckpointStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn for_session(session_id: &str) -> Self {
        Self::new(crate::paths::loop_checkpoint_path(session_id))
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl CheckpointStore for FileCheckpointStore {
    fn save(&self, checkpoint: &LoopCheckpoint) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = match serde_json::to_string_pretty(checkpoint) {
            Ok(j) => j,
            Err(_) => return,
        };
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
    fn load(&self) -> Option<LoopCheckpoint> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        serde_json::from_str(&text).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonl_sink_round_trips_records_and_skips_corrupt_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let log = JsonlLoopLog::new(&path);
        log.append(LoopRecord::TurnStart { turn: 1 });
        log.append(LoopRecord::StepStart { turn: 1, step: 1 });
        log.append(LoopRecord::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        });
        // A torn tail must not make the existing records unreadable.
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{not json}\n");
        std::fs::write(&path, raw).unwrap();
        let records = log.read_all();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].kind(), "turn/start");
        assert_eq!(records[2].kind(), "turn/end");
    }

    #[test]
    fn checkpoint_store_round_trips_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileCheckpointStore::new(dir.path().join("cp.json"));
        let mut cp = LoopCheckpoint {
            session_id: "s1".into(),
            turn: 2,
            step: 3,
            phase: "streaming".into(),
            next_turn: vec!["a".into()],
            next_step: vec!["b".into()],
            pending_claims: vec!["c".into()],
            interrupted_claims: vec![],
            retry_state: BTreeMap::new(),
            inbox_snapshot: Default::default(),
            updated_at_ms: 42,
        };
        cp.retry_state.insert(
            "mock|p".into(),
            RetryCheckpoint {
                retry: 2,
                retry_id: "r1".into(),
            },
        );
        store.save(&cp);
        assert_eq!(store.load(), Some(cp));
        // No leftover temp file.
        assert!(!dir.path().join("cp.json.tmp").exists());
    }

    #[test]
    fn composite_fans_out_to_every_sink() {
        let a = MemoryLoopLog::new();
        let b = MemoryLoopLog::new();
        let composite = CompositeLoopLog::new(vec![Arc::new(a.clone()), Arc::new(b.clone())]);
        composite.append(LoopRecord::TurnStart { turn: 1 });
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
    }
}
