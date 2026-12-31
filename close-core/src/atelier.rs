//! v5.0.0 — Atelier, the local Super Agent paradigm: P0 slice.
//!
//! Atelier is a deterministic local kernel around LLM roles. The kernel owns
//! every state transition; models only propose (contracts, attempts, verdicts).
//! The Mission Ledger (an append-only, hash-chained JSONL file) is the single
//! source of truth; a context window is a disposable cache.
//!
//! This module is intentionally free of LLM/network dependencies so every
//! front end (CLI `close super`, the GUI runtime, tests) shares one kernel:
//!   Frame  — validate contracts (executable acceptance, acyclic DAG, budget,
//!            baseline probe so a `before = fail` check cannot pass vacuously)
//!   Forge  — issue leases; a lease is a bounded run of a stateless role
//!   Prove  — deterministic checks run in the workspace (exit code, stdout,
//!            artifacts, changed-path scope, evidence completeness)
//!   Land   — only evidence-backed verdicts land; failures become Witnesses
//!            that drive bounded repair contracts
//!   Distill— memory is only ever proposed to a local proposal file
//!
//! The roles (Planner, Artisan, Inspector) are driven by the caller through a
//! small event API; nothing here calls a model. Recovery is deterministic:
//! replay the ledger, drop a corrupt tail record, re-issue expired leases.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Schema version of the ledger records written by this slice.
pub const ATELIER_SCHEMA: u32 = 1;
/// Default wall-clock budget for a mission (seconds).
pub const DEFAULT_WALL_SECS: u64 = 30 * 60;
/// Hard cap on frozen contracts per mission (MVP).
pub const MAX_CONTRACTS: usize = 8;
/// Hard cap on attempts per contract when the contract leaves it at zero.
pub const DEFAULT_ATTEMPT_LIMIT: u32 = 3;
/// P1: default bounded read size for `mission_read` (characters).
pub const MISSION_READ_DEFAULT: usize = 4000;
/// P1: hard cap for `mission_read` (characters).
pub const MISSION_READ_MAX: usize = 20000;

/// Process-wide ledger lock: append/load are serialized inside one process so
/// parallel Artisan threads never interleave a load+append pair. Across
/// processes a per-mission lock file guards the same critical section.
static LEDGER_LOCK: Mutex<()> = Mutex::new(());

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}
fn is_false(v: &bool) -> bool {
    !*v
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn default_before() -> String {
    "n/a".to_string()
}

fn default_expect_exit() -> i32 {
    0
}

fn default_timeout() -> u64 {
    120
}

fn default_attempt_limit() -> u32 {
    DEFAULT_ATTEMPT_LIMIT
}

// ---------------------------------------------------------------------------
// Model (contracts, attempts, evidence, witnesses)
// ---------------------------------------------------------------------------

/// One executable acceptance check. `command` runs through the platform shell
/// in the mission workspace; the only deterministic pass criterion is the exit
/// code plus an optional stdout substring.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub command: String,
    #[serde(default = "default_expect_exit")]
    pub expect_exit: i32,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub stdout_contains: String,
}

/// P3: a content rule checked against every workspace file matching `path`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ArtifactRule {
    /// Glob relative to the workspace (e.g. `dist/*.json`); empty matches nothing.
    #[serde(default)]
    pub path: String,
    /// Minimum file size in bytes (0 = no minimum).
    #[serde(default)]
    pub min_bytes: u64,
    /// Substrings that must appear in the file.
    #[serde(default)]
    pub must_contain: Vec<String>,
    /// Substrings that must NOT appear in the file.
    #[serde(default)]
    pub must_not_contain: Vec<String>,
}

/// A frozen acceptance predicate. An empty `checks` list is only valid when a
/// semantic `rubric` exists; then the inspector verdict is the gate.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Acceptance {
    #[serde(default)]
    pub checks: Vec<Check>,
    /// Required deliverable paths relative to the workspace (must exist and be non-empty).
    #[serde(default)]
    pub artifacts: Vec<String>,
    /// Allowed changed-path globs. Empty means "any path not forbidden".
    #[serde(default)]
    pub write_scope: Vec<String>,
    /// Forbidden path globs; a changed path matching any of them is a witness.
    #[serde(default)]
    pub forbid: Vec<String>,
    /// Baseline expectation for `checks` before any artisan work:
    /// `fail` = the checks MUST fail on the baseline (anti-vacuous-test rule),
    /// `pass` = they must already pass, `n/a` = not evaluated on baseline.
    #[serde(default = "default_before")]
    pub before: String,
    /// Optional short semantic rubric for the independent inspector.
    #[serde(default)]
    pub rubric: String,
    /// P3: maximum changed lines (added + removed) allowed for this contract;
    /// 0 means unlimited.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub max_diff_lines: u32,
    /// P3: require at least one changed test file (`*test*` or `tests/`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_new_test: bool,
    /// P3: artifact content rules checked after the attempt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_schema: Vec<ArtifactRule>,
}

impl Default for Acceptance {
    fn default() -> Self {
        Self {
            checks: Vec::new(),
            artifacts: Vec::new(),
            write_scope: Vec::new(),
            forbid: Vec::new(),
            before: default_before(),
            rubric: String::new(),
            max_diff_lines: 0,
            requires_new_test: false,
            artifact_schema: Vec::new(),
        }
    }
}

/// Planner output before the kernel freezes it into a [`Contract`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ContractSpec {
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub trace_to_goal: String,
    pub deliverable: String,
    pub prompt: String,
    pub acceptance: Acceptance,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default = "default_attempt_limit")]
    pub attempt_limit: u32,
    /// P1: optional workspace-relative context files (no `..`) whose bounded
    /// excerpts are shown to the Artisan.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    /// P4: deterministic risk tier (L0..L4); filled by the kernel when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub risk_tier: String,
}

/// A frozen contract. Revisions are new contracts (repairs) that point at the
/// failed parent; a frozen contract is never mutated.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Contract {
    pub id: String,
    pub mission_id: String,
    pub parent: Option<String>,
    pub revision: u32,
    pub title: String,
    pub trace_to_goal: String,
    pub deliverable: String,
    pub prompt: String,
    pub acceptance: Acceptance,
    pub deps: Vec<String>,
    pub attempt_limit: u32,
    /// Witness that caused a repair contract (empty for root contracts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<String>,
    /// P1: context files carried into the Artisan prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    /// P4: deterministic risk tier (L0..L4).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub risk_tier: String,
}

/// Deterministic result of one acceptance check.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub expected_exit: i32,
    pub passed: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

/// One fact the kernel can point at. Hashes are content addresses.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub kind: String,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default)]
    pub note: String,
}

/// A structured counterexample. The only legal input for a repair.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Witness {
    pub contract_id: String,
    pub attempt: u32,
    pub obligation: String,
    pub expected: String,
    pub actual: String,
    pub repro: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    /// Short hash over (obligation, expected, actual, repro) to detect repeats.
    pub signature: String,
}

/// Optional semantic verdict from the independent inspector role.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct InspectorVerdict {
    pub verdict: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub independent: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AttemptRecord {
    pub contract_id: String,
    pub attempt: u32,
    pub session_id: String,
    pub status: String,
    pub answer: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub tokens: u64,
    pub at: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LandReceipt {
    pub mission_id: String,
    pub contract_id: String,
    pub title: String,
    pub deliverable: String,
    pub changed_files: Vec<String>,
    pub checks: Vec<CheckResult>,
    pub artifacts: Vec<Evidence>,
    pub attempts: u32,
    pub at: u64,
    /// P4: deterministic risk tier of the landed contract.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub risk_tier: String,
}

/// Budget envelope for a mission. Zero means "not set" for the optional caps.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Budget {
    #[serde(default)]
    pub max_tokens: u64,
    #[serde(default = "default_wall_secs")]
    pub wall_secs: u64,
    #[serde(default)]
    pub max_checks: u32,
    /// P2: per-contract token slice; 0 means no per-contract cap.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub contract_max_tokens: u64,
}

fn default_wall_secs() -> u64 {
    DEFAULT_WALL_SECS
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_tokens: 0,
            wall_secs: DEFAULT_WALL_SECS,
            max_checks: 0,
            contract_max_tokens: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MemoryProposal {
    pub text: String,
    pub evidence_refs: Vec<String>,
    pub confidence: String,
    pub source_mission: String,
    pub created_at: u64,
    /// P4: where the proposal came from (role + mission), for the Archivist queue.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provenance: String,
    /// P4: id of an earlier proposal this one supersedes (empty = none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub supersedes: String,
}

// ---------------------------------------------------------------------------
// Ledger events (append-only, hash-chained)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    MissionCommissioned {
        mission_id: String,
        goal: String,
        workspace: String,
        contracts: Vec<ContractSpec>,
        budget: Budget,
        schema: u32,
    },
    BaselineProbed {
        contract_id: String,
        before: String,
        passed: bool,
        detail: String,
    },
    LeaseIssued {
        mission_id: String,
        contract_id: String,
        attempt: u32,
        lease_id: String,
        issued_at: u64,
        expires_at: u64,
    },
    AttemptCompleted {
        mission_id: String,
        record: AttemptRecord,
    },
    InspectorVerdictRecorded {
        mission_id: String,
        contract_id: String,
        attempt: u32,
        verdict: InspectorVerdict,
    },
    WitnessFound {
        mission_id: String,
        contract_id: String,
        witness: Witness,
    },
    VerdictPassed {
        mission_id: String,
        contract_id: String,
        attempt: u32,
        changed_files: Vec<String>,
        checks: Vec<CheckResult>,
        artifacts: Vec<Evidence>,
    },
    RepairCreated {
        mission_id: String,
        parent: String,
        contract: Contract,
    },
    ContractLanded {
        mission_id: String,
        receipt: LandReceipt,
    },
    ContractBlocked {
        mission_id: String,
        contract_id: String,
        reason: String,
    },
    MissionLanded {
        mission_id: String,
        verified: usize,
        total: usize,
        at: u64,
    },
    MissionBlocked {
        mission_id: String,
        reason: String,
        at: u64,
    },
    MemoryProposed {
        mission_id: String,
        proposal: MemoryProposal,
    },
    /// P2: lease heartbeat; extends the lease TTL.
    LeaseHeartbeat {
        mission_id: String,
        contract_id: String,
        lease_id: String,
        expires_at: u64,
    },
    /// P2: lease released explicitly (hand-back, cancel, mission stop).
    LeaseReleased {
        mission_id: String,
        contract_id: String,
        lease_id: String,
        reason: String,
    },
    /// P2: lease TTL passed; the contract is reclaimable.
    LeaseExpired {
        mission_id: String,
        contract_id: String,
        lease_id: String,
        at: u64,
    },
    /// P2: mission paused; no new leases until resumed.
    MissionPaused {
        mission_id: String,
        reason: String,
        at: u64,
    },
    /// P2: mission resumed after a pause.
    MissionResumed {
        mission_id: String,
        at: u64,
    },
    /// P2: mission stopped; live leases released, no new leases.
    MissionStopped {
        mission_id: String,
        reason: String,
        at: u64,
    },
    /// P3: a landed contract was rolled back; workspace files restored.
    ContractRolledBack {
        mission_id: String,
        contract_id: String,
        restored: Vec<String>,
        reason: String,
        at: u64,
    },
    /// P4: explicit approval for a contract whose risk tier exceeded the gate.
    ApprovalGranted {
        mission_id: String,
        contract_id: String,
        tier: String,
        approved_by: String,
        at: u64,
    },
    /// P1/P5: a legacy Close item linked to this Atelier mission.
    LegacyBridged {
        mission_id: String,
        item_id: String,
        title: String,
        tasks: Vec<String>,
        at: u64,
    },
}

