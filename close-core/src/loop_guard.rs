//! v3.0.6 — the loop ledger: a repeated READ is a loop too.
//!
//! WHY THIS EXISTS. The 3.0.5 breakers only looked at mutations: the doom-loop
//! rejection matched write_file/edit_file/delete_file, and NoProgressGuard
//! counted "duplicate-only rounds" without ever naming what was repeated. A
//! model that re-read the same unchanged file, or re-ran the same search, could
//! burn a whole turn without a single record that says "this road was already
//! tried".
//!
//! WHAT THE PAPER SAYS. DeLoop (arXiv:2610.19376) §3.1 defines a looping action
//! as a call that repeats an earlier call *and gets the same observation back*:
//! "Thus, that step adds no new information." It also states the converse
//! explicitly: "A repeated call with a new observation is not a looping action."
//! §3.3 shows loops become far more common once history is compressed (Qwen3-8B:
//! 29.0% of runs with full history, 57.3% under summarization), and that a
//! quarter of compressed runs repeat a call that is still verbatim in context.
//!
//! So the signature here is (canonical call, observation digest) — never the
//! call alone. A re-read AFTER an edit returns a different observation and is
//! therefore productive; that is what keeps "change it, then read it again" out
//! of the loop label.
//!
//! THRESHOLD. §2 and Appendix D/E: "OpenHands flags an agent as stuck when the
//! same action returns the same observation four or more times", and DeLoop's
//! own structural detector flags a step on its FIRST repeat. The per-step rule
//! is a training label; a runtime interruption at one repeat would fire on every
//! legitimate double-check, so the intervention here starts at four identical
//! observations (the OpenHands bar the paper cites as the practical rule) and
//! repeats every two thereafter. Counting starts at the first repeat, so the
//! notice can say how many times the road was tried.
//!
//! NOT A BLOCKER, NOT A KILL SWITCH. §2 reports that with a blocker refusing
//! repeated calls the model still proposes an already executed call in 71.3% of
//! tasks (69.8% without the blocker); §G.9 Table 18 reports stuck-nudge at 58.7%
//! and stuck-stop at 57.3% against a 57.3% baseline. Refusing the call or ending
//! the turn therefore does not make the model change its mind — it only moves
//! the failure. What the model cannot reconstruct after compaction is *what it
//! already tried*, so that list is what this module keeps and hands back.
//!
//! PERSISTENCE. The counters live in an append-only JSONL file under the app
//! data root, keyed by session. Compaction rewrites the transcript, not this
//! file, so a count that reached 3 before a compaction and 4 after still fires —
//! which is exactly the failure mode §3.3 describes.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Identical (call, observation) pairs needed before the model is told.
///
/// Four is the bar the DeLoop paper cites for a practical stuck detector
/// (§2 / Appendix D): "the same action returns the same observation four or
/// more times". One or two would fire on an ordinary double-check.
pub const LOOP_TRIGGER_REPEATS: usize = 4;

/// After the first notice, repeat it every N further identical observations.
/// The repeat is a stronger reminder, not a new rule.
pub const LOOP_ESCALATE_EVERY: usize = 2;

/// How many observations a signature stays "recent". A read of the same file at
/// step 5 and step 200 of a long task is not one loop; only repeats close
/// together are. Compaction does not consume observations, so a window survives
/// it naturally.
pub const LOOP_WINDOW: usize = 24;

/// How many distinct "already tried" labels are kept for the notice.
pub const TRIED_KEEP: usize = 16;

/// In-memory cap on live signatures (a very long session must not grow forever).
pub const MAX_ENTRIES: usize = 512;

/// Rewrite the state file when it grows past this size.
pub const MAX_STATE_BYTES: u64 = 262_144;