/// One line of the ledger. `prev` is the previous record's `hash` ("0"*64 for
/// the first record). `hash` is sha256 over the canonical JSON of the record
/// without the hash field.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LedgerRecord {
    pub seq: u64,
    pub prev: String,
    pub at: u64,
    pub event: Event,
    #[serde(default)]
    pub hash: String,
}

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn record_hash(seq: u64, prev: &str, at: u64, event: &Event) -> String {
    let body = serde_json::json!({ "seq": seq, "prev": prev, "at": at, "event": event });
    let mut h = Sha256::new();
    h.update(body.to_string().as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// One mission's ledger file under `<data_root>/atelier/missions/<id>/events.jsonl`.
#[derive(Debug, Clone)]
pub struct Ledger {
    pub mission_id: String,
    pub dir: PathBuf,
}

/// Cross-process lock file for one mission ledger. Best effort: if the lock
/// cannot be taken within the timeout the caller proceeds, relying on the
/// in-process mutex and fsync'd single-line appends.
struct MissionLock {
    path: PathBuf,
}

impl Drop for MissionLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn acquire_mission_lock(dir: &Path) -> Option<MissionLock> {
    if !dir.is_dir() {
        return None;
    }
    let path = dir.join("ledger.lock");
    let started = std::time::Instant::now();
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let _ = f.write_all(std::process::id().to_string().as_bytes());
                return Some(MissionLock { path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // A crashed holder leaves the lock file behind: treat >30s old as stale.
                if let Ok(meta) = std::fs::metadata(&path) {
                    if let Ok(modified) = meta.modified() {
                        if modified.elapsed().map(|d| d.as_secs() > 30).unwrap_or(false) {
                            let _ = std::fs::remove_file(&path);
                            continue;
                        }
                    }
                }
                if started.elapsed() >= std::time::Duration::from_secs(2) {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

/// P2: an active lease row in the projection.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaseInfo {
    pub contract_id: String,
    pub lease_id: String,
    pub attempt: u32,
    pub owner: String,
    pub write_set: Vec<String>,
    pub issued_at: u64,
    pub expires_at: u64,
}

impl Ledger {
    pub fn new(mission_id: &str) -> Result<Self, String> {
        let dir = atelier_root().join("missions").join(mission_id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        Ok(Self { mission_id: mission_id.to_string(), dir })
    }

    pub fn at(dir: PathBuf, mission_id: &str) -> Self {
        Self { mission_id: mission_id.to_string(), dir }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("events.jsonl")
    }

    /// Load the chain, truncating a corrupt tail (a torn append). Corruption
    /// before the tail is an error: silently dropping committed history would
    /// violate the ledger contract.
    pub fn load(&self) -> Result<(Vec<LedgerRecord>, bool), String> {
        let _g = LEDGER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _fl = acquire_mission_lock(&self.dir);
        self.load_inner()
    }

    fn load_inner(&self) -> Result<(Vec<LedgerRecord>, bool), String> {
        let path = self.path();
        if !path.exists() {
            return Ok((Vec::new(), false));
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut records: Vec<LedgerRecord> = Vec::new();
        let mut valid_bytes = 0usize;
        let mut truncated = false;
        let mut prev_hash = GENESIS.to_string();
        let lines: Vec<&str> = raw.split_inclusive('\n').collect();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                valid_bytes += line.len();
                continue;
            }
            let parsed: Result<LedgerRecord, _> = serde_json::from_str(trimmed);
            let ok = match &parsed {
                Ok(rec) => {
                    let expect_seq = records.len() as u64;
                    rec.seq == expect_seq
                        && rec.prev == prev_hash
                        && rec.hash == record_hash(rec.seq, &rec.prev, rec.at, &rec.event)
                }
                Err(_) => false,
            };
            if !ok {
                let last = idx + 1 == lines.len();
                if !last {
                    return Err(format!(
                        "ledger {} is corrupt at record {} (not the tail)",
                        path.display(),
                        records.len()
                    ));
                }
                truncated = true;
                break;
            }
            let rec = parsed.unwrap();
            prev_hash = rec.hash.clone();
            records.push(rec);
            valid_bytes += line.len();
        }
        if truncated {
            // Drop the torn tail so the next append starts from a clean line.
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .map_err(|e| format!("open {} for repair: {e}", path.display()))?;
            f.set_len(valid_bytes as u64)
                .map_err(|e| format!("truncate {}: {e}", path.display()))?;
            let _ = f.sync_all();
        }
        Ok((records, truncated))
    }

    /// Append one event. One write per JSON line followed by fsync, so a crash
    /// can only tear the final line, which [`Ledger::load`] repairs.
    pub fn append(&self, event: Event) -> Result<LedgerRecord, String> {
        let _g = LEDGER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _fl = acquire_mission_lock(&self.dir);
        let (records, _) = self.load_inner()?;
        let seq = records.len() as u64;
        let prev = records.last().map(|r| r.hash.clone()).unwrap_or_else(|| GENESIS.to_string());
        let at = now_secs();
        let hash = record_hash(seq, &prev, at, &event);
        let rec = LedgerRecord { seq, prev, at, event, hash };
        let line = serde_json::to_string(&rec).map_err(|e| format!("encode ledger record: {e}"))?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path())
            .map_err(|e| format!("open {} for append: {e}", self.path().display()))?;
        f.write_all(line.as_bytes()).and_then(|_| f.write_all(b"\n")).map_err(|e| format!("append ledger: {e}"))?;
        let _ = f.sync_data();
        Ok(rec)
    }
}

/// Root of all atelier data (`<data_root>/atelier`).
pub fn atelier_root() -> PathBuf {
    crate::paths::data_root().join("atelier")
}

/// Mission ids present on this machine, sorted.
pub fn list_mission_ids() -> Vec<String> {
    let dir = atelier_root().join("missions");
    let mut ids: Vec<String> = std::fs::read_dir(&dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter(|e| e.path().join("events.jsonl").exists())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// Open an existing mission ledger by id.
pub fn open_mission(mission_id: &str) -> Result<(Ledger, Vec<LedgerRecord>, MissionState), String> {
    let dir = atelier_root().join("missions").join(mission_id);
    let ledger = Ledger::at(dir, mission_id);
    let (records, _) = ledger.load()?;
    if records.is_empty() {
        return Err(format!("mission {mission_id} has no ledger records"));
    }
    let state = project(mission_id, &records)?;
    Ok((ledger, records, state))
}

/// Find the newest active mission for `goal` so a re-run can resume it.
pub fn find_active_mission(goal: &str) -> Option<String> {
    let mut ids = list_mission_ids();
    ids.reverse();
    for id in ids {
        if let Ok((_, _, st)) = open_mission(&id) {
            if st.status == "active" && st.goal.trim() == goal.trim() {
                return Some(id);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Projection: MissionState rebuilt from the ledger alone
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct MissionState {
    pub mission_id: String,
    pub goal: String,
    pub workspace: String,
    pub created_at: u64,
    pub budget: Budget,
    pub order: Vec<String>,
    pub contracts: BTreeMap<String, Contract>,
    /// status per contract: ready | leased | landed | blocked | repaired
    pub contract_status: BTreeMap<String, String>,
    pub lease: BTreeMap<String, (u32, String, u64)>, // contract -> (attempt, lease_id, expires_at)
    pub attempts: BTreeMap<String, u32>,
    pub lease_seq: BTreeMap<String, u32>,
    pub last_attempt: BTreeMap<String, AttemptRecord>,
    pub witnesses: BTreeMap<String, Vec<Witness>>,
    pub witness_sigs: BTreeMap<String, BTreeSet<String>>,
    pub inspector: BTreeMap<String, InspectorVerdict>,
    pub receipts: BTreeMap<String, LandReceipt>,
    pub blocks: BTreeMap<String, String>,
    pub children: BTreeMap<String, Vec<String>>,
    pub tokens_used: u64,
    pub checks_run: u32,
    pub memory_proposals: Vec<MemoryProposal>,
    pub status: String, // active | landed | blocked | paused | stopped | legacy
    pub events: usize,
    /// P2: rich lease rows (owner, write set, TTL).
    pub leases: BTreeMap<String, LeaseInfo>,
    /// P2: tokens spent per contract (per-contract budget slice).
    pub contract_tokens: BTreeMap<String, u64>,
    /// P3: contract id -> rollback reason for contracts that were rolled back.
    pub rollbacks: BTreeMap<String, String>,
    /// P4: contract id -> approved tier recorded in the ledger.
    pub approvals: BTreeMap<String, String>,
    /// P2: reason recorded with pause/stop.
    pub status_reason: String,
    /// P1/P5: true when this mission was bridged from a legacy Close item.
    pub legacy: bool,
    pub legacy_item: String,
    pub legacy_tasks: Vec<String>,
}

impl MissionState {
    pub fn roots(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|id| self.contracts.get(*id).map(|c| c.parent.is_none()).unwrap_or(false))
            .cloned()
            .collect()
    }

    /// A fresh process owns no leases: any "leased" record belongs to a dead
    /// process (crash, kill, reboot) and the contract is ready to be reclaimed.
    pub fn recover_after_restart(&mut self) {
        for st in self.contract_status.values_mut() {
            if st == "leased" {
                *st = "ready".to_string();
            }
        }
        self.lease.clear();
        self.leases.clear();
    }

    /// Contracts that can receive a new lease now: dependencies landed and the
    /// previous attempt was not already superseded. A paused, stopped or
    /// legacy mission has no ready contracts.
    pub fn ready_contracts(&self) -> Vec<Contract> {
        let mut out = Vec::new();
        if self.status != "active" || self.legacy {
            return out;
        }
        for id in &self.order {
            if self.contract_status.get(id).map(String::as_str) != Some("ready") {
                continue;
            }
            let Some(c) = self.contracts.get(id) else { continue };
            let deps_ok = c.deps.iter().all(|d| {
                let ds = self.contract_status.get(d).map(String::as_str);
                ds == Some("landed") || (ds == Some("repaired") && self.root_resolved(d))
            });
            if deps_ok {
                out.push(c.clone());
            }
        }
        out
    }

    /// True when every root is landed or has a landed repair descendant.
    pub fn all_roots_resolved(&self) -> bool {
        !self.roots().is_empty()
            && self.roots().iter().all(|r| self.root_resolved(r))
    }

    pub fn root_resolved(&self, root: &str) -> bool {
        match self.contract_status.get(root).map(String::as_str) {
            Some("landed") => true,
            Some("repaired") => self
                .children
                .get(root)
                .map(|kids| kids.iter().any(|k| self.root_resolved(k)))
                .unwrap_or(false),
            _ => false,
        }
    }

    pub fn root_blocked(&self, root: &str) -> bool {
        match self.contract_status.get(root).map(String::as_str) {
            Some("blocked") => true,
            Some("repaired") => self
                .children
                .get(root)
                .map(|kids| kids.iter().all(|k| self.root_blocked(k)) && !kids.is_empty())
                .unwrap_or(false),
            _ => false,
        }
    }

    pub fn budget_exhausted(&self) -> Option<String> {
        let now = now_secs();
        if self.budget.wall_secs > 0 && now.saturating_sub(self.created_at) >= self.budget.wall_secs {
            return Some("budget_exhausted: wall clock".to_string());
        }
        if self.budget.max_tokens > 0 && self.tokens_used >= self.budget.max_tokens {
            return Some("budget_exhausted: tokens".to_string());
        }
        if self.budget.max_checks > 0 && self.checks_run >= self.budget.max_checks {
            return Some("budget_exhausted: checks".to_string());
        }
        None
    }

    /// P2: per-contract token slice check.
    pub fn contract_budget_exhausted(&self, contract_id: &str) -> Option<String> {
        let slice = self.budget.contract_max_tokens;
        if slice > 0 && self.contract_tokens.get(contract_id).copied().unwrap_or(0) >= slice {
            return Some(format!(
                "contract_budget_exhausted: contract {contract_id} spent its token slice ({slice})"
            ));
        }
        None
    }

    /// P3: true when `sig` already appeared as a witness signature on ANY
    /// ancestor contract of `contract_id` (repeated witness across the chain).
    pub fn signature_in_ancestors(&self, contract_id: &str, sig: &str) -> bool {
        let mut cur = self.contracts.get(contract_id).and_then(|c| c.parent.clone());
        let mut hops = 0;
        while let Some(p) = cur {
            hops += 1;
            if hops > 64 {
                break;
            }
            if self.witness_sigs.get(&p).map(|s| s.contains(sig)).unwrap_or(false) {
                return true;
            }
            cur = self.contracts.get(&p).and_then(|c| c.parent.clone());
        }
        false
    }
}

/// Rebuild the projection deterministically from ledger records.
pub fn project(mission_id: &str, records: &[LedgerRecord]) -> Result<MissionState, String> {
    let mut st = MissionState {
        mission_id: mission_id.to_string(),
        status: "active".to_string(),
        ..Default::default()
    };
    for rec in records {
        st.events += 1;
        match &rec.event {
            Event::MissionCommissioned { mission_id: mid, goal, workspace, contracts, budget, .. } => {
                st.mission_id = mid.clone();
                st.goal = goal.clone();
                st.workspace = workspace.clone();
                st.created_at = rec.at;
                st.budget = budget.clone();
                for spec in contracts {
                    let c = Contract {
                        id: spec.id.clone(),
                        mission_id: mid.clone(),
                        parent: None,
                        revision: 0,
                        title: spec.title.clone(),
                        trace_to_goal: spec.trace_to_goal.clone(),
                        deliverable: spec.deliverable.clone(),
                        prompt: spec.prompt.clone(),
                        acceptance: spec.acceptance.clone(),
                        deps: spec.deps.clone(),
                        attempt_limit: spec.attempt_limit.max(1),
                        caused_by: None,
                        context: spec.context.clone(),
                        risk_tier: if spec.risk_tier.is_empty() {
                            classify_risk(spec).as_str().to_string()
                        } else {
                            spec.risk_tier.clone()
                        },
                    };
                    st.order.push(c.id.clone());
                    st.contract_status.insert(c.id.clone(), "ready".to_string());
                    st.contracts.insert(c.id.clone(), c);
                }
            }
            Event::BaselineProbed { .. } => {}
            Event::LeaseIssued { contract_id, attempt, lease_id, issued_at, expires_at, .. } => {
                st.contract_status.insert(contract_id.clone(), "leased".to_string());
                st.lease.insert(contract_id.clone(), (*attempt, lease_id.clone(), *expires_at));
                let seq = st.lease_seq.entry(contract_id.clone()).or_insert(0);
                *seq = (*seq).max(*attempt);
                let write_set = st
                    .contracts
                    .get(contract_id)
                    .map(lease_write_set)
                    .unwrap_or_default();
                st.leases.insert(
                    contract_id.clone(),
                    LeaseInfo {
                        contract_id: contract_id.clone(),
                        lease_id: lease_id.clone(),
                        attempt: *attempt,
                        owner: "local".to_string(),
                        write_set,
                        issued_at: *issued_at,
                        expires_at: *expires_at,
                    },
                );
            }
            Event::LeaseHeartbeat { contract_id, lease_id, expires_at, .. } => {
                if let Some(l) = st.leases.get_mut(contract_id) {
                    if l.lease_id == *lease_id {
                        l.expires_at = *expires_at;
                        st.lease.insert(contract_id.clone(), (l.attempt, l.lease_id.clone(), *expires_at));
                    }
                }
            }
            Event::LeaseReleased { contract_id, lease_id, .. } | Event::LeaseExpired { contract_id, lease_id, .. } => {
                let matches = st.leases.get(contract_id).map(|l| l.lease_id == *lease_id).unwrap_or(true);
                if matches {
                    st.leases.remove(contract_id);
                    st.lease.remove(contract_id);
                    if st.contract_status.get(contract_id).map(String::as_str) == Some("leased") {
                        st.contract_status.insert(contract_id.clone(), "ready".to_string());
                    }
                }
            }
            Event::AttemptCompleted { record, .. } => {
                let n = st.attempts.entry(record.contract_id.clone()).or_insert(0);
                *n = (*n).max(record.attempt);
                st.tokens_used = st.tokens_used.saturating_add(record.tokens);
                let ct = st.contract_tokens.entry(record.contract_id.clone()).or_insert(0);
                *ct = ct.saturating_add(record.tokens);
                st.last_attempt.insert(record.contract_id.clone(), record.clone());
            }
            Event::InspectorVerdictRecorded { contract_id, verdict, .. } => {
                st.inspector.insert(contract_id.clone(), verdict.clone());
            }
            Event::WitnessFound { contract_id, witness, .. } => {
                st.witnesses.entry(contract_id.clone()).or_default().push(witness.clone());
                st.witness_sigs.entry(contract_id.clone()).or_default().insert(witness.signature.clone());
            }
            Event::VerdictPassed { contract_id, attempt, checks, .. } => {
                st.checks_run = st.checks_run.saturating_add(checks.len() as u32);
                let n = st.attempts.entry(contract_id.clone()).or_insert(0);
                *n = (*n).max(*attempt);
            }
            Event::RepairCreated { parent, contract, .. } => {
                st.order.push(contract.id.clone());
                st.contract_status.insert(contract.id.clone(), "ready".to_string());
                st.contracts.insert(contract.id.clone(), contract.clone());
                st.children.entry(parent.clone()).or_default().push(contract.id.clone());
                // The failing parent is closed in favour of its repair child.
                st.contract_status.insert(parent.clone(), "repaired".to_string());
            }
            Event::ContractLanded { receipt, .. } => {
                st.contract_status.insert(receipt.contract_id.clone(), "landed".to_string());
                st.receipts.insert(receipt.contract_id.clone(), receipt.clone());
                st.lease.remove(&receipt.contract_id);
                st.leases.remove(&receipt.contract_id);
            }
            Event::ContractBlocked { contract_id, reason, .. } => {
                st.contract_status.insert(contract_id.clone(), "blocked".to_string());
                st.blocks.insert(contract_id.clone(), reason.clone());
                st.lease.remove(contract_id);
                st.leases.remove(contract_id);
                // Repair children of a blocked contract cannot run; mark them blocked too.
                let mut queue = vec![contract_id.clone()];
                while let Some(id) = queue.pop() {
                    for kid in st.children.get(&id).cloned().unwrap_or_default() {
                        if st.contract_status.get(&kid).map(String::as_str) == Some("ready")
                            || st.contract_status.get(&kid).map(String::as_str) == Some("leased")
                        {
                            st.contract_status.insert(kid.clone(), "blocked".to_string());
                            st.blocks.insert(kid.clone(), format!("parent {id} blocked"));
                            queue.push(kid);
                        }
                    }
                }
            }
            Event::MissionLanded { .. } => st.status = "landed".to_string(),
            Event::MissionBlocked { .. } => st.status = "blocked".to_string(),
            Event::MissionPaused { reason, .. } => {
                st.status = "paused".to_string();
                st.status_reason = reason.clone();
            }
            Event::MissionResumed { .. } => {
                if st.status == "paused" {
                    st.status = "active".to_string();
                    st.status_reason.clear();
                }
            }
            Event::MissionStopped { reason, .. } => {
                st.status = "stopped".to_string();
                st.status_reason = reason.clone();
                st.lease.clear();
                st.leases.clear();
                for s in st.contract_status.values_mut() {
                    if s == "leased" {
                        *s = "ready".to_string();
                    }
                }
            }
            Event::ContractRolledBack { contract_id, reason, .. } => {
                st.contract_status.insert(contract_id.clone(), "blocked".to_string());
                st.blocks.insert(contract_id.clone(), format!("rolled_back: {reason}"));
                st.receipts.remove(contract_id);
                st.rollbacks.insert(contract_id.clone(), reason.clone());
                let any_blocked = st.roots().iter().any(|r| st.root_blocked(r));
                if st.status == "landed" || st.status == "active" {
                    st.status = if any_blocked { "blocked".to_string() } else { "active".to_string() };
                }
            }
            Event::ApprovalGranted { contract_id, tier, .. } => {
                st.approvals.insert(contract_id.clone(), tier.clone());
            }
            Event::LegacyBridged { item_id, tasks, .. } => {
                st.legacy = true;
                st.legacy_item = item_id.clone();
                st.legacy_tasks = tasks.clone();
                if st.status == "active" {
                    st.status = "legacy".to_string();
                }
                for s in st.contract_status.values_mut() {
                    if s == "ready" {
                        *s = "planned".to_string();
                    }
                }
            }
            Event::MemoryProposed { proposal, .. } => st.memory_proposals.push(proposal.clone()),
        }
    }
    Ok(st)
}

// ---------------------------------------------------------------------------
// Contract validation
// ---------------------------------------------------------------------------

/// P1: a context/artifact path must stay inside the workspace: relative, no `..`.
pub fn validate_relative_path(p: &str) -> Result<(), String> {
    let t = p.trim();
    if t.is_empty() {
        return Err("is empty".to_string());
    }
    if t.starts_with('/') || t.starts_with('\\') || t.contains("..") || t.chars().nth(1) == Some(':') {
        return Err("must be a relative path inside the workspace without '..'".to_string());
    }
    Ok(())
}

/// Validate contracts before a mission is commissioned (pure, no IO).
pub fn validate_contracts(specs: &[ContractSpec]) -> Result<(), String> {
    if specs.is_empty() {
        return Err("invalid_contract: a mission needs at least one contract".to_string());
    }
    if specs.len() > MAX_CONTRACTS {
        return Err(format!("invalid_contract: {} contracts exceed the cap of {MAX_CONTRACTS}", specs.len()));
    }
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    for s in specs {
        if s.id.trim().is_empty() || !s.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("invalid_contract: id {:?} must be [A-Za-z0-9_-]+", s.id));
        }
        if !ids.insert(s.id.as_str()) {
            return Err(format!("invalid_contract: duplicate id {:?}", s.id));
        }
        if s.title.trim().is_empty() {
            return Err(format!("invalid_contract: {} has no title", s.id));
        }
        if s.deliverable.trim().is_empty() {
            return Err(format!("invalid_contract: {} has no deliverable", s.id));
        }
        if s.prompt.trim().is_empty() {
            return Err(format!("invalid_contract: {} has no prompt", s.id));
        }
        if s.prompt.chars().count() > 2_400 {
            return Err(format!("invalid_contract: {} prompt exceeds 2400 chars; split the contract", s.id));
        }
        if s.acceptance.checks.len() > 6 {
            return Err(format!("invalid_contract: {} has more than 6 acceptance checks; merge them", s.id));
        }
        if s.acceptance.checks.is_empty() && s.acceptance.rubric.trim().is_empty() {
            return Err(format!(
                "invalid_contract: {} has no executable acceptance check and no rubric",
                s.id
            ));
        }
        if !matches!(s.acceptance.before.as_str(), "n/a" | "pass" | "fail") {
            return Err(format!("invalid_contract: {} acceptance.before must be n/a, pass or fail", s.id));
        }
        if s.acceptance.before == "fail" && s.acceptance.checks.is_empty() {
            return Err(format!("invalid_contract: {} before=fail needs at least one check", s.id));
        }
        for c in &s.acceptance.checks {
            if c.command.trim().is_empty() {
                return Err(format!("invalid_contract: {} has an empty check command", s.id));
            }
            if c.command.chars().count() > 300 {
                return Err(format!("invalid_contract: {} check command exceeds 300 chars", s.id));
            }
        }
        if s.attempt_limit == 0 || s.attempt_limit > 5 {
            return Err(format!("invalid_contract: {} attempt_limit must be 1..=5", s.id));
        }
        for ctx in &s.context {
            if let Err(e) = validate_relative_path(ctx) {
                return Err(format!("invalid_contract: {} context path {ctx:?} {e}", s.id));
            }
        }
        for rule in &s.acceptance.artifact_schema {
            if rule.path.trim().is_empty() {
                return Err(format!("invalid_contract: {} artifact_schema rule has an empty path", s.id));
            }
            if let Err(e) = validate_relative_path(&rule.path) {
                // Glob patterns may contain '*', which the relative check allows;
                // this only rejects absolute paths and '..'.
                return Err(format!("invalid_contract: {} artifact_schema path {e}", s.id));
            }
        }
    }
    for s in specs {
        for d in &s.deps {
            if d == &s.id {
                return Err(format!("invalid_contract: {} depends on itself", s.id));
            }
            if !ids.contains(d.as_str()) {
                return Err(format!("invalid_contract: {} depends on unknown contract {d}", s.id));
            }
        }
    }
    // Kahn's algorithm: a cycle means no ready set can ever exist.
    let mut indeg: BTreeMap<&str, usize> = specs.iter().map(|s| (s.id.as_str(), 0)).collect();
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for s in specs {
        for d in &s.deps {
            adj.entry(d.as_str()).or_default().push(s.id.as_str());
            *indeg.get_mut(s.id.as_str()).unwrap() += 1;
        }
    }
    let mut queue: Vec<&str> = indeg.iter().filter(|(_, n)| **n == 0).map(|(k, _)| *k).collect();
    let mut seen = 0usize;
    while let Some(id) = queue.pop() {
        seen += 1;
        for next in adj.get(id).cloned().unwrap_or_default() {
            let e = indeg.get_mut(next).unwrap();
            *e -= 1;
            if *e == 0 {
                queue.push(next);
            }
        }
    }
    if seen != specs.len() {
        return Err("invalid_contract: dependency cycle".to_string());
    }
    Ok(())
}

/// Convert an untyped planner JSON document into contracts with a readable
/// error, tolerating `tasks` as an alias for `contracts`.
pub fn parse_plan(value: &serde_json::Value) -> Result<Vec<ContractSpec>, String> {
    let arr = value
        .get("contracts")
        .or_else(|| value.get("tasks"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "plan_invalid: expected a JSON object with a contracts array".to_string())?;
    let mut specs: Vec<ContractSpec> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let mut spec: ContractSpec = serde_json::from_value(item.clone())
            .map_err(|e| format!("plan_invalid: contract #{}: {e}", i + 1))?;
        if spec.id.trim().is_empty() {
            spec.id = format!("c{}", i + 1);
        }
        if spec.attempt_limit == 0 {
            spec.attempt_limit = DEFAULT_ATTEMPT_LIMIT;
        }
        if !matches!(spec.acceptance.before.as_str(), "n/a" | "pass" | "fail") {
            spec.acceptance.before = default_before();
        }
        specs.push(spec);
    }
    Ok(specs)
}

// ---------------------------------------------------------------------------
// Deterministic checks
// ---------------------------------------------------------------------------

/// Escape a command for the platform shell entry point.
#[cfg(not(windows))]
fn shell_command(command: &str) -> std::process::Command {
    let mut c = std::process::Command::new("sh");
    c.arg("-c").arg(command);
    c
}

#[cfg(windows)]
fn shell_command(command: &str) -> std::process::Command {
    let mut c = std::process::Command::new("cmd");
    c.arg("/C").arg(command);
    c
}

fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.to_string()
    } else {
        s.chars().skip(n - max).collect()
    }
}

/// Run one acceptance check in `root` with a hard timeout.
pub fn run_check(root: &Path, check: &Check) -> CheckResult {
    let started = std::time::Instant::now();
    let mut cmd = shell_command(&check.command);
    cmd.current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return CheckResult {
                command: check.command.clone(),
                exit_code: None,
                expected_exit: check.expect_exit,
                passed: false,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                stdout_tail: String::new(),
                stderr_tail: format!("spawn failed: {e}"),
            };
        }
    };
    let timeout = std::time::Duration::from_secs(check.timeout_secs.max(1));
    let mut exit_code: Option<i32> = None;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return CheckResult {
                    command: check.command.clone(),
                    exit_code: None,
                    expected_exit: check.expect_exit,
                    passed: false,
                    timed_out: false,
                    duration_ms: started.elapsed().as_millis() as u64,
                    stdout_tail: String::new(),
                    stderr_tail: format!("wait failed: {e}"),
                };
            }
        }
    }
    use std::io::Read as _;
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut s) = child.stdout.take() {
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf);
        out = String::from_utf8_lossy(&buf).into_owned();
    }
    if let Some(mut s) = child.stderr.take() {
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf);
        err = String::from_utf8_lossy(&buf).into_owned();
    }
    let stdout_ok = check.stdout_contains.is_empty() || out.contains(&check.stdout_contains);
    let passed = !timed_out && exit_code == Some(check.expect_exit) && stdout_ok;
    CheckResult {
        command: check.command.clone(),
        exit_code,
        expected_exit: check.expect_exit,
        passed,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout_tail: tail_chars(&out, 2000),
        stderr_tail: tail_chars(&err, 2000),
    }
}

// ---------------------------------------------------------------------------
// Workspace snapshot + path scope
// ---------------------------------------------------------------------------

const SKIP_DIRS: [&str; 8] = [".git", "target", "node_modules", ".next", "dist", "__pycache__", ".close-agent", ".atelier"];
const MAX_SNAPSHOT_FILES: usize = 4000;
const MAX_HASH_BYTES: u64 = 4 * 1024 * 1024;

/// Hash every regular file under `root` (relative path -> sha256 hex).
/// Skipped: VCS/build caches and files larger than 4 MiB (recorded as `size:...`).
pub fn snapshot_workspace(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            if out.len() >= MAX_SNAPSHOT_FILES {
                return out;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let digest = match std::fs::metadata(&path) {
                Ok(meta) if meta.len() > MAX_HASH_BYTES => format!("size:{}", meta.len()),
                _ => match std::fs::read(&path) {
                    Ok(bytes) => hex(&Sha256::digest(&bytes)),
                    Err(_) => "unreadable".to_string(),
                },
            };
            out.insert(rel, digest);
        }
    }
    out
}

/// Sorted list of paths whose content changed, appeared or disappeared.
pub fn changed_files(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for (k, v) in after {
        if before.get(k) != Some(v) {
            set.insert(k.clone());
        }
    }
    for k in before.keys() {
        if !after.contains_key(k) {
            set.insert(k.clone());
        }
    }
    set.into_iter().collect()
}

/// Tiny glob matcher: `*` and `**` match any sequence (including `/`), `?`
/// matches one character, everything else is literal. Paths use `/`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<char> = pattern.replace('\\', "/").chars().collect();
    let txt: Vec<char> = path.replace('\\', "/").chars().collect();
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => {
                let rest = &p[1..];
                if go(rest, t) {
                    return true;
                }
                !t.is_empty() && go(p, &t[1..])
            }
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some(c) => !t.is_empty() && t[0] == *c && go(&p[1..], &t[1..]),
        }
    }
    go(&pat, &txt)
}

fn path_in_scope(globs: &[String], path: &str) -> bool {
    globs.iter().any(|g| glob_match(g.trim(), path))
}

// ---------------------------------------------------------------------------
// Prove: deterministic acceptance gate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct GateOutcome {
    pub passed: bool,
    pub witness: Option<Witness>,
    pub changed_files: Vec<String>,
    pub checks: Vec<CheckResult>,
    pub artifacts: Vec<Evidence>,
}

/// Signature of a witness: repeated signatures mean the same counterexample
/// came back, which blocks the contract instead of looping forever.
pub fn witness_signature(obligation: &str, expected: &str, actual: &str, repro: &str) -> String {
    let mut h = Sha256::new();
    h.update(obligation.as_bytes());
    h.update(b"\n");
    h.update(expected.as_bytes());
    h.update(b"\n");
    h.update(actual.as_bytes());
    h.update(b"\n");
    h.update(repro.as_bytes());
    hex(&h.finalize())[..16].to_string()
}

fn make_witness(
    contract_id: &str,
    attempt: u32,
    obligation: &str,
    expected: impl AsRef<str>,
    actual: impl AsRef<str>,
    repro: impl AsRef<str>,
    refs: Vec<String>,
) -> Witness {
    let (expected, actual, repro) = (expected.as_ref(), actual.as_ref(), repro.as_ref());
    Witness {
        contract_id: contract_id.to_string(),
        attempt,
        obligation: obligation.to_string(),
        expected: expected.to_string(),
        actual: actual.to_string(),
        repro: repro.to_string(),
        evidence_refs: refs,
        signature: witness_signature(obligation, expected, actual, repro),
    }
}

/// P1: workspace snapshot with bounded UTF-8 contents, for diff accounting.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub hashes: BTreeMap<String, String>,
    pub contents: BTreeMap<String, String>,
}

const MAX_CONTENT_BYTES: u64 = 512 * 1024;
const MAX_CONTENT_FILES: usize = 400;

/// P3: snapshot hashes plus bounded text contents of regular files.
pub fn snapshot_full(root: &Path) -> Snapshot {
    let hashes = snapshot_workspace(root);
    let mut contents = BTreeMap::new();
    for (rel, digest) in &hashes {
        if contents.len() >= MAX_CONTENT_FILES {
            break;
        }
        if digest.starts_with("size:") || digest == "unreadable" {
            continue;
        }
        let p = root.join(rel);
        let Ok(meta) = std::fs::metadata(&p) else { continue };
        if !meta.is_file() || meta.len() > MAX_CONTENT_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&p) {
            if let Ok(text) = String::from_utf8(bytes) {
                contents.insert(rel.clone(), text);
            }
        }
    }
    Snapshot { hashes, contents }
}

fn text_lines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        Vec::new()
    } else {
        s.lines().collect()
    }
}

/// P3: added + removed line counts between two texts (exact LCS for bounded
/// inputs; large inputs fall back to block counts).
pub fn diff_line_counts(old: Option<&str>, new: Option<&str>) -> (u32, u32) {
    let a = text_lines(old.unwrap_or(""));
    let b = text_lines(new.unwrap_or(""));
    if a.len() > 1200 || b.len() > 1200 {
        return (b.len() as u32, a.len() as u32);
    }
    let mut start = 0;
    while start < a.len() && start < b.len() && a[start] == b[start] {
        start += 1;
    }
    let mut end_a = a.len();
    let mut end_b = b.len();
    while end_a > start && end_b > start && a[end_a - 1] == b[end_b - 1] {
        end_a -= 1;
        end_b -= 1;
    }
    let a = &a[start..end_a];
    let b = &b[start..end_b];
    if a.is_empty() && b.is_empty() {
        return (0, 0);
    }
    let (n, m) = (a.len(), b.len());
    let mut prev = vec![0u32; m + 1];
    let mut cur = vec![0u32; m + 1];
    for i in 1..=n {
        for j in 1..=m {
            cur[j] = if a[i - 1] == b[j - 1] {
                prev[j - 1] + 1
            } else {
                cur[j - 1].max(prev[j])
            };
        }
        std::mem::swap(&mut prev, &mut cur);
        for v in cur.iter_mut() {
            *v = 0;
        }
    }
    let lcs = prev[m];
    ((b.len() as u32).saturating_sub(lcs), (a.len() as u32).saturating_sub(lcs))
}

/// P3: test-file heuristic for `requires_new_test`: any path containing
/// `test` (glob `*test*`) or living under `tests/`.
pub fn is_test_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower.starts_with("tests/") || lower.contains("/tests/") || glob_match("*test*", &lower)
}

fn after_contents_from_disk(root: &Path, after: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut contents = BTreeMap::new();
    for (rel, digest) in after {
        if contents.len() >= MAX_CONTENT_FILES {
            break;
        }
        if digest.starts_with("size:") || digest == "unreadable" {
            continue;
        }
        let p = root.join(rel);
        let Ok(meta) = std::fs::metadata(&p) else { continue };
        if !meta.is_file() || meta.len() > MAX_CONTENT_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&p) {
            if let Ok(text) = String::from_utf8(bytes) {
                contents.insert(rel.clone(), text);
            }
        }
    }
    contents
}