/// What the loop guard found, ready to hand to the model and to the log.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopNotice {
    /// The tool whose repeat was detected.
    pub tool: String,
    /// How many times this exact (call, observation) pair has been seen.
    pub repeats: usize,
    /// One-line readable description of the repeated call.
    pub label: String,
    /// Every distinct call tried in this session, most recent last.
    pub tried: Vec<String>,
    /// Concrete alternatives this tool has not used yet.
    pub untried: Vec<String>,
    /// 1 for the first notice, 2 for the next, ...
    pub escalation: usize,
    /// The readable record written to session state and to the log.
    pub line: String,
    /// The role=user message injected after the tool results.
    pub message: String,
    /// True while the notice should also reset the convergence guard: the model
    /// has just been given new information, so the next round is not "no
    /// progress" yet. Later notices stop resetting, so a model that ignores the
    /// guidance still converges (see the module docs for why we never block).
    pub resets_stall: bool,
}

/// One persisted observation of a call signature.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StateLine {
    /// "seen" | "loop".
    kind: String,
    /// Monotonic observation counter for the whole session.
    seq: usize,
    /// Stable signature: canonical call + observation digest.
    sig: String,
    tool: String,
    label: String,
    count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    escalation: Option<usize>,
    /// The human-readable sentence; present on "loop" lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<String>,
}

#[derive(Debug, Clone)]
struct Entry {
    tool: String,
    label: String,
    count: usize,
    last_seq: usize,
    escalation: usize,
}

/// The ledger of (call, observation) signatures for one session.
#[derive(Debug)]
pub struct LoopGuard {
    session: String,
    path: Option<PathBuf>,
    seq: usize,
    entries: HashMap<String, Entry>,
    /// Distinct labels in the order they were first tried.
    tried: Vec<String>,
    /// Set when the state file could not be read or written (issue-22).
    io_failed: std::cell::Cell<bool>,
}

impl LoopGuard {
    /// Build the guard for one run, replaying whatever session state exists.
    ///
    /// dir overrides the state directory (tests and portable installs); None
    /// means the app data root's loop_state/. session is the conversation; when
    /// it is empty the task id is used, so a CLI turn still gets its own file.
    pub fn for_session(session: &str, task: &str, dir: Option<&str>) -> Self {
        // No identity at all (many unit tests run an Agent with the default
        // config): keep the ledger in memory. Writing a shared "default.jsonl"
        // would make every anonymous run append to one file — cross-run state
        // where there is no run to attribute it to, and a needless file write
        // in the user's data root.
        if session.trim().is_empty() && task.trim().is_empty() {
            return Self::in_memory("anonymous");
        }
        let key = if !session.trim().is_empty() {
            session.trim()
        } else {
            task.trim()
        };
        let root = match dir {
            Some(d) if !d.trim().is_empty() => PathBuf::from(d),
            _ => crate::paths::data_root().join("loop_state"),
        };
        // The "loop-" prefix keeps a session id from ever BEING a platform
        // special name (Windows still refuses CON/PRN/NUL as file names).
        let path = root.join(format!("loop-{}.jsonl", safe_name(key)));
        Self::at_path(key, path)
    }

    /// Same, with an explicit state file. Used by tests and by callers that
    /// already know where session state lives.
    pub fn at_path(session: &str, path: PathBuf) -> Self {
        let mut guard = Self {
            session: session.to_string(),
            path: Some(path),
            seq: 0,
            entries: HashMap::new(),
            tried: Vec::new(),
            io_failed: std::cell::Cell::new(false),
        };
        guard.replay();
        guard
    }

    /// A guard that never touches disk. Only for callers that explicitly want
    /// no session state (none today; kept so the type is usable in isolation).
    pub fn in_memory(session: &str) -> Self {
        Self {
            session: session.to_string(),
            path: None,
            seq: 0,
            entries: HashMap::new(),
            tried: Vec::new(),
            io_failed: std::cell::Cell::new(false),
        }
    }