/// Evaluate a contract's deterministic acceptance gate against the workspace
/// state before and after an attempt. Repair contracts inherit their parent's
/// acceptance and prompt; their witness prompt is the artisan instruction.
///
/// Order is fixed so the first witness is reproducible: forbidden paths →
/// write scope → new-test requirement → diff limit → artifacts → artifact
/// schema → executable checks.
pub fn verify_contract(
    root: &Path,
    contract: &Contract,
    attempt: u32,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> GateOutcome {
    // Hash-only snapshots cannot see the pre-attempt text, so the added-line
    // count is an upper bound (whole changed file counts as added).
    let snap_before = Snapshot { hashes: before.clone(), contents: BTreeMap::new() };
    let snap_after = Snapshot { hashes: after.clone(), contents: after_contents_from_disk(root, after) };
    verify_contract_full(root, contract, attempt, &snap_before, &snap_after)
}

/// P3: full gate with before/after snapshots carrying bounded text contents
/// (accurate diff-line accounting). Same fixed witness order as `verify_contract`.
pub fn verify_contract_full(
    root: &Path,
    contract: &Contract,
    attempt: u32,
    before: &Snapshot,
    after: &Snapshot,
) -> GateOutcome {
    let acc = &contract.acceptance;
    let changed = changed_files(&before.hashes, &after.hashes);
    let mut out = GateOutcome { changed_files: changed.clone(), ..Default::default() };

    for p in &changed {
        if path_in_scope(&acc.forbid, p) {
            out.witness = Some(make_witness(
                &contract.id,
                attempt,
                "forbid",
                format!("no change under forbidden paths {:?}", acc.forbid),
                format!("changed forbidden path {p}"),
                format!("inspect the diff of {p} and restore it"),
                vec![p.clone()],
            ));
            return out;
        }
    }
    if !acc.write_scope.is_empty() {
        let outside: Vec<String> = changed
            .iter()
            .filter(|p| !path_in_scope(&acc.write_scope, p))
            .cloned()
            .collect();
        if !outside.is_empty() {
            out.witness = Some(make_witness(
                &contract.id,
                attempt,
                "scope",
                format!("changes limited to write_scope {:?}", acc.write_scope),
                format!("changed paths outside write_scope: {}", outside.join(", ")),
                "keep the change inside the contract write scope".to_string(),
                outside,
            ));
            return out;
        }
    }

    if acc.requires_new_test {
        let touched = changed.iter().any(|p| is_test_path(p));
        if !touched {
            out.witness = Some(make_witness(
                &contract.id,
                attempt,
                "new_test",
                "requires_new_test: at least one changed test file (*test* or tests/)",
                format!(
                    "no changed path looks like a test file: [{}]",
                    changed.join(", ")
                ),
                "add or update a test file (tests/, test_*, *_test.*) that covers the change".to_string(),
                changed.clone(),
            ));
            return out;
        }
    }

    if acc.max_diff_lines > 0 {
        let mut added = 0u32;
        let mut removed = 0u32;
        let mut unknown = 0u32;
        for p in &changed {
            let old = before.contents.get(p).map(String::as_str);
            let new = after.contents.get(p).map(String::as_str);
            if old.is_none() && new.is_none() {
                unknown += 1;
                continue;
            }
            let (a, r) = diff_line_counts(old, new);
            added = added.saturating_add(a);
            removed = removed.saturating_add(r);
        }
        let total = added.saturating_add(removed).saturating_add(unknown.saturating_mul(2));
        if total > acc.max_diff_lines {
            out.witness = Some(make_witness(
                &contract.id,
                attempt,
                "diff_limit",
                format!("at most {} changed line(s) (added + removed)", acc.max_diff_lines),
                format!(
                    "{total} changed line(s): +{added} -{removed} across {} file(s) ({unknown} without text content)",
                    changed.len()
                ),
                "reduce the change to the smallest diff that satisfies the acceptance".to_string(),
                changed.clone(),
            ));
            return out;
        }
    }

    for rel in &acc.artifacts {
        let p = root.join(rel);
        let meta = std::fs::metadata(&p).ok();
        match meta {
            Some(m) if m.is_file() && m.len() > 0 => {
                let bytes = std::fs::read(&p).unwrap_or_default();
                out.artifacts.push(Evidence {
                    kind: "artifact".to_string(),
                    path: rel.clone(),
                    sha256: hex(&Sha256::digest(&bytes)),
                    bytes: m.len(),
                    note: String::new(),
                });
            }
            Some(m) if m.is_file() && m.len() == 0 => {
                out.witness = Some(make_witness(
                    &contract.id,
                    attempt,
                    "artifact",
                    format!("required artifact {rel} is a non-empty file"),
                    format!("{rel} is empty"),
                    format!("produce a non-empty {rel}"),
                    vec![rel.clone()],
                ));
                return out;
            }
            _ => {
                out.witness = Some(make_witness(
                    &contract.id,
                    attempt,
                    "artifact",
                    format!("required artifact {rel} exists"),
                    format!("{rel} is missing"),
                    format!("create the deliverable {rel}"),
                    vec![rel.clone()],
                ));
                return out;
            }
        }
    }

    for rule in &acc.artifact_schema {
        let pattern = rule.path.trim();
        if pattern.is_empty() {
            continue;
        }
        let matched: Vec<String> = after
            .hashes
            .keys()
            .filter(|p| glob_match(pattern, p))
            .cloned()
            .collect();
        if matched.is_empty() {
            out.witness = Some(make_witness(
                &contract.id,
                attempt,
                "artifact_schema",
                format!("artifact_schema: at least one file matches {pattern:?}"),
                format!("no workspace file matches {pattern:?}"),
                format!("produce an artifact matching {pattern}"),
                vec![pattern.to_string()],
            ));
            return out;
        }
        for rel in &matched {
            let bytes = std::fs::read(root.join(rel)).unwrap_or_default();
            let len = bytes.len() as u64;
            let text = String::from_utf8_lossy(&bytes);
            let mut violation: Option<String> = None;
            if len < rule.min_bytes {
                violation = Some(format!("{rel} is {len} byte(s), fewer than min_bytes {}", rule.min_bytes));
            }
            if violation.is_none() {
                for needle in &rule.must_contain {
                    if !text.contains(needle.as_str()) {
                        violation = Some(format!("{rel} does not contain required text {needle:?}"));
                        break;
                    }
                }
            }
            if violation.is_none() {
                for needle in &rule.must_not_contain {
                    if text.contains(needle.as_str()) {
                        violation = Some(format!("{rel} contains forbidden text {needle:?}"));
                        break;
                    }
                }
            }
            if let Some(actual) = violation {
                out.witness = Some(make_witness(
                    &contract.id,
                    attempt,
                    "artifact_schema",
                    format!(
                        "artifact rule {:?}: min_bytes {} must_contain {:?} must_not_contain {:?}",
                        rule.path, rule.min_bytes, rule.must_contain, rule.must_not_contain
                    ),
                    actual,
                    format!("adjust {rel} to satisfy the artifact schema"),
                    vec![rel.clone()],
                ));
                return out;
            }
        }
    }

    for check in &acc.checks {
        let res = run_check(root, check);
        out.checks.push(res.clone());
        if !res.passed {
            let expected = format!(
                "exit {} and stdout contains {:?}",
                res.expected_exit, check.stdout_contains
            );
            let actual = if res.timed_out {
                format!("timed out after {}s", check.timeout_secs)
            } else {
                format!(
                    "exit {:?}; stdout tail: {}; stderr tail: {}",
                    res.exit_code, res.stdout_tail, res.stderr_tail
                )
            };
            out.witness = Some(make_witness(
                &contract.id,
                attempt,
                "check",
                &expected,
                &actual,
                &check.command,
                out.checks.iter().map(|c| format!("check:{}", c.command)).collect(),
            ));
            return out;
        }
    }
    out.passed = true;
    out
}

/// Run the baseline probe for `before = fail|pass` contracts. Returns an error
/// Run the baseline probe for `before = fail|pass` contracts. Returns an error
/// string prefixed `vacuous_acceptance:` / `baseline_failed:` when the contract
/// cannot be trusted.
pub fn probe_baseline(root: &Path, spec: &ContractSpec) -> Result<(bool, String), String> {
    let before = spec.acceptance.before.as_str();
    if before == "n/a" || spec.acceptance.checks.is_empty() {
        return Ok((true, "not probed".to_string()));
    }
    let mut results = Vec::new();
    for c in &spec.acceptance.checks {
        results.push(run_check(root, c));
    }
    let all_pass = results.iter().all(|r| r.passed);
    match before {
        "fail" if all_pass => Err(format!(
            "vacuous_acceptance: contract {} declares before=fail but its checks already pass on the baseline",
            spec.id
        )),
        "pass" if !all_pass => {
            let detail = results
                .iter()
                .filter(|r| !r.passed)
                .map(|r| format!("{} -> exit {:?}", r.command, r.exit_code))
                .collect::<Vec<_>>()
                .join("; ");
            Err(format!("baseline_failed: contract {} expects before=pass: {detail}", spec.id))
        }
        _ => Ok((true, format!("before={before}, baseline checks passed={all_pass}"))),
    }
}

// ---------------------------------------------------------------------------
// Driver-facing kernel operations (append events; never mutate contracts)
// ---------------------------------------------------------------------------

/// Commission a mission: validate the contracts, run baseline probes, and only
/// then commit the ledger. A vacuous acceptance refuses the whole commission —
/// nothing is written, so the planner can be asked to revise the contract.
pub fn commission(
    goal: &str,
    workspace: &Path,
    specs: Vec<ContractSpec>,
    budget: Budget,
) -> Result<(String, Ledger, MissionState), String> {
    let goal = goal.trim();
    if goal.is_empty() {
        return Err("invalid_contract: goal is empty".to_string());
    }
    if !workspace.is_dir() {
        return Err(format!("invalid_contract: workspace {} is not a directory", workspace.display()));
    }
    validate_contracts(&specs)?;
    let mut probes: Vec<(String, String, bool, String)> = Vec::new();
    for s in &specs {
        let (ok, detail) = probe_baseline(workspace, s)?;
        if s.acceptance.before != "n/a" {
            probes.push((s.id.clone(), s.acceptance.before.clone(), ok, detail));
        }
    }
    let mission_id = format!("m-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let ledger = Ledger::new(&mission_id)?;
    let workspace_s = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf())
        .to_string_lossy()
        .to_string();
    ledger.append(Event::MissionCommissioned {
        mission_id: mission_id.clone(),
        goal: goal.to_string(),
        workspace: workspace_s,
        contracts: specs,
        budget,
        schema: ATELIER_SCHEMA,
    })?;
    for (contract_id, before, passed, detail) in probes {
        ledger.append(Event::BaselineProbed { contract_id, before, passed, detail })?;
    }
    let (records, _) = ledger.load()?;
    let state = project(&mission_id, &records)?;
    Ok((mission_id, ledger, state))
}

/// Issue a lease for a ready contract. Returns `(attempt, lease_id)`.
/// P2: refuses when the mission is paused/stopped/legacy, when the contract's
/// write set overlaps another live lease, or when a budget slice is spent.
pub fn issue_lease(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    lease_secs: u64,
) -> Result<(u32, String), String> {
    issue_lease_with(ledger, state, contract_id, lease_secs, "local")
}

/// P2: issue a lease owned by `owner` (process/thread label for audit).
pub fn issue_lease_with(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    lease_secs: u64,
    owner: &str,
) -> Result<(u32, String), String> {
    can_lease(state, contract_id, now_secs())?;
    let Some(contract) = state.contracts.get(contract_id) else {
        return Err(format!("contract {contract_id} is unknown"));
    };
    let issued = state.lease_seq.get(contract_id).copied().unwrap_or(0);
    let attempt = state.attempts.get(contract_id).copied().unwrap_or(0).max(issued) + 1;
    let limit = contract.attempt_limit.max(1);
    if attempt > limit {
        return Err(format!("contract {contract_id} exhausted its attempt limit ({limit})"));
    }
    let lease_id = format!("l-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let issued_at = now_secs();
    let _ = owner;
    ledger.append(Event::LeaseIssued {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        attempt,
        lease_id: lease_id.clone(),
        issued_at,
        expires_at: issued_at + lease_secs.max(1),
    })?;
    Ok((attempt, lease_id))
}

/// Record a finished artisan attempt (called even when the model errored:
/// `status` is done/failed/timeout/cancelled).
pub fn record_attempt(
    ledger: &Ledger,
    state: &MissionState,
    record: AttemptRecord,
) -> Result<(), String> {
    ledger.append(Event::AttemptCompleted { mission_id: state.mission_id.clone(), record })?;
    Ok(())
}

pub fn record_inspector(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    attempt: u32,
    verdict: InspectorVerdict,
) -> Result<(), String> {
    ledger.append(Event::InspectorVerdictRecorded {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        attempt,
        verdict,
    })?;
    Ok(())
}

pub fn record_witness(ledger: &Ledger, state: &MissionState, witness: Witness) -> Result<(), String> {
    ledger.append(Event::WitnessFound {
        mission_id: state.mission_id.clone(),
        contract_id: witness.contract_id.clone(),
        witness,
    })?;
    Ok(())
}

pub fn record_verdict_passed(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    attempt: u32,
    outcome: &GateOutcome,
) -> Result<(), String> {
    ledger.append(Event::VerdictPassed {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        attempt,
        changed_files: outcome.changed_files.clone(),
        checks: outcome.checks.clone(),
        artifacts: outcome.artifacts.clone(),
    })?;
    Ok(())
}

/// Create the minimal repair contract for a failed witness. The repair keeps
/// the parent's acceptance, deps and write scope; its prompt carries the
/// counterexample and the attempt budget is capped by `max_repair_rounds`.
pub fn create_repair(
    ledger: &Ledger,
    state: &MissionState,
    parent_id: &str,
    witness: &Witness,
    max_repair_rounds: u32,
) -> Result<Contract, String> {
    let Some(parent) = state.contracts.get(parent_id) else {
        return Err(format!("repair: unknown parent contract {parent_id}"));
    };
    let siblings = state.children.get(parent_id).map(|v| v.len()).unwrap_or(0) as u32;
    let revision = parent.revision + siblings + 1;
    if revision > max_repair_rounds.max(1) {
        return Err(format!(
            "repair_budget_exhausted: {parent_id} cannot create repair round {revision} (max {})",
            max_repair_rounds.max(1)
        ));
    }
    let contract = Contract {
        id: format!("{}.r{}", parent.id, revision),
        mission_id: state.mission_id.clone(),
        parent: Some(parent.id.clone()),
        revision,
        title: format!("Repair: {}", parent.title),
        trace_to_goal: parent.trace_to_goal.clone(),
        deliverable: parent.deliverable.clone(),
        prompt: format!(
            "{}\n\nRepair required. An independent check produced this counterexample:\n- obligation: {}\n- expected: {}\n- actual: {}\n- repro: {}\n\nFix the cause this counterexample names and stay inside the contract write scope. The kernel runs the acceptance checks after your turn.",
            parent.prompt, witness.obligation, witness.expected, witness.actual, witness.repro
        ),
        acceptance: parent.acceptance.clone(),
        deps: parent.deps.clone(),
        attempt_limit: parent.attempt_limit.min(3).max(1),
        caused_by: Some(witness.signature.clone()),
        context: parent.context.clone(),
        risk_tier: parent.risk_tier.clone(),
    };
    ledger.append(Event::RepairCreated {
        mission_id: state.mission_id.clone(),
        parent: parent.id.clone(),
        contract: contract.clone(),
    })?;
    Ok(contract)
}

/// Land a verified contract. Appends ContractLanded and, once every root is
/// resolved, MissionLanded. Returns the receipt written to the ledger.
pub fn land_contract(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    attempt: u32,
    outcome: &GateOutcome,
) -> Result<LandReceipt, String> {
    let Some(contract) = state.contracts.get(contract_id) else {
        return Err(format!("land: unknown contract {contract_id}"));
    };
    let receipt = LandReceipt {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        title: contract.title.clone(),
        deliverable: contract.deliverable.clone(),
        changed_files: outcome.changed_files.clone(),
        checks: outcome.checks.clone(),
        artifacts: outcome.artifacts.clone(),
        attempts: attempt,
        at: now_secs(),
        risk_tier: if contract.risk_tier.is_empty() {
            classify_risk_parts(&contract.deliverable, &contract.acceptance).as_str().to_string()
        } else {
            contract.risk_tier.clone()
        },
    };
    ledger.append(Event::ContractLanded {
        mission_id: state.mission_id.clone(),
        receipt: receipt.clone(),
    })?;
    // Re-project to decide whether the whole mission is now landed.
    let (records, _) = ledger.load()?;
    let fresh = project(&state.mission_id, &records)?;
    if fresh.status == "active" && fresh.all_roots_resolved() {
        ledger.append(Event::MissionLanded {
            mission_id: state.mission_id.clone(),
            verified: fresh.order.iter().filter(|id| fresh.contract_status.get(*id).map(String::as_str) == Some("landed")).count(),
            total: fresh.roots().len(),
            at: now_secs(),
        })?;
    }
    Ok(receipt)
}

/// Block a contract with a concrete reason (repair budget, repeated witness,
/// attempt limit, budget exhausted). Blocks the mission when a root fails.
pub fn block_contract(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    reason: &str,
) -> Result<(), String> {
    ledger.append(Event::ContractBlocked {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        reason: reason.to_string(),
    })?;
    let (records, _) = ledger.load()?;
    let fresh = project(&state.mission_id, &records)?;
    let any_root_blocked = fresh.roots().iter().any(|r| fresh.root_blocked(r));
    if fresh.status == "active" && any_root_blocked {
        ledger.append(Event::MissionBlocked {
            mission_id: state.mission_id.clone(),
            reason: reason.to_string(),
            at: now_secs(),
        })?;
    }
    Ok(())
}

/// Distill is propose-only: write the proposal beside the ledger and record it.
/// Nothing is written to global memory without a later explicit promotion.
pub fn propose_memory(
    ledger: &Ledger,
    state: &MissionState,
    text: &str,
    evidence_refs: Vec<String>,
    confidence: &str,
) -> Result<PathBuf, String> {
    let (path, _proposal) = propose_memory_with(ledger, state, text, evidence_refs, confidence, "", "")?;
    Ok(path)
}

/// P4: propose with explicit provenance and superseding id. Returns the file
/// path and the stored proposal (for queueing).
pub fn propose_memory_with(
    ledger: &Ledger,
    state: &MissionState,
    text: &str,
    evidence_refs: Vec<String>,
    confidence: &str,
    provenance: &str,
    supersedes: &str,
) -> Result<(PathBuf, MemoryProposal), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("memory proposal is empty".to_string());
    }
    let proposal = MemoryProposal {
        text: tail_chars(text, 500),
        evidence_refs,
        confidence: if confidence.trim().is_empty() { "medium".to_string() } else { confidence.trim().to_string() },
        source_mission: state.mission_id.clone(),
        created_at: now_secs(),
        provenance: if provenance.trim().is_empty() {
            format!("atelier:{}", state.mission_id)
        } else {
            provenance.trim().to_string()
        },
        supersedes: supersedes.trim().to_string(),
    };
    ledger.append(Event::MemoryProposed {
        mission_id: state.mission_id.clone(),
        proposal: proposal.clone(),
    })?;
    let path = ledger.dir.join("memory-proposals.json");
    let mut list: Vec<MemoryProposal> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    list.push(proposal.clone());
    let body = serde_json::to_string_pretty(&list).map_err(|e| format!("encode proposal: {e}"))?;
    let tmp = ledger.dir.join(".memory-proposals.json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("write proposal: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("commit proposal: {e}"))?;
    Ok((path, proposal))
}

/// P4: deterministic risk tiers L0 (safest) .. L4 (most dangerous).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskTier {
    L0,
    L1,
    L2,
    L3,
    L4,
}

impl Default for RiskTier {
    fn default() -> Self {
        RiskTier::L1
    }
}

impl RiskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            RiskTier::L0 => "L0",
            RiskTier::L1 => "L1",
            RiskTier::L2 => "L2",
            RiskTier::L3 => "L3",
            RiskTier::L4 => "L4",
        }
    }
    pub fn parse(s: &str) -> Option<RiskTier> {
        match s.trim().to_ascii_uppercase().as_str() {
            "L0" | "0" => Some(RiskTier::L0),
            "L1" | "1" => Some(RiskTier::L1),
            "L2" | "2" => Some(RiskTier::L2),
            "L3" | "3" => Some(RiskTier::L3),
            "L4" | "4" => Some(RiskTier::L4),
            _ => None,
        }
    }
    pub fn rank(self) -> u8 {
        self as u8
    }
}

fn risk_sensitive_path(p: &str) -> bool {
    let l = p.trim().to_ascii_lowercase();
    if l.is_empty() {
        return false;
    }
    l.contains(".env")
        || l.ends_with(".key")
        || l.ends_with(".pem")
        || l.contains("id_rsa")
        || l.contains(".ssh")
        || l.starts_with(".git")
        || l.contains("/.git")
        || l.starts_with("/etc")
        || l.contains("secret")
        || l.contains("credential")
        || l.contains("password")
        || l.contains("token")
}

/// P4: deterministic risk classification from the contract's write scope,
/// forbid list, deliverable, artifacts and check commands.
///   L4 - touches credentials/dotfiles/system paths or runs destructive/network commands
///   L3 - unscoped writes with no forbid boundary, or package/remote tooling
///   L2 - scoped but uses shell composition, scripts, or write primitives
///   L1 - scoped ordinary code edits with simple commands
///   L0 - documentation-only scoped edits
pub fn classify_risk_parts(deliverable: &str, acc: &Acceptance) -> RiskTier {
    let cmds: String = acc
        .checks
        .iter()
        .map(|c| c.command.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ; ");
    let has = |ns: &[&str]| ns.iter().any(|n| cmds.contains(n));
    if acc.write_scope.iter().any(|p| risk_sensitive_path(p))
        || risk_sensitive_path(deliverable)
        || acc.artifacts.iter().any(|p| risk_sensitive_path(p))
        || has(&[
            "sudo ", "rm -rf /", "rm -rf ~", "mkfs", "shutdown", "reboot", "git push",
            "git reset --hard", "git clean -fd", "dd if=", "chmod -r 777", "chown -r",
            "curl ", "wget ",
        ])
    {
        return RiskTier::L4;
    }
    if (acc.write_scope.is_empty() && acc.forbid.is_empty())
        || has(&["pip install", "npm install", "cargo install", "brew ", "apt ", "apt-get ", "ssh ", "scp "])
    {
        return RiskTier::L3;
    }
    if acc.write_scope.is_empty()
        || cmds.contains('|')
        || cmds.contains('>')
        || cmds.contains("$(")
        || cmds.contains('\x60')
        || has(&["rm ", "mv ", "cp ", "chmod ", "python", "node ", "bash ", "sh -c", "make ", "cargo ", "npm ", "git "])
    {
        return RiskTier::L2;
    }
    let docs_only = !acc.write_scope.is_empty()
        && acc.write_scope.iter().all(|p| {
            let l = p.trim().to_ascii_lowercase();
            l.ends_with(".md") || l.starts_with("docs/")
        });
    if docs_only {
        return RiskTier::L0;
    }
    RiskTier::L1
}

/// P4: classify a contract spec.
pub fn classify_risk(spec: &ContractSpec) -> RiskTier {
    classify_risk_parts(&spec.deliverable, &spec.acceptance)
}

/// P2: the write set a lease holds: write_scope globs, or the deliverable path
/// when the scope is empty.
pub fn lease_write_set(contract: &Contract) -> Vec<String> {
    if !contract.acceptance.write_scope.is_empty() {
        contract.acceptance.write_scope.clone()
    } else if contract.deliverable.trim().is_empty() {
        vec!["**".to_string()]
    } else {
        vec![contract.deliverable.trim().to_string()]
    }
}

fn glob_static_prefix(p: &str) -> &str {
    match p.find(|c| c == '*' || c == '?') {
        Some(i) => &p[..i],
        None => p,
    }
}

/// P2: conservative overlap test between two path globs. Two globs overlap when
/// one matches the other, or their static prefixes are prefixes of each other.
pub fn globs_overlap(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return true;
    }
    if glob_match(a, b) || glob_match(b, a) {
        return true;
    }
    let pa = glob_static_prefix(a);
    let pb = glob_static_prefix(b);
    if pa.is_empty() || pb.is_empty() {
        return true;
    }
    pa.starts_with(pb) || pb.starts_with(pa)
}

/// P2: true when any glob of a overlaps any glob of b.
pub fn leases_conflict(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a.iter().any(|x| b.iter().any(|y| globs_overlap(x, y)))
}

/// P2: can contract_id take a lease right now? Pure check, no ledger write.
pub fn can_lease(state: &MissionState, contract_id: &str, now: u64) -> Result<(), String> {
    if state.legacy {
        return Err(format!("mission {} is a legacy bridge; it does not issue leases", state.mission_id));
    }
    if state.status != "active" {
        return Err(format!("mission {} is {}: leases are closed", state.mission_id, state.status));
    }
    if state.contract_status.get(contract_id).map(String::as_str) != Some("ready") {
        return Err(format!("contract {contract_id} is not ready for a lease"));
    }
    if let Some(reason) = state.budget_exhausted() {
        return Err(reason);
    }
    if let Some(reason) = state.contract_budget_exhausted(contract_id) {
        return Err(reason);
    }
    let Some(contract) = state.contracts.get(contract_id) else {
        return Err(format!("contract {contract_id} is unknown"));
    };
    let ws = lease_write_set(contract);
    for (other_id, lease) in &state.leases {
        if other_id == contract_id || lease.expires_at <= now {
            continue;
        }
        if leases_conflict(&ws, &lease.write_set) {
            return Err(format!(
                "lease_conflict: contract {contract_id} write set {:?} overlaps the live lease on {other_id} {:?}",
                ws, lease.write_set
            ));
        }
    }
    Ok(())
}

/// P2: extend a lease (heartbeat). Returns the new expiry.
pub fn heartbeat_lease(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    lease_id: &str,
    extend_secs: u64,
) -> Result<u64, String> {
    let Some(lease) = state.leases.get(contract_id) else {
        return Err(format!("heartbeat: no active lease on {contract_id}"));
    };
    if lease.lease_id != lease_id {
        return Err(format!("heartbeat: lease id mismatch on {contract_id}"));
    }
    let expires_at = now_secs() + extend_secs.max(1);
    ledger.append(Event::LeaseHeartbeat {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        lease_id: lease_id.to_string(),
        expires_at,
    })?;
    Ok(expires_at)
}

/// P2: release a lease explicitly (hand-back). Idempotent when already gone.
pub fn release_lease(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    lease_id: &str,
    reason: &str,
) -> Result<(), String> {
    match state.leases.get(contract_id) {
        None => Ok(()),
        Some(l) if l.lease_id != lease_id => {
            Err(format!("release: lease id mismatch on {contract_id}"))
        }
        Some(_) => {
            ledger.append(Event::LeaseReleased {
                mission_id: state.mission_id.clone(),
                contract_id: contract_id.to_string(),
                lease_id: lease_id.to_string(),
                reason: reason.to_string(),
            })?;
            Ok(())
        }
    }
}

/// P2: expire every lease whose TTL has passed (cross-process stale-lease
/// reclaim). Appends LeaseExpired per lease and returns how many were expired.
pub fn expire_stale_leases(ledger: &Ledger, state: &MissionState, now: u64) -> Result<usize, String> {
    let stale: Vec<(String, String)> = state
        .leases
        .iter()
        .filter(|(_, l)| l.expires_at <= now)
        .map(|(id, l)| (id.clone(), l.lease_id.clone()))
        .collect();
    let n = stale.len();
    for (contract_id, lease_id) in stale {
        ledger.append(Event::LeaseExpired {
            mission_id: state.mission_id.clone(),
            contract_id,
            lease_id,
            at: now,
        })?;
    }
    Ok(n)
}

/// P2: pause a mission: the ledger records MissionPaused and no new lease may
/// be issued until resume_mission.
pub fn pause_mission(ledger: &Ledger, state: &MissionState, reason: &str) -> Result<(), String> {
    if state.status == "paused" {
        return Ok(());
    }
    if state.status != "active" {
        return Err(format!("mission {} is {}; cannot pause", state.mission_id, state.status));
    }
    ledger.append(Event::MissionPaused {
        mission_id: state.mission_id.clone(),
        reason: reason.to_string(),
        at: now_secs(),
    })?;
    Ok(())
}

/// P2: resume a paused mission.
pub fn resume_mission(ledger: &Ledger, state: &MissionState) -> Result<(), String> {
    if state.status != "paused" {
        return Ok(());
    }
    ledger.append(Event::MissionResumed {
        mission_id: state.mission_id.clone(),
        at: now_secs(),
    })?;
    Ok(())
}

/// P2: stop a mission: release every live lease, then record MissionStopped.
pub fn stop_mission(ledger: &Ledger, state: &MissionState, reason: &str) -> Result<(), String> {
    if matches!(state.status.as_str(), "stopped" | "landed" | "blocked" | "legacy") {
        return Ok(());
    }
    for (contract_id, lease) in &state.leases {
        let _ = ledger.append(Event::LeaseReleased {
            mission_id: state.mission_id.clone(),
            contract_id: contract_id.clone(),
            lease_id: lease.lease_id.clone(),
            reason: format!("mission stopped: {reason}"),
        });
    }
    ledger.append(Event::MissionStopped {
        mission_id: state.mission_id.clone(),
        reason: reason.to_string(),
        at: now_secs(),
    })?;
    Ok(())
}

/// v5.3.0: the missions that can still spend tokens.
///
/// A mission that landed, stopped, blocked or was superseded by the legacy
/// item flow is finished work, and a Stop must not touch it. `active` and
/// `paused` are the two states where the mission can still run contracts.
pub fn running_missions() -> Vec<MissionCard> {
    mission_cards()
        .into_iter()
        .filter(|c| c.status == "active" || c.status == "paused")
        .collect()
}

/// The ids of the missions that are still running, newest first.
pub fn running_mission_ids() -> Vec<String> {
    running_missions().into_iter().map(|c| c.mission_id).collect()
}

/// Stop the mission named by `mission_id`, or every running mission when it
/// is `None`.
///
/// The ids that were stopped are returned. A mission that was already
/// finished counts as stopped: from the caller's side the request is
/// satisfied either way, and `stop_mission` is a no-op for those.
pub fn stop_missions(mission_id: Option<&str>, reason: &str) -> Result<Vec<String>, String> {
    let targets: Vec<String> = match mission_id {
        Some(id) => vec![id.to_string()],
        None => running_mission_ids(),
    };
    let mut stopped = Vec::new();
    for id in targets {
        let (ledger, _records, state) = open_mission(&id)?;
        stop_mission(&ledger, &state, reason)?;
        stopped.push(id);
    }
    Ok(stopped)
}

/// The running mission whose run link names `session_id` as its lead
/// session.
///
/// The link lives beside the ledger (`run.json`), written by the Atelier
/// driver when the mission starts. It is the only place that says which
/// conversation a mission belongs to.
pub fn mission_for_session(session_id: &str) -> Option<String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return None;
    }
    running_missions()
        .into_iter()
        .find(|c| {
            link_sessions(&atelier_root().join("missions").join(&c.mission_id))
                .iter()
                .any(|s| s == session_id)
        })
        .map(|c| c.mission_id)
}

/// Stop the Atelier mission behind `session_id`, if there is one.
///
/// This is the mission half of a Stop gesture: the Close item's dispatched
/// tasks are stopped by the `close_stop` tool, while the mission that keeps
/// forging contracts is stopped here.
pub fn stop_session_mission(session_id: &str, reason: &str) -> Result<Vec<String>, String> {
    match mission_for_session(session_id) {
        Some(id) => stop_missions(Some(&id), reason),
        None => Ok(Vec::new()),
    }
}

/// P4: record an approval decision for a contract risk tier.
pub fn record_approval(
    ledger: &Ledger,
    state: &MissionState,
    contract_id: &str,
    tier: &str,
    approved_by: &str,
) -> Result<(), String> {
    ledger.append(Event::ApprovalGranted {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        tier: tier.to_string(),
        approved_by: approved_by.to_string(),
        at: now_secs(),
    })?;
    Ok(())
}

fn backup_dir(ledger: &Ledger, contract_id: &str) -> PathBuf {
    ledger.dir.join("backups").join(contract_id)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct BackupManifest {
    contract_id: String,
    files: Vec<String>,
    present: Vec<String>,
}

/// P3: land with a backup of every changed file into
/// <mission dir>/backups/<contract_id>/files/<rel>. A later post-land failure
/// can call rollback_land to restore the workspace and record the rollback.
pub fn transactional_land(
    ledger: &Ledger,
    state: &MissionState,
    workspace: &Path,
    contract_id: &str,
    attempt: u32,
    outcome: &GateOutcome,
) -> Result<LandReceipt, String> {
    let bdir = backup_dir(ledger, contract_id);
    if bdir.exists() {
        std::fs::remove_dir_all(&bdir).map_err(|e| format!("backup: clear {}: {e}", bdir.display()))?;
    }
    std::fs::create_dir_all(&bdir).map_err(|e| format!("backup: create {}: {e}", bdir.display()))?;
    let mut present: Vec<String> = Vec::new();
    for rel in &outcome.changed_files {
        let src = workspace.join(rel);
        if src.is_file() {
            let dst = bdir.join("files").join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("backup: mkdir: {e}"))?;
            }
            std::fs::copy(&src, &dst).map_err(|e| format!("backup: copy {rel}: {e}"))?;
            present.push(rel.clone());
        }
    }
    let manifest = BackupManifest {
        contract_id: contract_id.to_string(),
        files: outcome.changed_files.clone(),
        present,
    };
    let body = serde_json::to_string_pretty(&manifest).map_err(|e| format!("backup: encode: {e}"))?;
    std::fs::write(bdir.join("manifest.json"), body).map_err(|e| format!("backup: manifest: {e}"))?;
    land_contract(ledger, state, contract_id, attempt, outcome)
}

/// P3: restore the files changed by contract_id from its land backup and
/// record ContractRolledBack. Returns the restored relative paths.
pub fn rollback_land(
    ledger: &Ledger,
    state: &MissionState,
    workspace: &Path,
    contract_id: &str,
    reason: &str,
) -> Result<Vec<String>, String> {
    let bdir = backup_dir(ledger, contract_id);
    let manifest: BackupManifest = std::fs::read_to_string(bdir.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| format!("rollback: no backup manifest for {contract_id}"))?;
    let mut restored: Vec<String> = Vec::new();
    for rel in &manifest.present {
        let src = bdir.join("files").join(rel);
        let dst = workspace.join(rel);
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::copy(&src, &dst).map_err(|e| format!("rollback: restore {rel}: {e}"))?;
        restored.push(rel.clone());
    }
    for rel in &manifest.files {
        if !manifest.present.contains(rel) {
            let dst = workspace.join(rel);
            if dst.is_file() {
                let _ = std::fs::remove_file(&dst);
                restored.push(format!("-{rel}"));
            }
        }
    }
    ledger.append(Event::ContractRolledBack {
        mission_id: state.mission_id.clone(),
        contract_id: contract_id.to_string(),
        restored: restored.clone(),
        reason: reason.to_string(),
        at: now_secs(),
    })?;
    Ok(restored)
}

/// P3: build the evidence bundle value from the projected mission state.
pub fn build_evidence_bundle(state: &MissionState) -> serde_json::Value {
    let ws = PathBuf::from(&state.workspace);
    let receipts: Vec<&LandReceipt> = state.receipts.values().collect();
    let mut checks: Vec<serde_json::Value> = Vec::new();
    let mut artifacts: Vec<serde_json::Value> = Vec::new();
    let mut file_hashes: Vec<serde_json::Value> = Vec::new();
    for r in &receipts {
        for c in &r.checks {
            checks.push(serde_json::json!({ "contract_id": r.contract_id, "check": c }));
        }
        for a in &r.artifacts {
            artifacts.push(serde_json::json!({ "contract_id": r.contract_id, "artifact": a }));
        }
        for rel in &r.changed_files {
            let p = ws.join(rel);
            let (sha, bytes, status) = match std::fs::read(&p) {
                Ok(b) => (hex(&Sha256::digest(&b)), b.len() as u64, "present"),
                Err(_) => (String::new(), 0u64, "missing"),
            };
            file_hashes.push(serde_json::json!({
                "contract_id": r.contract_id,
                "path": rel,
                "sha256": sha,
                "bytes": bytes,
                "status": status
            }));
        }
    }
    let witnesses: Vec<&Witness> = state.witnesses.values().flatten().collect();
    serde_json::json!({
        "schema": 1,
        "mission_id": state.mission_id,
        "goal": state.goal,
        "status": state.status,
        "workspace": state.workspace,
        "generated_at": now_secs(),
        "receipts": receipts,
        "checks": checks,
        "artifacts": artifacts,
        "witnesses": witnesses,
        "file_hashes": file_hashes,
        "memory_proposals": state.memory_proposals,
    })
}

/// P3: write <mission dir>/evidence-bundle.json for a mission.
pub fn write_evidence_bundle(mission_id: &str) -> Result<PathBuf, String> {
    let (ledger, _records, state) = open_mission(mission_id)?;
    let bundle = build_evidence_bundle(&state);
    let path = ledger.dir.join("evidence-bundle.json");
    let body = serde_json::to_string_pretty(&bundle).map_err(|e| format!("encode evidence bundle: {e}"))?;
    let tmp = ledger.dir.join(".evidence-bundle.json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("write evidence bundle: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("commit evidence bundle: {e}"))?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// P4: Archivist promotion queue (propose-only; never writes global memory)
// ---------------------------------------------------------------------------

/// One pending promotion candidate in <mission>/promotion-queue.json.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct PromotionEntry {
    pub id: String,
    pub mission_id: String,
    pub text: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub confidence: String,
    #[serde(default)]
    pub provenance: String,
    #[serde(default)]
    pub supersedes: String,
    #[serde(default = "default_pending")]
    pub status: String,
    #[serde(default)]
    pub queued_at: u64,
}

fn default_pending() -> String {
    "pending".to_string()
}

pub fn promotion_queue_path(dir: &Path) -> PathBuf {
    dir.join("promotion-queue.json")
}