    /// Where the session state is written, for tests and for the log line.
    pub fn state_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// True once a read or write of the state file has failed.
    ///
    /// v3.0.6 (issue-22): the file used to fail SILENTLY. In-turn the notice still
    /// fired (it is computed from memory), so the turn looked guarded, while the
    /// next turn replayed an empty file and every count restarted at 0 — the one
    /// guarantee this module exists for ("the count survives compaction") was gone
    /// with no log line anywhere.
    pub fn state_is_memory_only(&self) -> bool {
        self.io_failed.get()
    }

    /// Every distinct call tried this session (most recent last).
    pub fn tried(&self) -> &[String] {
        &self.tried
    }

    /// Feed one finished call in. Returns a notice when this was the Nth
    /// identical (call, observation) pair.
    pub fn observe(&mut self, tool: &str, args: &Value, observation: &str) -> Option<LoopNotice> {
        self.seq += 1;
        let seq = self.seq;
        // Forget signatures that have not been seen for a whole window BEFORE
        // counting this one: a read 25 observations after the previous one is a
        // fresh read, not the 4th beat of a loop.
        self.prune(seq);
        let canonical = format!("{tool}:{}", canonical_json(args));
        let sig = format!("{}#{:016x}", canonical, digest(observation.as_bytes()));
        let label = label_for(tool, args);

        if !self.tried.contains(&label) {
            self.tried.push(label.clone());
            if self.tried.len() > TRIED_KEEP {
                self.tried.remove(0);
            }
        }

        let (count, escalation) = {
            let entry = self.entries.entry(sig.clone()).or_insert(Entry {
                tool: tool.to_string(),
                label: label.clone(),
                count: 0,
                last_seq: seq,
                escalation: 0,
            });
            entry.count += 1;
            entry.last_seq = seq;
            (entry.count, entry.escalation)
        };

        self.append(&StateLine {
            kind: "seen".into(),
            seq,
            sig: sig.clone(),
            tool: tool.to_string(),
            label: label.clone(),
            count,
            escalation: None,
            line: None,
        });

        let due = count >= LOOP_TRIGGER_REPEATS
            && (count - LOOP_TRIGGER_REPEATS) % LOOP_ESCALATE_EVERY == 0;
        if !due {
            return None;
        }

        let escalation = escalation + 1;
        if let Some(entry) = self.entries.get_mut(&sig) {
            entry.escalation = escalation;
        }
        let untried = alternatives(tool, &self.tried);
        let line = format!(
            "loop: {label} returned the same observation {count} times in session {session} (step {seq}); tried so far: {tried}",
            session = self.session,
            tried = self.tried.join("; "),
        );
        let mut message = format!(
            "[loop] The same call has now returned the SAME observation {count} times in this session: {label}. Repeating it adds no new information — this road has been tried {count} times. Change strategy before spending more context on it.\n\
             Already tried: {tried}.\n\
             Not tried yet: {untried}.\n\
             If this exact repeat is a deliberate re-check after a change, say so in one line and continue; otherwise take one of the untried approaches now.",
            tried = self.tried.join("; "),
            untried = untried.join("; "),
        );
        if self.io_failed.get() {
            // v3.0.6 (issue-22): say it in the notice. The model (and the user)
            // must not believe this count is durable when it is not.
            message.push_str(
                "\n[loop] note: this session's state file is unwritable, so this count lives only in memory and will restart from zero after a restart or a new window. The repeat above is real; the number is not durable.",
            );
        }

        self.append(&StateLine {
            kind: "loop".into(),
            seq,
            sig,
            tool: tool.to_string(),
            label: label.clone(),
            count,
            escalation: Some(escalation),
            line: Some(line.clone()),
        });

        Some(LoopNotice {
            tool: tool.to_string(),
            repeats: count,
            label,
            tried: self.tried.clone(),
            untried,
            escalation,
            line,
            message,
            resets_stall: escalation <= 2,
        })
    }

    // ── state file ─────────────────────────────────────────────────────────

    fn replay(&mut self) {
        let Some(path) = &self.path else { return };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            // A file that does not exist yet is the normal first run.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                self.io_failed.set(true);
                warn_io_once("read", path, &e);
                return;
            }
        };
        for raw in text.lines() {
            let Ok(line) = serde_json::from_str::<StateLine>(raw) else { continue };
            self.seq = self.seq.max(line.seq);
            if line.kind == "seen" {
                let entry = self.entries.entry(line.sig.clone()).or_insert(Entry {
                    tool: line.tool.clone(),
                    label: line.label.clone(),
                    count: 0,
                    last_seq: line.seq,
                    escalation: 0,
                });
                entry.count = line.count;
                entry.last_seq = line.seq;
                entry.escalation = line.escalation.unwrap_or(entry.escalation);
            }
            // v3.0.8: the escalation count is only written on the `loop` line
            // (`seen` lines carry escalation: None), and replay read only `seen`
            // lines — so `entry.escalation` was always 0 after a reload. The next
            // notice then restarted at 1, `resets_stall` (true while escalation
            // <= 2) reset the no-progress guard again, and the third-notice
            // convergence never survived a reload. Take it from the line that
            // records it; the highest value wins.
            if line.kind == "loop" {
                if let (Some(esc), Some(entry)) =
                    (line.escalation, self.entries.get_mut(&line.sig))
                {
                    if esc > entry.escalation {
                        entry.escalation = esc;
                    }
                }
            }
            if !self.tried.contains(&line.label) {
                self.tried.push(line.label);
                if self.tried.len() > TRIED_KEEP {
                    self.tried.remove(0);
                }
            }
        }
        self.prune(self.seq);
    }

    fn prune(&mut self, now: usize) {
        // Kept while fewer than LOOP_WINDOW observations have passed since its
        // last sighting; the window itself is stale.
        self.entries
            .retain(|_, e| now.saturating_sub(e.last_seq) < LOOP_WINDOW);
        if self.entries.len() > MAX_ENTRIES {
            let mut by_seq: Vec<(String, usize)> =
                self.entries.iter().map(|(k, e)| (k.clone(), e.last_seq)).collect();
            by_seq.sort_by_key(|(_, s)| *s);
            for (k, _) in by_seq.into_iter().take(self.entries.len() - MAX_ENTRIES) {
                self.entries.remove(&k);
            }
        }
    }

    fn append(&self, line: &StateLine) {
        let Some(path) = &self.path else { return };
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                self.io_failed.set(true);
                warn_io_once("create", parent, &e);
                return;
            }
        }
        let Ok(json) = serde_json::to_string(line) else { return };
        // P2-50: hold the cross-process state lock around the append too. A
        // compaction in another window reads the file, then renames its snapshot
        // over it; an append that landed in the old inode between those two
        // steps was silently dropped by the rename. When the lock cannot be
        // taken in time we still append (O_APPEND never corrupts a line); only
        // compaction skips on lock timeout.
        let _lock = acquire_state_lock(path);
        match std::fs::OpenOptions::new().create(true).append(true).open(path) {
            Ok(mut f) => {
                // v3.0.6 (issue-22): a failed write used to `return` with no
                // trace. The count then lived only in memory and the next turn
                // started from zero while the turn itself still warned.
                if let Err(e) = writeln!(f, "{json}").and_then(|_| f.flush()) {
                    self.io_failed.set(true);
                    warn_io_once("write", path, &e);
                }
            }
            Err(e) => {
                self.io_failed.set(true);
                warn_io_once("open", path, &e);
                return;
            }
        }
        drop(_lock);
        if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_STATE_BYTES {
            self.compact();
        }
    }

    /// Fold the file down to one line per live signature. Atomic: a reader never
    /// sees a half-written ledger.
    fn compact(&self) {
        let Some(path) = &self.path else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // P2-50: the merge-read below is only correct if no other writer can
        // append or compact between the read and the rename. The old code had
        // no lock at all and a FIXED temp name (`*.jsonl.tmp`), so two
        // compacting writers shared one temp file and the later rename could
        // replace the file with a snapshot taken before the other's appends —
        // losing loop records. Serialise through a lock file; if it cannot be
        // acquired, skipping compaction is the safe choice (the file stays
        // large, nothing is lost).
        let Some(_lock) = acquire_state_lock(path) else { return };
        // v3.0.6 (issue-24): merge what OTHER writers appended since this
        // process last read, then fold. Writing this process's snapshot alone
        // erased every line another writer had added during its whole run — the
        // compactor is the only place the file shrinks, so it is the one place
        // that must not trust a stale view.
        let mut merged: HashMap<String, Entry> = self.entries.clone();
        if let Ok(text) = std::fs::read_to_string(path) {
            for raw in text.lines() {
                let Ok(line) = serde_json::from_str::<StateLine>(raw) else { continue };
                if line.kind != "seen" {
                    continue;
                }
                let entry = merged.entry(line.sig).or_insert(Entry {
                    tool: line.tool.clone(),
                    label: line.label.clone(),
                    count: 0,
                    last_seq: line.seq,
                    escalation: 0,
                });
                entry.count = entry.count.max(line.count);
                if line.seq >= entry.last_seq {
                    entry.last_seq = line.seq;
                    entry.escalation = line.escalation.unwrap_or(entry.escalation);
                }
            }
        }
        let mut out = String::new();
        let mut entries: Vec<(&String, &Entry)> = merged.iter().collect();
        entries.sort_by_key(|(_, e)| e.last_seq);
        for (sig, e) in entries {
            let line = StateLine {
                kind: "seen".into(),
                seq: e.last_seq,
                sig: sig.clone(),
                tool: e.tool.clone(),
                label: e.label.clone(),
                count: e.count,
                escalation: Some(e.escalation),
                line: None,
            };
            if let Ok(json) = serde_json::to_string(&line) {
                out.push_str(&json);
                out.push('\n');
            }
        }
        // Private temp file in the same directory (rename stays atomic), removed
        // on every failure path so a crashed rename leaves no shared ".tmp".
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "state.jsonl".to_string());
        let tmp = path.with_file_name(format!(
            ".{file_name}.{}.{}.{}.tmp",
            std::process::id(),
            nanos,
            TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        if std::fs::write(&tmp, out).is_ok() {
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Path of the sidecar lock file guarding one loop-state file:
/// `<state file>.lock` (e.g. `loop-s1.jsonl.lock`).
fn state_lock_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Held while reading/appending/compacting one state file; removed on drop.
struct StateLock {
    path: PathBuf,
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Take the cross-process state lock, waiting up to two seconds. A lock file
/// older than ten seconds is treated as left behind by a crashed writer and
/// removed. Returns None on timeout or when the lock cannot be created.
fn acquire_state_lock(path: &Path) -> Option<StateLock> {
    let lock_path = state_lock_path(path);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(_) => return Some(StateLock { path: lock_path }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = std::fs::metadata(&lock_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|d| d > std::time::Duration::from_secs(10))
                    .unwrap_or(false);
                if stale {
                    let _ = std::fs::remove_file(&lock_path);
                    continue;
                }
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            Err(_) => return None,
        }
    }
}

/// Warn about a state-file IO failure once per process.
///
/// Once, not every call: a read-only data root would otherwise put a line in the
/// log for every tool call of every turn, which is how a real warning gets
/// ignored.
fn warn_io_once(op: &str, path: &Path, err: &std::io::Error) {
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    tracing::warn!(
        op = op,
        path = %path.display(),
        error = %err,
        "the loop-guard state file is UNWRITABLE: repeat counts will not survive this turn, and the turn will say so"
    );
}

/// Canonicalize a tool call the way DeLoop's kappa does (Appendix D): object key
/// order and whitespace are normalised, string payloads are left untouched so a
/// different patch body can never collapse into the same signature.
pub fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let body: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_json(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(items) => {
            let body: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", body.join(","))
        }
        other => other.to_string(),
    }
}

/// FNV-1a 64. Stable across builds and platforms, so a persisted digest still
/// matches after a restart (unlike std's DefaultHasher).
pub fn digest(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The argument that identifies the target of a call, for a readable label.
fn label_for(tool: &str, args: &Value) -> String {
    const KEYS: [&str; 8] = ["path", "query", "command", "pattern", "symbol", "url", "name", "expression"];
    let mut target = String::new();
    if let Value::Object(map) = args {
        for key in KEYS {
            if let Some(Value::String(s)) = map.get(key) {
                target = s.clone();
                break;
            }
        }
    }
    if target.is_empty() {
        let head: String = canonical_json(args).chars().take(60).collect();
        return format!("{tool} {head}");
    }
    let one: String = target.lines().next().unwrap_or("").trim().chars().collect();
    // Keep BOTH ends: a long absolute path must still show the file name, or the
    // notice names a directory prefix and the model cannot tell what repeated.
    let one = if one.chars().count() > 60 {
        let head: String = one.chars().take(28).collect();
        let tail: String = one.chars().rev().take(28).collect::<Vec<_>>().into_iter().rev().collect();
        format!("{head}…{tail}")
    } else {
        one
    };
    format!("{tool} {one}")
}

/// Concrete alternatives to the repeated road. Deliberately small and literal:
/// this is advice the model can act on with the tools it already has.
fn alternatives(tool: &str, tried: &[String]) -> Vec<String> {
    let all: &[&str] = match tool {
        "read_file" | "show_image" => &[
            "grep_files to locate the definition instead of re-reading the file",
            "run_shell to reproduce the behaviour instead of re-reading it",
            "answer from what is already in the transcript",
        ],
        "grep_files" | "file_search" | "web_search" => &[
            "read_file the best hit instead of searching again",
            "directory_tree to widen the view",
            "answer from what is already in the transcript",
        ],
        "run_shell" | "cargo_exec" | "python_exec" => &[
            "read_file the failing source",
            "edit_file to change the cause, then run once",
            "ask_user for the fact the command cannot produce",
        ],
        "edit_file" | "apply_patch" | "write_file" => &[
            "read_file the current content before writing again",
            "apply_patch for a narrower change",
            "ask_user what the intended content is",
        ],
        _ => &[
            "a different tool that observes the same thing",
            "a different target",
            "ask_user for the missing fact",
        ],
    };
    all.iter()
        .filter(|s| !tried.iter().any(|t| t.contains(**s)))
        .map(|s| (*s).to_string())
        .collect()
}

/// A session id is a filename here; keep it readable and portable.
fn safe_name(key: &str) -> String {
    let mut out: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect();
    if out.is_empty() {
        out.push_str("default");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("close_loop_unit_{}_{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn canonical_json_ignores_key_order_but_not_values() {
        let a = json!({ "path": "a.rs", "start_line": 1 });
        let b = json!({ "start_line": 1, "path": "a.rs" });
        assert_eq!(canonical_json(&a), canonical_json(&b));
        let c = json!({ "path": "a.rs", "start_line": 2 });
        assert_ne!(canonical_json(&a), canonical_json(&c));
    }

    #[test]
    fn four_identical_observations_fire_and_the_notice_carries_the_count() {
        let d = dir("four");
        let mut g = LoopGuard::at_path("s", d.join("s.jsonl"));
        let args = json!({ "path": "a.rs" });
        for _ in 0..3 {
            assert!(g.observe("read_file", &args, "same bytes").is_none());
        }
        let n = g.observe("read_file", &args, "same bytes").expect("4th must fire");
        assert_eq!(n.repeats, 4);
        assert_eq!(n.escalation, 1);
        assert!(n.message.contains("4 times"));
        assert!(n.message.contains("Already tried"));
        assert!(n.untried.iter().any(|u| u.contains("grep_files")));
        assert!(n.resets_stall);
    }

    #[test]
    fn a_different_observation_is_productive() {
        let d = dir("productive");
        let mut g = LoopGuard::at_path("s", d.join("s.jsonl"));
        let args = json!({ "path": "a.rs" });
        for body in ["v1", "v2", "v3", "v4", "v5"] {
            assert!(g.observe("read_file", &args, body).is_none(), "a changed file is not a loop");
        }
    }

    #[test]
    fn a_second_notice_escalates_and_stops_resetting_the_guard() {
        let d = dir("escalate");
        let mut g = LoopGuard::at_path("s", d.join("s.jsonl"));
        let args = json!({ "path": "a.rs" });
        for _ in 0..4 {
            g.observe("read_file", &args, "x");
        }
        assert!(g.observe("read_file", &args, "x").is_none(), "5th is not a notice point");
        let n = g.observe("read_file", &args, "x").expect("6th must fire");
        assert_eq!(n.repeats, 6);
        assert_eq!(n.escalation, 2);
        assert!(n.resets_stall);
        g.observe("read_file", &args, "x");
        let n = g.observe("read_file", &args, "x").expect("8th must fire");
        assert_eq!(n.escalation, 3);
        assert!(!n.resets_stall, "the third notice must let the convergence guard settle");
    }

    #[test]
    fn a_stale_signature_does_not_accumulate_across_a_long_task() {
        let d = dir("window");
        let mut g = LoopGuard::at_path("s", d.join("s.jsonl"));
        let args = json!({ "path": "a.rs" });
        for _ in 0..3 {
            g.observe("read_file", &args, "same");
        }
        for i in 0..LOOP_WINDOW {
            g.observe("read_file", &json!({ "path": format!("f{i}.rs") }), "other");
        }
        assert!(
            g.observe("read_file", &args, "same").is_none(),
            "a repeat separated by a whole window is a fresh read, not a loop"
        );
    }

    #[test]
    fn the_state_file_has_a_readable_loop_line() {
        let d = dir("state");
        let path = d.join("s.jsonl");
        let mut g = LoopGuard::at_path("s", path.clone());
        let args = json!({ "path": "a.rs" });
        for _ in 0..4 {
            g.observe("read_file", &args, "same");
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.lines().any(|l| l.contains("\"kind\":\"loop\"")));
        assert!(text.contains("returned the same observation 4 times"));
        assert!(text.contains("tried so far"));
    }

    #[test]
    fn the_count_survives_a_reload_and_a_compacted_history() {
        let d = dir("reload");
        let path = d.join("s.jsonl");
        let args = json!({ "path": "a.rs" });
        {
            let mut g = LoopGuard::at_path("s", path.clone());
            for _ in 0..3 {
                g.observe("read_file", &args, "same");
            }
        }
        // A fresh window (compaction rebuilt the transcript, the process may even
        // have restarted): the count must continue from the ledger, not from 0.
        let mut g = LoopGuard::at_path("s", path);
        let n = g.observe("read_file", &args, "same").expect("the 4th across the boundary must fire");
        assert_eq!(n.repeats, 4);
    }

    /// v3.0.8: the ESCALATION count is part of the state too. `seen` lines
    /// carry no escalation and `replay` read only `seen` lines, so every new
    /// guard (each turn, each new window) restarted the escalation at 1 — and
    /// `resets_stall` (true while escalation <= 2) kept resetting the
    /// no-progress guard, so the third-notice convergence never happened.
    #[test]
    fn the_escalation_survives_a_reload() {
        let d = dir("escalation-reload");
        let path = d.join("s.jsonl");
        let args = json!({ "path": "a.rs" });
        {
            let mut g = LoopGuard::at_path("s", path.clone());
            for _ in 0..4 {
                g.observe("read_file", &args, "same");
            }
            g.observe("read_file", &args, "same");
            let n = g.observe("read_file", &args, "same").expect("6th fires");
            assert_eq!(n.escalation, 2);
            g.observe("read_file", &args, "same");
            let n = g.observe("read_file", &args, "same").expect("8th fires");
            assert_eq!(n.escalation, 3);
            assert!(!n.resets_stall, "the third notice must let the convergence guard settle");
        }
        let mut g = LoopGuard::at_path("s", path);
        assert!(g.observe("read_file", &args, "same").is_none(), "9th is not a notice point");
        let n = g.observe("read_file", &args, "same").expect("10th fires across the reload");
        assert_eq!(n.repeats, 10, "the count continued");
        assert_eq!(
            n.escalation, 4,
            "the escalation restarted at 1 after the reload instead of continuing at 4"
        );
        assert!(
            !n.resets_stall,
            "a reloaded guard must not treat the 4th notice as a first notice"
        );
    }
}


/// v3.0.6 — issue-22 / issue-24: the state file must not fail silently, and the
/// compactor must not erase another writer's run.
#[cfg(test)]
mod io_visibility_tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("close-loop-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// A parent that is a FILE makes every write fail on every platform — no
    /// chmod, so the test means the same thing on Windows.
    #[test]
    fn an_unwritable_state_file_is_reported_not_swallowed() {
        let d = dir("blocked");
        let blocker = d.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let path = blocker.join("state.jsonl");
        let mut g = LoopGuard::at_path("s", path.clone());
        let mut notice = None;
        for _ in 0..LOOP_TRIGGER_REPEATS {
            notice = g.observe("grep_files", &serde_json::json!({ "pattern": "x" }), "same");
        }
        let notice = notice.expect("the in-turn notice still fires");
        assert!(
            g.state_is_memory_only(),
            "a write failure was swallowed: the guard still believes it is persisted"
        );
        assert!(
            notice.message.contains("unwritable"),
            "the notice must say the count is not durable: {}",
            notice.message
        );
        // And this is WHY it must say so: a fresh guard sees nothing.
        let fresh = LoopGuard::at_path("s", path);
        assert!(fresh.tried().is_empty(), "nothing was actually persisted");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn compaction_does_not_erase_another_writers_lines() {
        let d = dir("merge");
        let path = d.join("state.jsonl");
        // B is created FIRST, so its in-memory view never contains what A writes
        // afterwards — exactly a second process that has been running since
        // before A started.
        let mut b = LoopGuard::at_path("s", path.clone());
        let mut a = LoopGuard::at_path("s", path.clone());
        a.observe(
            "grep_files",
            &serde_json::json!({ "pattern": "needle_a" }),
            "same observation",
        );
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("needle_a"), "A must have reached the file");

        // B now appends a record big enough to force a compaction of the file.
        b.observe(
            "run_shell",
            &serde_json::json!({ "command": "x".repeat(300_000) }),
            "big",
        );
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(!after.is_empty(), "compaction emptied the file");
        assert!(
            after.contains("needle_a"),
            "compaction erased another writer's line ({} chars left)",
            after.len()
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-50: compaction had no lock and a fixed *.jsonl.tmp name. Two writers
    /// could interleave read-merge-rename and drop the other's records. With
    /// the lock, a compaction started while another writer holds the state
    /// lock must not rewrite the file until the lock is released.
    #[test]
    fn p2_50_compaction_waits_for_the_state_lock() {
        let d = std::env::temp_dir().join(format!(
            "close-loop-p250-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("loop-s.jsonl");
        let big = format!("{}\n", "x".repeat(MAX_STATE_BYTES as usize + 2048));
        std::fs::write(&path, &big).unwrap();
        // Another writer holds the state lock.
        let lock = d.join("loop-s.jsonl.lock");
        std::fs::write(&lock, b"held").unwrap();
        let p = path.clone();
        let handle = std::thread::spawn(move || {
            let guard = LoopGuard::at_path("s", p);
            guard.compact();
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let size_while_locked = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&lock);
        handle.join().expect("compact thread");
        let size_after = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_dir_all(&d);
        assert!(
            size_while_locked > MAX_STATE_BYTES,
            "compaction rewrote the file while another writer held the state lock (size {size_while_locked})"
        );
        assert!(
            size_after <= MAX_STATE_BYTES,
            "compaction did not run after the lock was released (size {size_after})"
        );
    }
}