/// P4: read the promotion queue beside a mission ledger (empty when absent).
pub fn list_promotion_queue(dir: &Path) -> Vec<PromotionEntry> {
    std::fs::read_to_string(promotion_queue_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// P4: enqueue a memory proposal for later explicit promotion. Writes only the
/// local queue file beside the ledger; global memory is never touched.
pub fn queue_promotion(
    ledger: &Ledger,
    state: &MissionState,
    proposal: &MemoryProposal,
    supersedes: &str,
) -> Result<PathBuf, String> {
    let path = promotion_queue_path(&ledger.dir);
    let mut list = list_promotion_queue(&ledger.dir);
    if list.iter().any(|e| e.mission_id == state.mission_id && e.text == proposal.text) {
        return Ok(path);
    }
    let id = format!("p-{}-{}", state.mission_id, list.len() + 1);
    list.push(PromotionEntry {
        id,
        mission_id: state.mission_id.clone(),
        text: proposal.text.clone(),
        evidence_refs: proposal.evidence_refs.clone(),
        confidence: if proposal.confidence.trim().is_empty() { "medium".to_string() } else { proposal.confidence.clone() },
        provenance: if proposal.provenance.trim().is_empty() {
            format!("atelier:{}", state.mission_id)
        } else {
            proposal.provenance.clone()
        },
        supersedes: if supersedes.trim().is_empty() { proposal.supersedes.clone() } else { supersedes.trim().to_string() },
        status: "pending".to_string(),
        queued_at: now_secs(),
    });
    let body = serde_json::to_string_pretty(&list).map_err(|e| format!("encode promotion queue: {e}"))?;
    let tmp = ledger.dir.join(".promotion-queue.json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("write promotion queue: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("commit promotion queue: {e}"))?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// P1/P5: legacy Close item bridge (close_plan / close_dispatch -> ledger)
// ---------------------------------------------------------------------------

/// P1/P5: deterministic mission id for a bridged legacy Close item.
pub fn legacy_mission_id(item_id: &str) -> String {
    let h = hex(&Sha256::digest(item_id.trim().as_bytes()));
    format!("m-legacy-{}", &h[..10])
}

/// P1/P5: bridge a legacy Close item (created by close_plan/close_dispatch)
/// into an Atelier mission ledger without any GUI. One mission per item id,
/// idempotent: a second call for the same item returns the existing id. The
/// bridged mission is read-only for the Atelier driver (legacy = true) and is
/// visible in close mission list / show.
pub fn bridge_legacy_goal(
    item_id: &str,
    title: &str,
    goal: &str,
    workspace: &str,
    tasks: &[(String, String)],
) -> Result<String, String> {
    let item_id = item_id.trim();
    if item_id.is_empty() {
        return Err("bridge: item id is empty".to_string());
    }
    let mission_id = legacy_mission_id(item_id);
    let dir = atelier_root().join("missions").join(&mission_id);
    let ledger = Ledger::at(dir.clone(), &mission_id);
    if ledger.path().exists() {
        return Ok(mission_id);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("bridge: create {}: {e}", dir.display()))?;
    let g = if goal.trim().is_empty() { title.trim() } else { goal.trim() };
    let g = if g.is_empty() { "legacy Close item" } else { g };
    let mut specs: Vec<ContractSpec> = Vec::new();
    let mut task_titles: Vec<String> = Vec::new();
    for (i, (t, note)) in tasks.iter().enumerate() {
        if specs.len() >= MAX_CONTRACTS {
            break;
        }
        let tt = t.trim();
        if tt.is_empty() {
            continue;
        }
        task_titles.push(tt.to_string());
        let mut acc = Acceptance::default();
        acc.rubric = if note.trim().is_empty() {
            format!("legacy Close task: {tt}")
        } else {
            format!("legacy Close task: {tt} — {}", note.trim())
        };
        let mut spec = ContractSpec {
            id: format!("legacy-{}", i + 1),
            title: tt.to_string(),
            trace_to_goal: g.to_string(),
            deliverable: tt.to_string(),
            prompt: if note.trim().is_empty() { tt.to_string() } else { format!("{tt}\n{}", note.trim()) },
            acceptance: acc,
            deps: Vec::new(),
            attempt_limit: 1,
            context: Vec::new(),
            risk_tier: String::new(),
        };
        spec.risk_tier = classify_risk(&spec).as_str().to_string();
        specs.push(spec);
    }
    if specs.is_empty() {
        task_titles.push(g.to_string());
        let mut acc = Acceptance::default();
        acc.rubric = format!("legacy Close item: {g}");
        specs.push(ContractSpec {
            id: "legacy-1".to_string(),
            title: clip_text(g, 80),
            trace_to_goal: g.to_string(),
            deliverable: g.to_string(),
            prompt: g.to_string(),
            acceptance: acc,
            deps: Vec::new(),
            attempt_limit: 1,
            context: Vec::new(),
            risk_tier: "L1".to_string(),
        });
    }
    ledger.append(Event::MissionCommissioned {
        mission_id: mission_id.clone(),
        goal: g.to_string(),
        workspace: workspace.to_string(),
        contracts: specs,
        budget: Budget::default(),
        schema: ATELIER_SCHEMA,
    })?;
    ledger.append(Event::LegacyBridged {
        mission_id: mission_id.clone(),
        item_id: item_id.to_string(),
        title: clip_text(title, 120),
        tasks: task_titles,
        at: now_secs(),
    })?;
    Ok(mission_id)
}

fn clip_text(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let mut out: String = one.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

// ---------------------------------------------------------------------------
// P1: mission views (work without GUI or runtime.json)
// ---------------------------------------------------------------------------

fn link_item_id(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("run.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("item_id").and_then(|x| x.as_str()).map(String::from))
        .unwrap_or_default()
}

/// The sessions a mission's run link names.
///
/// The lead session is the mission's own conversation; the contract sessions
/// are the workers that forge the contracts. A stop can come from any of
/// them, so all of them identify the mission.
fn link_sessions(dir: &Path) -> Vec<String> {
    let Ok(body) = std::fs::read_to_string(dir.join("run.json")) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(s) = v.get("lead_session").and_then(|x| x.as_str()) {
        ids.push(s.to_string());
    }
    if let Some(map) = v.get("sessions").and_then(|x| x.as_object()) {
        for value in map.values() {
            if let Some(s) = value.as_str() {
                ids.push(s.to_string());
            }
        }
    }
    ids
}

/// One list row for close mission list.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MissionCard {
    pub mission_id: String,
    pub goal: String,
    pub status: String,
    pub status_reason: String,
    pub workspace: String,
    pub created_at: u64,
    pub contracts: usize,
    pub landed: usize,
    pub roots: usize,
    pub roots_landed: usize,
    pub witnesses: usize,
    pub events: usize,
    pub legacy: bool,
    pub legacy_item: String,
    pub item_id: String,
    pub ledger: String,
}

pub fn mission_card(state: &MissionState, ledger: &Ledger) -> MissionCard {
    let roots = state.roots();
    MissionCard {
        mission_id: state.mission_id.clone(),
        goal: state.goal.clone(),
        status: state.status.clone(),
        status_reason: state.status_reason.clone(),
        workspace: state.workspace.clone(),
        created_at: state.created_at,
        contracts: state.contracts.len(),
        landed: state.receipts.len(),
        roots: roots.len(),
        roots_landed: roots.iter().filter(|r| state.root_resolved(r)).count(),
        witnesses: state.witnesses.values().map(|v| v.len()).sum(),
        events: state.events,
        legacy: state.legacy,
        legacy_item: state.legacy_item.clone(),
        item_id: if state.legacy { state.legacy_item.clone() } else { link_item_id(&ledger.dir) },
        ledger: ledger.path().to_string_lossy().to_string(),
    }
}

/// Summary cards for every mission on this machine (newest ledger first).
pub fn mission_cards() -> Vec<MissionCard> {
    let mut out: Vec<MissionCard> = Vec::new();
    for id in list_mission_ids() {
        if let Ok((ledger, _records, state)) = open_mission(&id) {
            out.push(mission_card(&state, &ledger));
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.mission_id.cmp(&b.mission_id)));
    out
}

/// Full JSON view of one mission, rebuilt from the ledger alone.
pub fn mission_show_json(mission_id: &str) -> Result<serde_json::Value, String> {
    let (ledger, _records, state) = open_mission(mission_id)?;
    let card = mission_card(&state, &ledger);
    let mut contracts: Vec<serde_json::Value> = Vec::new();
    for id in &state.order {
        let Some(c) = state.contracts.get(id) else { continue };
        let receipt = state.receipts.get(id);
        let lease = state.leases.get(id);
        contracts.push(serde_json::json!({
            "id": c.id,
            "parent": c.parent,
            "title": c.title,
            "status": state.contract_status.get(id).cloned().unwrap_or_default(),
            "deliverable": c.deliverable,
            "risk_tier": c.risk_tier,
            "write_scope": c.acceptance.write_scope,
            "forbid": c.acceptance.forbid,
            "context": c.context,
            "deps": c.deps,
            "attempts": state.attempts.get(id).copied().unwrap_or(0),
            "attempt_limit": c.attempt_limit,
            "tokens": state.contract_tokens.get(id).copied().unwrap_or(0),
            "leased": lease.is_some(),
            "lease_expires_at": lease.map(|l| l.expires_at),
            "blocked_reason": state.blocks.get(id),
            "rollback_reason": state.rollbacks.get(id),
            "approved_tier": state.approvals.get(id),
            "changed_files": receipt.map(|r| r.changed_files.clone()).unwrap_or_default(),
            "checks_total": receipt.map(|r| r.checks.len()).unwrap_or(0),
            "checks_passed": receipt.map(|r| r.checks.iter().filter(|k| k.passed).count()).unwrap_or(0),
            "witnesses": state.witnesses.get(id).map(|v| v.len()).unwrap_or(0),
            "caused_by": c.caused_by,
            "children": state.children.get(id).cloned().unwrap_or_default(),
        }));
    }
    let leases: Vec<&LeaseInfo> = state.leases.values().collect();
    let witnesses: Vec<serde_json::Value> = state
        .witnesses
        .iter()
        .flat_map(|(id, list)| {
            list.iter().map(move |w| {
                serde_json::json!({
                    "contract_id": id,
                    "attempt": w.attempt,
                    "obligation": w.obligation,
                    "expected": w.expected,
                    "actual": w.actual,
                    "repro": w.repro,
                    "signature": w.signature,
                })
            })
        })
        .collect();
    let receipts: Vec<&LandReceipt> = state.receipts.values().collect();
    Ok(serde_json::json!({
        "mission_id": state.mission_id,
        "goal": state.goal,
        "status": state.status,
        "status_reason": state.status_reason,
        "workspace": state.workspace,
        "created_at": state.created_at,
        "schema": ATELIER_SCHEMA,
        "legacy": state.legacy,
        "legacy_item_id": state.legacy_item,
        "legacy_tasks": state.legacy_tasks,
        "item_id": card.item_id,
        "ledger": ledger.path().to_string_lossy(),
        "budget": state.budget,
        "tokens_used": state.tokens_used,
        "checks_run": state.checks_run,
        "verified": card.roots_landed,
        "total": card.roots,
        "contracts": contracts,
        "leases": leases,
        "witnesses": witnesses,
        "receipts": receipts,
        "blocks": state.blocks,
        "rollbacks": state.rollbacks,
        "approvals": state.approvals,
        "memory_proposals": state.memory_proposals,
        "promotion_queue": list_promotion_queue(&ledger.dir),
        "events": state.events,
    }))
}

fn event_kind(event: &Event) -> String {
    serde_json::to_value(event)
        .ok()
        .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(String::from))
        .unwrap_or_else(|| "unknown".to_string())
}

/// One-line human summary of a ledger event.
pub fn summarize_event(event: &Event) -> String {
    match event {
        Event::MissionCommissioned { goal, contracts, .. } => {
            format!("goal={:?} contracts={}", clip_text(goal, 120), contracts.len())
        }
        Event::BaselineProbed { contract_id, before, passed, .. } => {
            format!("{contract_id} before={before} passed={passed}")
        }
        Event::LeaseIssued { contract_id, attempt, lease_id, expires_at, .. } => {
            format!("{contract_id} attempt={attempt} lease={lease_id} expires_at={expires_at}")
        }
        Event::LeaseHeartbeat { contract_id, lease_id, expires_at, .. } => {
            format!("{contract_id} lease={lease_id} expires_at={expires_at}")
        }
        Event::LeaseReleased { contract_id, lease_id, reason, .. } => {
            format!("{contract_id} lease={lease_id} reason={:?}", clip_text(reason, 120))
        }
        Event::LeaseExpired { contract_id, lease_id, .. } => {
            format!("{contract_id} lease={lease_id} expired")
        }
        Event::AttemptCompleted { record, .. } => {
            format!(
                "{} attempt={} status={} tokens={} answer={:?}",
                record.contract_id, record.attempt, record.status, record.tokens, clip_text(&record.answer, 120)
            )
        }
        Event::InspectorVerdictRecorded { contract_id, attempt, verdict, .. } => {
            format!(
                "{contract_id} attempt={attempt} verdict={} independent={} model={} reason={:?}",
                verdict.verdict, verdict.independent, clip_text(&verdict.model, 60), clip_text(&verdict.reason, 120)
            )
        }
        Event::WitnessFound { contract_id, witness, .. } => {
            format!(
                "{contract_id} [{}] sig={} actual={:?}",
                witness.obligation, witness.signature, clip_text(&witness.actual, 120)
            )
        }
        Event::VerdictPassed { contract_id, attempt, changed_files, checks, .. } => {
            format!(
                "{contract_id} attempt={attempt} changed={:?} checks={}/{}",
                changed_files,
                checks.iter().filter(|c| c.passed).count(),
                checks.len()
            )
        }
        Event::RepairCreated { parent, contract, .. } => {
            format!("{} (repair of {parent})", contract.id)
        }
        Event::ContractLanded { receipt, .. } => {
            format!(
                "{} changed={:?} risk={}",
                receipt.contract_id, receipt.changed_files, receipt.risk_tier
            )
        }
        Event::ContractBlocked { contract_id, reason, .. } => {
            format!("{contract_id} reason={:?}", clip_text(reason, 160))
        }
        Event::MissionLanded { verified, total, .. } => format!("verified {verified}/{total}"),
        Event::MissionBlocked { reason, .. } => format!("reason={:?}", clip_text(reason, 160)),
        Event::MissionPaused { reason, .. } => format!("reason={:?}", clip_text(reason, 160)),
        Event::MissionResumed { .. } => "resumed".to_string(),
        Event::MissionStopped { reason, .. } => format!("reason={:?}", clip_text(reason, 160)),
        Event::ContractRolledBack { contract_id, restored, reason, .. } => {
            format!("{contract_id} restored={restored:?} reason={:?}", clip_text(reason, 120))
        }
        Event::ApprovalGranted { contract_id, tier, approved_by, .. } => {
            format!("{contract_id} tier={tier} by={approved_by}")
        }
        Event::LegacyBridged { item_id, title, tasks, .. } => {
            format!("item={item_id} title={:?} tasks={}", clip_text(title, 80), tasks.len())
        }
        Event::MemoryProposed { proposal, .. } => {
            format!("confidence={} text={:?}", proposal.confidence, clip_text(&proposal.text, 120))
        }
    }
}

/// Ledger events newest-last, bounded to the last limit records.
pub fn mission_events(mission_id: &str, limit: usize) -> Result<Vec<serde_json::Value>, String> {
    let (_ledger, records, _state) = open_mission(mission_id)?;
    let n = if limit == 0 { 50 } else { limit.min(1000) };
    let start = records.len().saturating_sub(n);
    Ok(records[start..]
        .iter()
        .map(|r| {
            serde_json::json!({
                "seq": r.seq,
                "at": r.at,
                "kind": event_kind(&r.event),
                "summary": summarize_event(&r.event),
                "hash": r.hash,
            })
        })
        .collect())
}

fn render_mission_text(state: &MissionState, records: &[LedgerRecord]) -> String {
    let mut s = String::new();
    s.push_str(&format!("mission {} — {}\n", state.mission_id, state.status));
    if !state.status_reason.is_empty() {
        s.push_str(&format!("reason: {}\n", state.status_reason));
    }
    s.push_str(&format!("goal: {}\n", state.goal));
    s.push_str(&format!("workspace: {}\n", state.workspace));
    if state.legacy {
        s.push_str(&format!("legacy Close item: {}\n", state.legacy_item));
    }
    s.push_str(&format!(
        "contracts: {} (landed: {}, witnesses: {}, events: {})\n",
        state.contracts.len(),
        state.receipts.len(),
        state.witnesses.values().map(|v| v.len()).sum::<usize>(),
        records.len()
    ));
    s.push_str("\n--- contracts ---\n");
    for id in &state.order {
        let Some(c) = state.contracts.get(id) else { continue };
        let st = state.contract_status.get(id).map(String::as_str).unwrap_or("?");
        s.push_str(&format!(
            "[{st}] {} — {} (deliverable: {}, risk: {})\n",
            c.id, c.title, c.deliverable, c.risk_tier
        ));
        if let Some(r) = state.receipts.get(id) {
            s.push_str(&format!(
                "    landed: changed={:?} checks={}/{}\n",
                r.changed_files,
                r.checks.iter().filter(|k| k.passed).count(),
                r.checks.len()
            ));
        }
        if let Some(reason) = state.blocks.get(id) {
            s.push_str(&format!("    blocked: {reason}\n"));
        }
        if let Some(reason) = state.rollbacks.get(id) {
            s.push_str(&format!("    rolled back: {reason}\n"));
        }
    }
    if !state.witnesses.is_empty() {
        s.push_str("\n--- witnesses ---\n");
        for (cid, list) in &state.witnesses {
            for w in list {
                s.push_str(&format!(
                    "{cid} attempt {} [{}] {} (sig {})\n",
                    w.attempt, w.obligation, clip_text(&w.actual, 200), w.signature
                ));
            }
        }
    }
    s.push_str("\n--- ledger events ---\n");
    for r in records {
        s.push_str(&format!("#{} {} {}\n", r.seq, event_kind(&r.event), summarize_event(&r.event)));
    }
    s
}

/// P1: bounded read of a mission (default 4000 chars, hard cap 20000). The
/// output is rebuilt from the ledger alone and ends with an explicit
/// truncation marker when it does not fit.
pub fn mission_read(mission_id: &str, limit: usize) -> Result<String, String> {
    let (_ledger, records, state) = open_mission(mission_id)?;
    let full = render_mission_text(&state, &records);
    let cap = if limit == 0 { MISSION_READ_DEFAULT } else { limit.min(MISSION_READ_MAX) };
    let total = full.chars().count();
    if total <= cap {
        return Ok(full);
    }
    let head: String = full.chars().take(cap).collect();
    Ok(format!(
        "{head}\n[... truncated: showing {cap} of {total} chars; pass --limit up to {MISSION_READ_MAX} ...]"
    ))
}

/// P1: metadata + bounded content for close mission read --json.
pub fn mission_read_json(mission_id: &str, limit: usize) -> Result<serde_json::Value, String> {
    let (_ledger, records, state) = open_mission(mission_id)?;
    let cap = if limit == 0 { MISSION_READ_DEFAULT } else { limit.min(MISSION_READ_MAX) };
    let full = render_mission_text(&state, &records);
    let total = full.chars().count();
    let content = mission_read(mission_id, limit)?;
    Ok(serde_json::json!({
        "mission_id": state.mission_id,
        "status": state.status,
        "limit": cap,
        "max_limit": MISSION_READ_MAX,
        "total_chars": total,
        "truncated": total > cap,
        "content": content,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_data_dir<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old_data = std::env::var_os("CLOSE_CODE_DATA_DIR");
        let old_home = std::env::var_os("CLOSE_CODE_HOME");
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir);
        std::env::set_var("CLOSE_CODE_HOME", dir.join("home"));
        let out = f();
        match old_data {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
        match old_home {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        out
    }

    fn check(cmd: &str) -> Check {
        Check {
            command: cmd.to_string(),
            expect_exit: 0,
            timeout_secs: 10,
            stdout_contains: String::new(),
        }
    }

    fn spec(id: &str, acceptance: Acceptance) -> ContractSpec {
        ContractSpec {
            id: id.to_string(),
            title: format!("Task {id}"),
            trace_to_goal: "goal".to_string(),
            deliverable: "out.txt".to_string(),
            prompt: "do the work".to_string(),
            acceptance,
            deps: Vec::new(),
            attempt_limit: 2,
            ..Default::default()
        }
    }

    #[test]
    fn glob_matcher_handles_star_question_and_literals() {
        assert!(glob_match("src/*", "src/main.rs"));
        assert!(glob_match("*.txt", "out.txt"));
        assert!(glob_match("**/test_*.rs", "a/b/test_x.rs"));
        assert!(glob_match("out?.txt", "out1.txt"));
        assert!(!glob_match("src/*", "docs/a.md"));
        assert!(!glob_match("out.txt", "out.txt.bak"));
    }

    #[test]
    fn contract_validation_rejects_missing_acceptance_cycles_and_unknown_deps() {
        let mut a = spec("a", Acceptance::default());
        let err = validate_contracts(&[a.clone()]).unwrap_err();
        assert!(err.contains("no executable acceptance check"), "{err}");

        a.acceptance.checks.push(check("true"));
        assert!(validate_contracts(&[a.clone()]).is_ok());

        let mut b = spec("b", Acceptance::default());
        b.acceptance.rubric = "the doc explains the change".to_string();
        b.deps = vec!["a".to_string()];
        assert!(validate_contracts(&[a.clone(), b.clone()]).is_ok());

        a.deps = vec!["b".to_string()];
        let err = validate_contracts(&[a.clone(), b.clone()]).unwrap_err();
        assert!(err.contains("cycle"), "{err}");

        a.deps = vec!["ghost".to_string()];
        let err = validate_contracts(&[a.clone(), b.clone()]).unwrap_err();
        assert!(err.contains("unknown contract ghost"), "{err}");

        let mut dup = a.clone();
        dup.deps.clear();
        let err = validate_contracts(&[dup.clone(), dup]).unwrap_err();
        assert!(err.contains("duplicate id"), "{err}");
    }

    #[test]
    fn ledger_hash_chain_recovers_torn_tail_and_projection_rebuilds() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::at(tmp.path().join("m1"), "m-test");
        std::fs::create_dir_all(&ledger.dir).unwrap();
        let specs = vec![
            spec("a", Acceptance { checks: vec![check("true")], ..Default::default() }),
            spec("b", Acceptance { checks: vec![check("true")], ..Default::default() }),
        ];
        ledger
            .append(Event::MissionCommissioned {
                mission_id: "m-test".to_string(),
                goal: "g".to_string(),
                workspace: "/tmp".to_string(),
                contracts: specs,
                budget: Budget::default(),
                schema: ATELIER_SCHEMA,
            })
            .unwrap();
        ledger
            .append(Event::LeaseIssued {
                mission_id: "m-test".to_string(),
                contract_id: "a".to_string(),
                attempt: 1,
                lease_id: "l1".to_string(),
                issued_at: 1,
                expires_at: 2,
            })
            .unwrap();
        // A crash leaves a torn final line.
        {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new().append(true).open(ledger.path()).unwrap();
            f.write_all(b"{\"seq\":2,\"prev\":").unwrap();
        }
        let (records, truncated) = ledger.load().unwrap();
        assert!(truncated, "torn tail must be reported and dropped");
        assert_eq!(records.len(), 2);
        let st = project("m-test", &records).unwrap();
        assert_eq!(st.contracts.len(), 2);
        assert_eq!(st.contract_status.get("a").map(String::as_str), Some("leased"));
        assert_eq!(st.contract_status.get("b").map(String::as_str), Some("ready"));
        // The repaired file accepts the next append with a valid chain.
        ledger.append(Event::BaselineProbed { contract_id: "a".into(), before: "n/a".into(), passed: true, detail: String::new() }).unwrap();
        let (records, truncated) = ledger.load().unwrap();
        assert!(!truncated);
        assert_eq!(records.len(), 3);
        assert_eq!(records[2].prev, records[1].hash);
        // Corruption before the tail is refused, not silently dropped.
        let raw = std::fs::read_to_string(ledger.path()).unwrap();
        let mut lines: Vec<&str> = raw.lines().collect();
        lines[1] = "{\"seq\":1,\"prev\":\"x\"}";
        std::fs::write(ledger.path(), lines.join("\n") + "\n").unwrap();
        let err = ledger.load().unwrap_err();
        assert!(err.contains("corrupt at record 1"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn vacuous_acceptance_is_refused_at_commission() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let mut s = spec("a", Acceptance { checks: vec![check("true")], before: "fail".into(), ..Default::default() });
            s.acceptance.checks.push(check("true"));
            let err = commission("g", ws.path(), vec![s], Budget::default()).unwrap_err();
            assert!(err.contains("vacuous_acceptance"), "{err}");
            assert!(list_mission_ids().is_empty(), "a vacuous commission must not write a mission");

            // A check that genuinely fails on the baseline is accepted.
            let s2 = spec("a", Acceptance { checks: vec![check("test -f out.txt")], before: "fail".into(), ..Default::default() });
            let (id, _ledger, st) = commission("g", ws.path(), vec![s2], Budget::default()).unwrap();
            assert_eq!(st.status, "active");
            assert_eq!(st.contracts.len(), 1);
            assert!(find_active_mission("g").as_deref() == Some(id.as_str()));
        });
    }

    #[cfg(unix)]
    #[test]
    fn gate_rejects_forbid_scope_artifact_and_failing_check_then_passes_with_evidence() {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path();
        let before = snapshot_workspace(root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "hello").unwrap();
        let contract = Contract {
            id: "c1".into(), mission_id: "m".into(), parent: None, revision: 0,
            title: "t".into(), trace_to_goal: "g".into(), deliverable: "out.txt".into(),
            prompt: "p".into(),
            acceptance: Acceptance {
                checks: vec![check("test -f out.txt")],
                artifacts: vec!["out.txt".into()],
                write_scope: vec!["out.txt".into(), "src/*".into()],
                forbid: vec![".secret".into()],
                before: "n/a".into(),
                rubric: String::new(),
                ..Default::default()
            },
            deps: Vec::new(), attempt_limit: 2, caused_by: None,
            ..Default::default()
        };
        let after1 = snapshot_workspace(root);
        let g1 = verify_contract(root, &contract, 1, &before, &after1);
        assert!(!g1.passed);
        assert_eq!(g1.witness.as_ref().unwrap().obligation, "artifact");
        assert_eq!(g1.changed_files, vec!["src/a.txt".to_string()]);

        std::fs::write(root.join("out.txt"), "done").unwrap();
        let after2 = snapshot_workspace(root);
        let g2 = verify_contract(root, &contract, 2, &before, &after2);
        assert!(g2.passed, "witness: {:?}", g2.witness);
        assert_eq!(g2.artifacts.len(), 1);
        assert_eq!(g2.artifacts[0].sha256.len(), 64);
        assert!(g2.checks.iter().all(|c| c.passed));

        // Forbidden path wins over everything else.
        std::fs::write(root.join(".secret"), "x").unwrap();
        let g3 = verify_contract(root, &contract, 3, &before, &snapshot_workspace(root));
        assert_eq!(g3.witness.as_ref().unwrap().obligation, "forbid");
        std::fs::remove_file(root.join(".secret")).unwrap();

        // A changed path outside write_scope is a scope witness.
        std::fs::write(root.join("notes.md"), "x").unwrap();
        let g4 = verify_contract(root, &contract, 4, &before, &snapshot_workspace(root));
        assert_eq!(g4.witness.as_ref().unwrap().obligation, "scope");
        std::fs::remove_file(root.join("notes.md")).unwrap();

        // A failing check carries the command as repro.
        let mut failing = contract.clone();
        failing.acceptance.checks = vec![check("echo nope && false")];
        let g5 = verify_contract(root, &failing, 5, &before, &snapshot_workspace(root));
        let w = g5.witness.unwrap();
        assert_eq!(w.obligation, "check");
        assert!(w.repro.contains("false"), "{}", w.repro);
        assert!(w.actual.contains("exit Some(1)"), "{}", w.actual);
        assert_eq!(w.signature.len(), 16);
    }

    #[cfg(unix)]
    #[test]
    fn repair_loop_lands_mission_and_memory_is_propose_only() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let s = spec("c1", Acceptance { checks: vec![check("test -f out.txt")], before: "fail".into(), ..Default::default() });
            let (mid, ledger, mut st) = commission("ship it", ws.path(), vec![s], Budget::default()).unwrap();
            let root = ws.path();
            let (attempt, _lease) = issue_lease(&ledger, &st, "c1", 60).unwrap();
            assert_eq!(attempt, 1);
            st.recover_after_restart();
            assert_eq!(st.contract_status.get("c1").map(String::as_str), Some("ready"));

            let snap0 = BTreeMap::new();
            let snap1 = snapshot_workspace(root);
            let gate = verify_contract(root, &st.contracts["c1"], attempt, &snap0, &snap1);
            assert!(!gate.passed);
            let w = gate.witness.clone().unwrap();
            record_witness(&ledger, &st, w.clone()).unwrap();
            let repair = create_repair(&ledger, &st, "c1", &w, 2).unwrap();
            assert_eq!(repair.id, "c1.r1");
            assert!(repair.prompt.contains("Repair required"), "repair prompt");
            assert!(repair.prompt.contains("test -f out.txt"), "repro carried into the repair prompt");

            let (records, _) = ledger.load().unwrap();
            st = project(&mid, &records).unwrap();
            assert_eq!(st.contract_status.get("c1").map(String::as_str), Some("repaired"));
            assert_eq!(st.ready_contracts().len(), 1);
            assert_eq!(st.ready_contracts()[0].id, "c1.r1");
            assert!(!st.all_roots_resolved());

            // Second repair round is refused once the cap is reached.
            std::fs::write(root.join("out.txt"), "fixed").unwrap();
            let after = snapshot_workspace(root);
            let g2 = verify_contract(root, &st.contracts["c1.r1"], 1, &snap0, &after);
            assert!(g2.passed, "witness: {:?}", g2.witness);
            record_verdict_passed(&ledger, &st, "c1.r1", 1, &g2).unwrap();
            let receipt = land_contract(&ledger, &st, "c1.r1", 1, &g2).unwrap();
            assert_eq!(receipt.changed_files, vec!["out.txt".to_string()]);
            assert_eq!(receipt.checks.len(), 1);

            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "landed", "a landed repair resolves its root");
            assert!(st.root_resolved("c1"));

            // Repeated witness signature detection.
            let sig1 = witness_signature("check", "e", "a", "cmd");
            let sig2 = witness_signature("check", "e", "a", "cmd");
            assert_eq!(sig1, sig2);
            let w2 = create_repair(&ledger, &project(&mid, &records).unwrap(), "c1", &w, 2);
            // c1 has 1 repair child; the second is allowed by max_repair_rounds=2.
            assert!(w2.is_ok());
            let (records2, _) = ledger.load().unwrap();
            let w3 = create_repair(&ledger, &project(&mid, &records2).unwrap(), "c1", &w, 2);
            assert!(w3.is_err());

            // Distill is propose-only: a local file beside the ledger.
            let path = propose_memory(&ledger, &st, "out.txt is produced by check-c1", vec!["check:test -f out.txt".into()], "medium").unwrap();
            assert!(path.exists());
            let list: Vec<MemoryProposal> = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].source_mission, mid);
        });
    }

    #[cfg(unix)]
    #[test]
    fn blocking_a_root_blocks_the_mission_and_budget_caps_leases() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let mut s = spec("c1", Acceptance { checks: vec![check("test -f nope")], before: "fail".into(), ..Default::default() });
            s.attempt_limit = 1;
            let mut budget = Budget::default();
            budget.max_checks = 5;
            let (mid, ledger, st) = commission("g", ws.path(), vec![s], budget).unwrap();
            let (a, _) = issue_lease(&ledger, &st, "c1", 60).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert!(issue_lease(&ledger, &st, "c1", 60).is_err(), "leased contract cannot get a second lease");
            st_recover(&mut st.clone(), &ledger);
            let (records, _) = ledger.load().unwrap();
            let mut st = project(&mid, &records).unwrap();
            st.recover_after_restart();
            assert!(issue_lease(&ledger, &st, "c1", 60).is_err(), "attempt limit 1 is enforced");
            record_attempt(&ledger, &st, AttemptRecord { contract_id: "c1".into(), attempt: a, session_id: "s1".into(), status: "failed".into(), answer: "nope".into(), model: "mock".into(), tokens: 10, at: 1 }).unwrap();
            block_contract(&ledger, &st, "c1", "attempt_limit reached").unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "blocked");
            assert!(st.blocks.contains_key("c1"));
            assert!(st.budget_exhausted().is_none());
        });
    }

    fn st_recover(_st: &mut MissionState, _ledger: &Ledger) {}

    #[cfg(unix)]
    #[test]
    fn parallel_contracts_with_dependency_land_in_order() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let a = spec("a", Acceptance { checks: vec![check("test -f a.txt")], ..Default::default() });
            let mut b = spec("b", Acceptance { checks: vec![check("test -f b.txt")], ..Default::default() });
            b.deps = vec!["a".into()];
            let (mid, ledger, _st) = commission("g", ws.path(), vec![a, b], Budget::default()).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            let ready: Vec<String> = st.ready_contracts().iter().map(|c| c.id.clone()).collect();
            assert_eq!(ready, vec!["a".to_string()], "b waits for a");
            let root = ws.path();
            let before = snapshot_workspace(root);
            let _ = issue_lease(&ledger, &st, "a", 60).unwrap();
            std::fs::write(root.join("a.txt"), "a").unwrap();
            let ga = verify_contract(root, &st.contracts["a"], 1, &before, &snapshot_workspace(root));
            assert!(ga.passed);
            land_contract(&ledger, &st, "a", 1, &ga).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            let ready: Vec<String> = st.ready_contracts().iter().map(|c| c.id.clone()).collect();
            assert_eq!(ready, vec!["b".to_string()]);
            assert_eq!(st.status, "active", "mission waits for b");
            let _ = issue_lease(&ledger, &st, "b", 60).unwrap();
            std::fs::write(root.join("b.txt"), "b").unwrap();
            let gb = verify_contract(root, &st.contracts["b"], 1, &before, &snapshot_workspace(root));
            assert!(gb.passed, "witness: {:?}", gb.witness);
            land_contract(&ledger, &st, "b", 1, &gb).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "landed");
            assert_eq!(st.receipts.len(), 2);
        });
    }

    #[test]
    fn parse_plan_accepts_tasks_alias_and_fills_defaults() {
        let v = serde_json::json!({
            "goal": "g",
            "tasks": [
                { "title": "A", "deliverable": "a.txt", "prompt": "do a",
                  "acceptance": { "checks": [ { "command": "test -f a.txt" } ], "before": "fail" } },
                { "id": "b", "title": "B", "deliverable": "b.txt", "prompt": "do b",
                  "acceptance": { "rubric": "clear", "checks": [] }, "deps": ["c1"] }
            ]
        });
        let specs = parse_plan(&v).unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].id, "c1");
        assert_eq!(specs[0].attempt_limit, DEFAULT_ATTEMPT_LIMIT);
        assert_eq!(specs[0].acceptance.checks[0].expect_exit, 0);
        assert_eq!(specs[1].id, "b");
        assert!(validate_contracts(&specs).is_ok());
        let bad = serde_json::json!({ "goal": "g" });
        assert!(parse_plan(&bad).unwrap_err().contains("plan_invalid"));
    }
    #[cfg(unix)]
    #[test]
    fn p2_leases_respect_write_sets_heartbeats_ttl_and_pause_stop() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let mk = |id: &str, scope: &str, deliverable: &str| {
                let mut a = Acceptance { checks: vec![check("true")], write_scope: vec![scope.into()], ..Default::default() };
                let mut s = spec(id, a);
                s.deliverable = deliverable.into();
                s
            };
            let a = mk("a", "a/**", "a/out.txt");
            let b = mk("b", "b/**", "b/out.txt");
            let c = mk("c", "a/other.txt", "a/other.txt");
            let (mid, ledger, mut st) = commission("g", ws.path(), vec![a, b, c], Budget::default()).unwrap();
            assert!(validate_contracts(&[spec("x", Acceptance { checks: vec![check("true")], write_scope: vec!["a/x".into()], ..Default::default() })]).is_ok());

            // Disjoint write sets may hold concurrent leases.
            let (ta, la) = issue_lease_with(&ledger, &st, "a", 60, "w1").unwrap();
            assert_eq!(ta, 1);
            let (records, _) = ledger.load().unwrap();
            st = project(&mid, &records).unwrap();
            let tb = issue_lease(&ledger, &st, "b", 60).expect("disjoint scope b may lease");
            assert_eq!(tb.0, 1);
            let (records, _) = ledger.load().unwrap();
            st = project(&mid, &records).unwrap();
            // Overlapping write set conflicts with the live lease on a.
            let err = issue_lease(&ledger, &st, "c", 60).unwrap_err();
            assert!(err.contains("lease_conflict"), "{err}");
            assert_eq!(st.leases.len(), 2);
            assert!(st.leases["a"].write_set.contains(&"a/**".to_string()));

            // Heartbeat extends the TTL.
            let before = st.leases["a"].expires_at;
            let new_exp = heartbeat_lease(&ledger, &st, "a", &la, 600).unwrap();
            assert!(new_exp >= before);
            let (records, _) = ledger.load().unwrap();
            st = project(&mid, &records).unwrap();
            assert_eq!(st.leases["a"].expires_at, new_exp);

            // Expiry reclaims stale leases deterministically (no sleeps).
            let n = expire_stale_leases(&ledger, &st, new_exp + 1).unwrap();
            assert_eq!(n, 2, "both leases expired at now = exp+1");
            let (records, _) = ledger.load().unwrap();
            st = project(&mid, &records).unwrap();
            assert!(st.leases.is_empty());
            assert_eq!(st.contract_status.get("a").map(String::as_str), Some("ready"));

            // Pause blocks new leases until resumed.
            pause_mission(&ledger, &st, "operator pause").unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "paused");
            assert!(st.ready_contracts().is_empty());
            assert!(issue_lease(&ledger, &st, "a", 60).unwrap_err().contains("paused"));
            resume_mission(&ledger, &st).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "active");
            assert!(issue_lease(&ledger, &st, "a", 60).is_ok());
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            // Stop releases live leases and closes the mission.
            stop_mission(&ledger, &st, "operator stop").unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "stopped");
            assert!(st.leases.is_empty());
            assert!(issue_lease(&ledger, &st, "b", 60).is_err());
        });
    }

    #[cfg(unix)]
    #[test]
    fn p2_contract_token_slice_blocks_further_leases() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let mut s = spec("c1", Acceptance { checks: vec![check("true")], ..Default::default() });
            s.attempt_limit = 3;
            let mut budget = Budget::default();
            budget.contract_max_tokens = 100;
            let (mid, ledger, st) = commission("g", ws.path(), vec![s], budget).unwrap();
            let (attempt, lease_id) = issue_lease(&ledger, &st, "c1", 60).unwrap();
            record_attempt(&ledger, &st, AttemptRecord {
                contract_id: "c1".into(), attempt, session_id: "s".into(), status: "done".into(),
                answer: "a".into(), model: "m".into(), tokens: 120, at: 1,
            }).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            release_lease(&ledger, &st, "c1", &lease_id, "hand back").unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.contract_tokens.get("c1").copied(), Some(120));
            let reason = st.contract_budget_exhausted("c1").unwrap();
            assert!(reason.contains("contract_budget_exhausted"), "{reason}");
            assert!(issue_lease(&ledger, &st, "c1", 60).unwrap_err().contains("contract_budget_exhausted"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn p3_gate_diff_limit_new_test_artifact_schema_and_ancestor_dedup() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let root = ws.path();
            std::fs::write(root.join("base.txt"), "one\ntwo\nthree\n").unwrap();
            let mut acc = Acceptance {
                checks: vec![check("true")],
                write_scope: vec!["**".into()],
                max_diff_lines: 2,
                requires_new_test: true,
                artifact_schema: vec![ArtifactRule {
                    path: "report/*.json".into(),
                    min_bytes: 5,
                    must_contain: vec!["ok".into()],
                    must_not_contain: vec!["forbidden".into()],
                }],
                ..Default::default()
            };
            let contract = Contract {
                id: "c1".into(), mission_id: "m".into(), title: "t".into(), deliverable: "report/out.json".into(),
                prompt: "p".into(), acceptance: acc.clone(), attempt_limit: 2, ..Default::default()
            };
            let s0 = snapshot_full(root);
            // Requires a new test file: editing only base.txt is a new_test witness.
            std::fs::write(root.join("base.txt"), "one\nchanged\ntwo\nthree\n").unwrap();
            let s1 = snapshot_full(root);
            let g = verify_contract_full(root, &contract, 1, &s0, &s1);
            assert_eq!(g.witness.as_ref().unwrap().obligation, "new_test");

            // Add a test file with a large diff: diff_limit witness.
            std::fs::create_dir_all(root.join("tests")).unwrap();
            std::fs::write(root.join("tests/t.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
            let s2 = snapshot_full(root);
            let g = verify_contract_full(root, &contract, 2, &s0, &s2);
            let w = g.witness.unwrap();
            assert_eq!(w.obligation, "diff_limit", "{w:?}");
            acc.max_diff_lines = 100;
            let mut c2 = contract.clone();
            c2.acceptance = acc.clone();
            // artifact schema: missing match, then missing text, then forbidden text, then ok.
            let g = verify_contract_full(root, &c2, 3, &s0, &s2);
            assert_eq!(g.witness.as_ref().unwrap().obligation, "artifact_schema");
            std::fs::create_dir_all(root.join("report")).unwrap();
            std::fs::write(root.join("report/out.json"), "{\"v\":1}").unwrap();
            let g = verify_contract_full(root, &c2, 4, &s0, &snapshot_full(root));
            assert!(g.witness.as_ref().unwrap().actual.contains("does not contain required text"), "{:?}", g.witness);
            std::fs::write(root.join("report/out.json"), "forbidden ok ok").unwrap();
            let g = verify_contract_full(root, &c2, 5, &s0, &snapshot_full(root));
            assert!(g.witness.as_ref().unwrap().actual.contains("forbidden text"), "{:?}", g.witness);
            std::fs::write(root.join("report/out.json"), "ok report").unwrap();
            let g = verify_contract_full(root, &c2, 6, &s0, &snapshot_full(root));
            assert!(g.passed, "witness: {:?}", g.witness);

            // Signature dedup across ancestors.
            let mut a = spec("r", Acceptance { checks: vec![check("true")], ..Default::default() });
            a.attempt_limit = 3;
            let (mid, ledger, st) = commission("g", root, vec![a], Budget::default()).unwrap();
            let w = make_witness("r", 1, "check", "e", "a", "cmd", vec![]);
            record_witness(&ledger, &st, w.clone()).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert!(!st.signature_in_ancestors("r", &w.signature), "self is not an ancestor");
            let repair = create_repair(&ledger, &st, "r", &w, 3).unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert!(st.signature_in_ancestors(&repair.id, &w.signature), "parent witness signature is inherited");
            let w2 = make_witness(&repair.id, 1, "check", "e2", "a2", "cmd2", vec![]);
            assert!(!st.signature_in_ancestors(&repair.id, &w2.signature));
        });
    }

    #[cfg(unix)]
    #[test]
    fn p3_transactional_land_rollback_and_evidence_bundle() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let root = ws.path();
            let s = spec("c1", Acceptance { checks: vec![check("test -f out.txt")], ..Default::default() });
            let (mid, ledger, st) = commission("g", root, vec![s], Budget::default()).unwrap();
            let (attempt, _lease) = issue_lease(&ledger, &st, "c1", 60).unwrap();
            let before = snapshot_workspace(root);
            std::fs::write(root.join("out.txt"), "v1").unwrap();
            let after = snapshot_workspace(root);
            let gate = verify_contract(root, &st.contracts["c1"], attempt, &before, &after);
            assert!(gate.passed);
            record_verdict_passed(&ledger, &st, "c1", attempt, &gate).unwrap();
            let receipt = transactional_land(&ledger, &st, root, "c1", attempt, &gate).unwrap();
            assert_eq!(receipt.risk_tier.len(), 2);
            let backup = ledger.dir.join("backups").join("c1").join("files").join("out.txt");
            assert!(backup.exists(), "changed file backed up before land");
            assert!(ledger.dir.join("evidence-bundle.json").exists() == false);
            let bundle = write_evidence_bundle(&mid).unwrap();
            assert!(bundle.exists());
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&bundle).unwrap()).unwrap();
            assert_eq!(v["mission_id"], mid.as_str());
            assert!(v["file_hashes"].as_array().unwrap().iter().any(|f| f["path"] == "out.txt" && f["status"] == "present"));

            // A post-land step corrupts the file; rollback restores the backup.
            std::fs::write(root.join("out.txt"), "corrupted").unwrap();
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            let restored = rollback_land(&ledger, &st, root, "c1", "post_land_failed: simulated").unwrap();
            assert_eq!(restored, vec!["out.txt".to_string()]);
            assert_eq!(std::fs::read_to_string(root.join("out.txt")).unwrap(), "v1");
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert!(st.receipts.is_empty(), "rolled back contract is no longer landed");
            assert_eq!(st.contract_status.get("c1").map(String::as_str), Some("blocked"));
            assert!(st.rollbacks.contains_key("c1"));
            assert_eq!(st.status, "blocked");
            let raw = std::fs::read_to_string(ledger.path()).unwrap();
            assert!(raw.contains("contract_rolled_back"), "{raw}");
        });
    }

    #[cfg(unix)]
    #[test]
    fn p4_risk_tiers_promotion_queue_legacy_bridge_and_mission_views() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            // Risk classification is deterministic.
            let docs = {
                let mut s = spec("d", Acceptance { checks: vec![check("test -s docs/a.md")], write_scope: vec!["docs/*.md".into()], ..Default::default() });
                s.deliverable = "docs/a.md".into();
                classify_risk(&s)
            };
            assert_eq!(docs, RiskTier::L0);
            let scoped = {
                let mut s = spec("s", Acceptance { checks: vec![check("test -f out.txt")], write_scope: vec!["out.txt".into()], ..Default::default() });
                s.deliverable = "out.txt".into();
                classify_risk(&s)
            };
            assert_eq!(scoped, RiskTier::L1);
            let shell = {
                let mut s = spec("sh", Acceptance { checks: vec![check("echo a > out.txt")], write_scope: vec!["out.txt".into()], ..Default::default() });
                s.deliverable = "out.txt".into();
                classify_risk(&s)
            };
            assert_eq!(shell, RiskTier::L2);
            let unscoped = spec("u", Acceptance { checks: vec![check("test -f out.txt")], ..Default::default() });
            assert_eq!(classify_risk(&unscoped), RiskTier::L3);
            let dangerous = {
                let mut s = spec("x", Acceptance { checks: vec![check("sudo rm -rf /")], write_scope: vec![".env".into()], ..Default::default() });
                s.deliverable = ".env".into();
                classify_risk(&s)
            };
            assert_eq!(dangerous, RiskTier::L4);
            assert_eq!(RiskTier::parse("l2"), Some(RiskTier::L2));
            assert!(RiskTier::L4 > RiskTier::L1);

            // Context validation: relative paths only.
            assert!(validate_relative_path("src/a.rs").is_ok());
            assert!(validate_relative_path("../etc/passwd").is_err());
            assert!(validate_relative_path("/abs/path").is_err());
            let mut bad = spec("b", Acceptance { checks: vec![check("true")], ..Default::default() });
            bad.context = vec!["../escape.txt".into()];
            assert!(validate_contracts(&[bad]).unwrap_err().contains("context path"));

            // Promotion queue is local and never global memory.
            let s = spec("p1", Acceptance { checks: vec![check("true")], ..Default::default() });
            let (mid, ledger, st) = commission("g", ws.path(), vec![s], Budget::default()).unwrap();
            let (_path, proposal) = propose_memory_with(&ledger, &st, "fact one", vec!["check:true".into()], "high", "archivist:test", "").unwrap();
            assert_eq!(proposal.provenance, "archivist:test");
            let q = queue_promotion(&ledger, &st, &proposal, "").unwrap();
            let q2 = queue_promotion(&ledger, &st, &proposal, "").unwrap();
            assert_eq!(q, q2);
            let list = list_promotion_queue(&ledger.dir);
            assert_eq!(list.len(), 1, "queueing the same proposal is idempotent");
            assert_eq!(list[0].status, "pending");
            assert_eq!(list[0].provenance, "archivist:test");
            let (_p2, prop2) = propose_memory_with(&ledger, &st, "fact two", vec![], "medium", "archivist:test", &list[0].id).unwrap();
            assert_eq!(prop2.supersedes, list[0].id);
            queue_promotion(&ledger, &st, &prop2, "").unwrap();
            let list = list_promotion_queue(&ledger.dir);
            assert_eq!(list.len(), 2);

            // Legacy bridge: deterministic, idempotent, read-only for the driver.
            let tasks = vec![("Wire the API".to_string(), "update handler".to_string()), ("Add tests".to_string(), String::new())];
            let bmid = bridge_legacy_goal("item-abc123", "Legacy item", "Ship the legacy plan", "/tmp/ws", &tasks).unwrap();
            assert_eq!(bmid, legacy_mission_id("item-abc123"));
            assert_eq!(bridge_legacy_goal("item-abc123", "Legacy item", "Ship the legacy plan", "/tmp/ws", &tasks).unwrap(), bmid);
            let (_l, _r, bst) = open_mission(&bmid).unwrap();
            assert!(bst.legacy);
            assert_eq!(bst.legacy_item, "item-abc123");
            assert_eq!(bst.legacy_tasks.len(), 2);
            assert_eq!(bst.status, "legacy");
            assert!(bst.ready_contracts().is_empty(), "legacy missions are not driven by close super");
            assert!(find_active_mission("Ship the legacy plan").is_none(), "legacy missions are never auto-resumed");
            let cards = mission_cards();
            assert!(cards.iter().any(|c| c.mission_id == bmid && c.legacy && c.legacy_item == "item-abc123"), "{cards:?}");
            let shown = mission_show_json(&bmid).unwrap();
            assert_eq!(shown["legacy"], true);
            assert_eq!(shown["contracts"].as_array().unwrap().len(), 2);

            // Mission views: bounded read with explicit truncation marker and hard cap.
            let full = mission_read(&mid, 100000).unwrap();
            let tiny = mission_read(&mid, 60).unwrap();
            assert!(tiny.chars().count() < full.chars().count());
            assert!(tiny.contains("[... truncated: showing 60 of"), "{tiny}");
            assert!(tiny.chars().count() <= 60 + 120);
            let meta = mission_read_json(&mid, 20).unwrap();
            assert_eq!(meta["truncated"], true);
            assert_eq!(meta["max_limit"], MISSION_READ_MAX);
            let events = mission_events(&mid, 2).unwrap();
            assert_eq!(events.len(), 2, "bounded to the last 2 records: {events:?}");
            assert_eq!(events[1]["kind"], "memory_proposed");
            let all_events = mission_events(&mid, 50).unwrap();
            assert_eq!(all_events[0]["kind"], "mission_commissioned");
            assert_eq!(all_events.len(), 3);
            let show = mission_show_json(&mid).unwrap();
            assert_eq!(show["mission_id"], mid.as_str());
            assert_eq!(show["contracts"][0]["risk_tier"], "L3");
        });
    }

    /// v5.3.0: a stop reaches the mission that is running, and only that one.
    ///
    /// Before this the terminal could cancel a turn but not the Atelier
    /// mission behind it, so the driver kept forging contracts after the user
    /// pressed Stop.
    #[test]
    fn v530_stop_reaches_the_running_mission_of_a_conversation() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        with_data_dir(data.path(), || {
            let s = spec("c1", Acceptance { checks: vec![check("test -f out.txt")], before: "fail".into(), ..Default::default() });
            let (mid, ledger, st) = commission("g", ws.path(), vec![s], Budget::default()).unwrap();
            assert_eq!(st.status, "active");
            assert_eq!(running_mission_ids(), vec![mid.clone()]);

            // The run link names the conversations that belong to the mission:
            // the lead session and every contract session.
            std::fs::write(
                ledger.dir.join("run.json"),
                r#"{"item_id":"item-1","lead_session":"sess-lead","cwd":"/tmp","sessions":{"c1":"sess-contract"}}"#,
            )
            .unwrap();
            assert_eq!(mission_for_session("sess-lead").as_deref(), Some(mid.as_str()));
            assert_eq!(mission_for_session("sess-contract").as_deref(), Some(mid.as_str()));
            assert_eq!(mission_for_session("unrelated"), None);
            assert_eq!(mission_for_session(""), None);

            // The stop lands in the ledger.
            let stopped = stop_session_mission("sess-lead", "stopped by the test").unwrap();
            assert_eq!(stopped, vec![mid.clone()]);
            let (records, _) = ledger.load().unwrap();
            let st = project(&mid, &records).unwrap();
            assert_eq!(st.status, "stopped");
            assert!(running_mission_ids().is_empty(), "a stopped mission is not running");

            // A mission that is already stopped is not running any more, so a
            // second stop reaches nothing.
            assert!(stop_session_mission("sess-lead", "again").unwrap().is_empty());
        });
    }
}
