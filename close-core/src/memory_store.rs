//! Project long-term memory — the durable store behind "remember this across
//! sessions".
//!
//! A conversation ends; the facts it learned should not. This module keeps a
//! small, human-readable set of memory entries (one bullet each) that a caller
//! can add to during a session and render back into the prompt of the next one.
//! It mirrors the *purpose* of the reference TUI's `memories` crate — scoped, tagged notes
//! with a prompt-sized digest — while staying a plain JSON file so the user can
//! read, diff and edit it.
//!
//! # Layout
//!
//! ``text
//! <dir>/index.json        the whole store: {"version":1,"entries":[...]}
//! <dir>/index.lock        advisory cross-process lock (may be absent)
//! <dir>/index.corrupt-*   backup of an index that could not be parsed
//! ```
//!
//! # Durability and atomicity
//!
//! Every save serialises the whole index, writes it to a **temporary file in the
//! same directory**, `sync_all`s it, and then `rename`s it over `index.json`.
//! `rename` is atomic on POSIX and on NTFS, so a reader (or a crash) observes
//! either the complete old file or the complete new one — never a half-written
//! index. The temporary file is removed if anything fails, so the previous index
//! survives an out-of-space / permission / injected failure untouched.
//!
//! The directory entry itself is not `fsync`ed: a power cut immediately after a
//! save can lose the *last* write, but it can never leave a torn file.
//!
//! # Concurrency
//!
//! Two layers:
//!
//! 1. an in-process `Mutex`, so threads sharing one `MemoryStore` serialise;
//! 2. a best-effort advisory `flock` on `index.lock`, so two *processes* do not
//!    overwrite each other's read-modify-write (each write re-reads the file
//!    under the lock before applying its change).
//!
//! Layer 2 is optional and degrades silently. `flock` is unavailable on some
//! network filesystems, and this module does not implement cross-process locking
//! on Windows at all. When the lock cannot be taken — after roughly 100 ms of
//! contention, or on an unsupported platform — the operation proceeds with only
//! the in-process mutex. The consequences are bounded and documented: readers
//! still never see a torn index (the rename guarantees that), but two writers
//! racing in that window are last-writer-wins, so one of the two additions can
//! be lost. Single-process callers (the normal case) never hit that window.
//!
//! # Encoding
//!
//! Files are UTF-8 JSON. A damaged file is copied aside as
//! `index.corrupt-<ms>.json` before anything is written back, and a failure to
//! make the backup is reported as an error instead of silently discarding user
//! data. The backup is made *before* the replacement is written.
//!
//! A file that is not JSON at all rebuilds as an empty index. A file whose
//! ENTRIES are individually broken (v3.0.6, P1) keeps every entry that still
//! parses: one bad record used to erase the whole store on the next save.
//!
//! # Capacity
//!
//! Each scope (global, one project, one session) is capped at
//! [`DEFAULT_LIMIT_PER_SCOPE`] entries. See [`MemoryStore::add`] for the
//! eviction rule.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// Entries kept per scope before the least valuable ones are evicted.
pub const DEFAULT_LIMIT_PER_SCOPE: usize = 200;

/// Version stamped into `index.json`.
///
/// Loads accept any version so a newer writer's file stays readable; only the
/// [`MemoryEntry`] fields this build knows are used.
const INDEX_VERSION: u32 = 1;

/// Name of the index file inside the store directory.
const INDEX_FILE: &str = "index.json";

/// Name of the (persistent, empty) advisory lock file.
const LOCK_FILE: &str = "index.lock";

/// Prefix of the backup written when the index cannot be parsed.
const CORRUPT_PREFIX: &str = "index.corrupt-";

/// Distinguishes concurrent temporary files inside one process.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Everything [`MemoryStore`] can fail with.
#[derive(Debug)]
pub enum MemoryError {
    /// The directory or the index file could not be read, written or renamed.
    Io(std::io::Error),
    /// An index could not be encoded, or (after a failed recovery backup) decoded.
    Json(serde_json::Error),
    /// The caller supplied an entry the store cannot accept, e.g. an empty id.
    Invalid(String),
}

impl std::fmt::Display for MemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MemoryError::Io(e) => write!(f, "memory store I/O error: {e}"),
            MemoryError::Json(e) => write!(f, "memory store index is not valid JSON: {e}"),
            MemoryError::Invalid(message) => write!(f, "invalid memory entry: {message}"),
        }
    }
}

impl std::error::Error for MemoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MemoryError::Io(e) => Some(e),
            MemoryError::Json(e) => Some(e),
            MemoryError::Invalid(_) => None,
        }
    }
}

impl From<std::io::Error> for MemoryError {
    fn from(e: std::io::Error) -> Self {
        MemoryError::Io(e)
    }
}

impl From<serde_json::Error> for MemoryError {
    fn from(e: serde_json::Error) -> Self {
        MemoryError::Json(e)
    }
}

/// Convenience alias for the store's fallible operations.
pub type MemoryResult<T> = std::result::Result<T, MemoryError>;

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/// Where a memory belongs.
///
/// Scopes are compared by their [`MemoryScope::key`] string, so a project
/// memory is visible from every session that opens the same root, and a session
/// memory dies with its session id rather than leaking into other conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryScope {
    /// Applies to every project on this machine (user preferences, environment).
    Global,
    /// Applies to one checkout. `root` is compared verbatim apart from trailing
    /// path separators; canonicalise before calling if two spellings of the same
    /// path must merge.
    Project {
        /// Path of the project root, as the caller spells it.
        root: String,
    },
    /// Applies to one conversation only.
    Session {
        /// Session/conversation id.
        id: String,
    },
}

impl Default for MemoryScope {
    fn default() -> Self {
        MemoryScope::Global
    }
}

impl MemoryScope {
    /// Canonical single-line key used for comparison, grouping and rendering.
    ///
    /// `global`, `project:<root>` or `session:<id>`. Trailing separators are
    /// dropped from a project root so `/src/app` and `/src/app/` are one scope.
    pub fn key(&self) -> String {
        match self {
            MemoryScope::Global => "global".to_string(),
            MemoryScope::Project { root } => format!("project:{}", normalize_root(root)),
            MemoryScope::Session { id } => format!("session:{}", id.trim()),
        }
    }
}

/// Strip trailing separators; a bare root ("/") stays itself.
fn normalize_root(root: &str) -> String {
    let trimmed = root.trim_end_matches(|c| c == '/' || c == '\\');
    if trimmed.is_empty() {
        if root.trim().starts_with('/') {
            "/".to_string()
        } else {
            String::new()
        }
    } else {
        trimmed.to_string()
    }
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

/// One remembered fact.
///
/// `id` is the identity: adding an entry whose id already exists updates it in
/// place (see [`MemoryStore::add`]). `hits` counts how often the entry was
/// useful ([`MemoryStore::touch`]) and drives both ranking and eviction, so it
/// is owned by the store, not by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// Stable identity, e.g. `"build-uses-nextest"`. Must not be blank.
    #[serde(default)]
    pub id: String,
    /// Which conversation/project may see this entry.
    #[serde(default)]
    pub scope: MemoryScope,
    /// The fact itself, free-form UTF-8 text. Line breaks are flattened when the
    /// entry is rendered into a prompt.
    #[serde(default)]
    pub text: String,
    /// Lower-case-ish labels used by [`MemoryStore::search`]; matching is
    /// case-insensitive and substring-based.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Creation time, epoch milliseconds. `0` means "stamp with now" on add.
    #[serde(default)]
    pub created_ms: u64,
    /// Last write/touch time, epoch milliseconds. `0` means "stamp with now".
    #[serde(default)]
    pub updated_ms: u64,
    /// How many times [`MemoryStore::touch`] has fired for this entry.
    #[serde(default)]
    pub hits: u64,
}

impl MemoryEntry {
    /// Build an entry with no tags and store-stamped timestamps.
    pub fn new(id: impl Into<String>, scope: MemoryScope, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            scope,
            text: text.into(),
            tags: Vec::new(),
            created_ms: 0,
            updated_ms: 0,
            hits: 0,
        }
    }

    /// Builder: attach tags (consumes and returns `self`).
    pub fn with_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    /// Builder: force a specific `updated_ms` (useful for ordered fixtures).
    pub fn with_updated_ms(mut self, ms: u64) -> Self {
        self.updated_ms = ms;
        self
    }
}

/// What [`MemoryStore::add`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddReport {
    /// An entry with the same id already existed and was overwritten in place.
    pub replaced: bool,
    /// Ids dropped by the per-scope capacity rule, in eviction order.
    pub evicted: Vec<String>,
}

impl AddReport {
    /// How many entries the capacity rule evicted for this add.
    pub fn evicted_count(&self) -> usize {
        self.evicted.len()
    }
}

// ---------------------------------------------------------------------------
// On-disk shape
// ---------------------------------------------------------------------------

/// The whole file.
#[derive(Debug, Serialize, Deserialize)]
struct Index {
    #[serde(default = "index_version")]
    version: u32,
    #[serde(default)]
    entries: Vec<MemoryEntry>,
}

fn index_version() -> u32 {
    INDEX_VERSION
}

fn empty_index_bytes() -> MemoryResult<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(&Index {
        version: INDEX_VERSION,
        entries: Vec::new(),
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Read the index, recovering from a damaged file.
///
/// `NotFound` is a normal empty store. Any other read error is propagated —
/// treating "permission denied" as "empty" would let the next save destroy the
/// file. A parse failure (bad JSON, bad UTF-8, truncated file) is copied to
/// `index.corrupt-<ms>.json` and then replaced by an empty index; if the backup
/// itself fails the error is returned and nothing is overwritten.
fn load_index(dir: &Path) -> MemoryResult<Vec<MemoryEntry>> {
    let path = dir.join(INDEX_FILE);
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(MemoryError::Io(e)),
    };

    match serde_json::from_slice::<Index>(&raw) {
        Ok(index) => Ok(dedup(index.entries)),
        Err(_) => {
            // v3.0.6 (P1): ONE unreadable entry used to take the whole store
            // with it. The file was copied aside and an EMPTY index written
            // back, so a single malformed record (an older build's field, a hand
            // edit, a half-written line) silently deleted every other memory on
            // the next save -- and the backup sat there unread.
            //
            // Now the entries that still parse are salvaged, the original bytes
            // are still kept as the backup, and only the survivors are written
            // back. A file that is not JSON at all yields no survivors, which is
            // exactly the old behaviour.
            let (entries, skipped) = salvage_entries(&raw);
            backup_corrupt(dir, &raw)?;
            if skipped > 0 {
                tracing::warn!(
                    kept = entries.len(),
                    skipped,
                    "memory index: entries that could not be parsed were skipped, the rest were kept"
                );
            }
            let bytes = if entries.is_empty() {
                empty_index_bytes()?
            } else {
                let mut bytes = serde_json::to_vec_pretty(&Index {
                    version: INDEX_VERSION,
                    entries: entries.clone(),
                })?;
                bytes.push(b'\n');
                bytes
            };
            // A failure here is not fatal: the in-memory store still works and
            // the next successful save rewrites the file.
            let _ = write_atomic(&path, &bytes);
            Ok(dedup(entries))
        }
    }
}

/// Read every entry that still parses out of a damaged index.
///
/// Returns the survivors and how many records were dropped. A file that is not
/// JSON at all, or has no `entries` array, yields no survivors -- the caller
/// then rebuilds an empty index exactly as before.
fn salvage_entries(raw: &[u8]) -> (Vec<MemoryEntry>, usize) {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return (Vec::new(), 0);
    };
    let Some(items) = value.get("entries").and_then(|v| v.as_array()) else {
        return (Vec::new(), 0);
    };
    let mut kept = Vec::with_capacity(items.len());
    let mut skipped = 0usize;
    for item in items {
        match serde_json::from_value::<MemoryEntry>(item.clone()) {
            Ok(entry) => kept.push(entry),
            Err(_) => skipped += 1,
        }
    }
    (kept, skipped)
}

/// Copy a damaged index aside. Returns the backup path's error if it fails,
/// because losing the original would be unrecoverable.
fn backup_corrupt(dir: &Path, raw: &[u8]) -> MemoryResult<PathBuf> {
    let stamp = now_ms();
    for attempt in 0..1_000u32 {
        let path = dir.join(format!("{CORRUPT_PREFIX}{stamp}-{attempt}.json"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(raw)?;
                file.sync_all()?;
                return Ok(path);
            }
            // Another backup grabbed this name; try the next one.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(MemoryError::Io(e)),
        }
    }
    Err(MemoryError::Invalid(
        "no free name for the corrupt-index backup".into(),
    ))
}

/// Collapse duplicate ids (keep the newest write) and drop unusable records.
fn dedup(mut entries: Vec<MemoryEntry>) -> Vec<MemoryEntry> {
    entries.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| !e.id.trim().is_empty() && seen.insert(e.id.clone()));
    entries
}

/// Write the index atomically: temp file in the same dir, fsync, rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, |file| file.write_all(bytes))
}

/// [`write_atomic`] with a caller-supplied writer.
///
/// The writer receives the temporary file; if it returns an error (including
/// after writing a partial prefix) the temporary file is deleted and `path` is
/// left exactly as it was. Split out so tests can prove the partial-write case
/// without a read-only filesystem.
fn write_atomic_with<F>(path: &Path, fill: F) -> std::io::Result<()>
where
    F: FnOnce(&mut File) -> std::io::Result<()>,
{
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(INDEX_FILE);
    let tmp = dir.join(format!(
        "{stem}.tmp.{}.{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        fill(&mut file)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn persist(dir: &Path, entries: &[MemoryEntry]) -> MemoryResult<()> {
    let mut bytes = serde_json::to_vec_pretty(&Index {
        version: INDEX_VERSION,
        entries: entries.to_vec(),
    })?;
    bytes.push(b'\n');
    write_atomic(&dir.join(INDEX_FILE), &bytes)?;
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Cross-process lock (best effort)
// ---------------------------------------------------------------------------

/// Best-effort advisory lock on `<dir>/index.lock`.
///
/// The lock lives on its own file, not on `index.json`: the index inode is
/// replaced by every rename, so a lock taken on it would guard a stale file.
/// A `None` file means "no cross-process protection" (unsupported platform,
/// filesystem without `flock`, or too much contention) — see the module doc.
struct DirLock {
    file: Option<File>,
}

impl DirLock {
    fn acquire(dir: &Path) -> Self {
        let path = dir.join(LOCK_FILE);
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path);
        match opened {
            Ok(file) => {
                if os_lock::try_lock_exclusive(&file) {
                    Self { file: Some(file) }
                } else {
                    Self { file: None }
                }
            }
            Err(_) => Self { file: None },
        }
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            os_lock::unlock(&file);
        }
    }
}

#[cfg(unix)]
mod os_lock {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;
    use std::time::Duration;

    // `flock(2)` declared here rather than pulling in the `libc` crate; the
    // constants are identical across macOS and Linux.
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    const LOCK_UN: i32 = 8;

    /// ~100 ms of contention before we give up and run unprotected.
    const RETRIES: u32 = 50;
    const RETRY_SLEEP_MS: u64 = 2;

    pub(super) fn try_lock_exclusive(file: &File) -> bool {
        let fd = file.as_raw_fd();
        for _ in 0..RETRIES {
            // SAFETY: `fd` is a live file descriptor owned by `file`.
            if unsafe { flock(fd, LOCK_EX | LOCK_NB) } == 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(RETRY_SLEEP_MS));
        }
        false
    }

    pub(super) fn unlock(file: &File) {
        let fd = file.as_raw_fd();
        // SAFETY: as above; closing the descriptor would also release the lock.
        unsafe {
            flock(fd, LOCK_UN);
        }
    }
}

#[cfg(not(unix))]
mod os_lock {
    use std::fs::File;

    /// No cross-process locking on this platform; callers fall back to the
    /// in-process mutex plus atomic rename (see the module doc).
    pub(super) fn try_lock_exclusive(_file: &File) -> bool {
        false
    }

    pub(super) fn unlock(_file: &File) {}
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// A handle on one store directory.
///
/// Cheap to keep for a whole session: the index is held in memory and re-read
/// only when a write happens or when [`MemoryStore::reload`] is called.
pub struct MemoryStore {
    dir: PathBuf,
    limit: usize,
    state: Mutex<Vec<MemoryEntry>>,
}

impl MemoryStore {
    /// Open (or create) the store in `dir`.
    ///
    /// The directory is created if missing. A missing `index.json` is an empty
    /// store. An index that is not valid UTF-8 JSON is backed up to
    /// `index.corrupt-<ms>.json` and replaced with an empty one, so a damaged
    /// file costs the memories it held but never wedges the agent — and the
    /// damaged bytes are still on disk for a human to recover by hand.
    pub fn open(dir: impl AsRef<Path>) -> MemoryResult<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let entries = load_index(&dir)?;
        Ok(Self {
            dir,
            limit: DEFAULT_LIMIT_PER_SCOPE,
            state: Mutex::new(entries),
        })
    }

    /// Set the per-scope capacity (clamped to at least 1) and return `self`.
    ///
    /// [`Self::open`] starts at [`DEFAULT_LIMIT_PER_SCOPE`].
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit.max(1);
        self
    }

    /// The store directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of the JSON index this store reads and writes.
    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    /// Configured per-scope capacity.
    pub fn limit(&self) -> usize {
        self.limit
    }

    fn state(&self) -> MutexGuard<'_, Vec<MemoryEntry>> {
        // A panicking writer cannot leave the vector torn: every mutation either
        // replaces it wholesale or is discarded. Carrying on is safe.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read-modify-write under both lock layers, then persist.
    ///
    /// The file is re-read inside the lock so a concurrent writer's entries are
    /// merged instead of clobbered. If `apply` fails, neither the file nor the
    /// cached state changes.
    fn mutate<T>(&self, apply: impl FnOnce(&mut Vec<MemoryEntry>) -> MemoryResult<T>) -> MemoryResult<T> {
        let mut guard = self.state();
        let _lock = DirLock::acquire(&self.dir);
        let mut entries = load_index(&self.dir)?;
        let outcome = apply(&mut entries)?;
        persist(&self.dir, &entries)?;
        *guard = entries;
        Ok(outcome)
    }

    /// Insert or update one entry, stamping timestamps and enforcing capacity.
    ///
    /// * A blank id is rejected with [`MemoryError::Invalid`].
    /// * `created_ms` / `updated_ms` of `0` are stamped with the current time.
    /// * If the id already exists the entry is replaced in place: the stored
    ///   `created_ms` and `hits` are kept (they describe the memory's history,
    ///   not the new text) and `updated_ms` advances.
    /// * Afterwards the entry's scope is trimmed to the configured limit. The
    ///   victims are the ones with the **lowest `hits`**, ties broken by the
    ///   **oldest `updated_ms`** (least recently used), then by id for
    ///   determinism. The entry just written is never evicted by its own add —
    ///   otherwise a fresh note could vanish before anyone could read it.
    ///
    /// Evicted ids come back in [`AddReport::evicted`].
    pub fn add(&self, entry: MemoryEntry) -> MemoryResult<AddReport> {
        if entry.id.trim().is_empty() {
            return Err(MemoryError::Invalid("memory id must not be blank".into()));
        }
        let limit = self.limit;
        self.mutate(move |entries| {
            let now = now_ms();
            let scope = entry.scope.clone();
            let mut fresh = entry;
            if fresh.created_ms == 0 {
                fresh.created_ms = now;
            }
            if fresh.updated_ms == 0 {
                fresh.updated_ms = now;
            }
            fresh.updated_ms = fresh.updated_ms.max(fresh.created_ms);

            let replaced = match entries.iter().position(|e| e.id == fresh.id) {
                Some(pos) => {
                    fresh.created_ms = entries[pos].created_ms;
                    fresh.hits = entries[pos].hits;
                    fresh.updated_ms = fresh.updated_ms.max(now);
                    entries[pos] = fresh.clone();
                    true
                }
                None => {
                    entries.push(fresh.clone());
                    false
                }
            };

            let evicted = enforce_limit(entries, &scope.key(), limit, &fresh.id);
            Ok(AddReport { replaced, evicted })
        })
    }

    /// Delete one entry by id. `Ok(false)` means it was not there.
    pub fn remove(&self, id: &str) -> MemoryResult<bool> {
        self.mutate(|entries| {
            let before = entries.len();
            entries.retain(|e| e.id != id);
            Ok(entries.len() != before)
        })
    }

    /// Record that an entry was used: `hits + 1` and a new `updated_ms`.
    ///
    /// This is what makes ranking decay: a memory that keeps proving useful
    /// climbs [`Self::search`] and survives eviction; one nobody touches sinks
    /// and is evicted first. `Ok(false)` means the id was unknown.
    pub fn touch(&self, id: &str) -> MemoryResult<bool> {
        self.mutate(|entries| match entries.iter_mut().find(|e| e.id == id) {
            Some(entry) => {
                entry.hits = entry.hits.saturating_add(1);
                entry.updated_ms = now_ms();
                Ok(true)
            }
            None => Ok(false),
        })
    }

    /// All entries of one scope, most useful first (`hits` desc, then
    /// `updated_ms` desc, then id).
    pub fn list(&self, scope: &MemoryScope) -> Vec<MemoryEntry> {
        let key = scope.key();
        let guard = self.state();
        let mut out: Vec<MemoryEntry> = guard
            .iter()
            .filter(|e| e.scope.key() == key)
            .cloned()
            .collect();
        sort_ranked(&mut out);
        out
    }

    /// One entry by id, regardless of scope.
    pub fn get(&self, id: &str) -> Option<MemoryEntry> {
        self.state().iter().find(|e| e.id == id).cloned()
    }

    /// Number of entries in one scope.
    pub fn count(&self, scope: &MemoryScope) -> usize {
        let key = scope.key();
        self.state()
            .iter()
            .filter(|e| e.scope.key() == key)
            .count()
    }

    /// Case-insensitive substring search over text and tags.
    ///
    /// Matching is plain `contains` on lower-cased strings, so it works for
    /// Chinese (no case folding, exact substring) and for ASCII alike. A blank
    /// query matches everything. Results are ranked like [`Self::list`] and
    /// capped at `limit` (`0` yields nothing).
    pub fn search(&self, query: &str, limit: usize) -> Vec<MemoryEntry> {
        let needle = query.trim().to_lowercase();
        let guard = self.state();
        let mut hits: Vec<MemoryEntry> = guard
            .iter()
            .filter(|e| matches_query(e, &needle))
            .cloned()
            .collect();
        sort_ranked(&mut hits);
        hits.truncate(limit);
        hits
    }

    /// Re-read the index from disk, returning the new entry count.
    ///
    /// The store caches, so without this call another process's writes are only
    /// picked up on the next [`Self::add`] / [`Self::remove`] / [`Self::touch`]
    /// (those re-read under the lock). Call it before rendering a prompt if the
    /// store may be shared across processes.
    pub fn reload(&self) -> MemoryResult<usize> {
        let entries = load_index(&self.dir)?;
        let count = entries.len();
        let mut guard = self.state();
        *guard = entries;
        Ok(count)
    }

    /// Render one scope as a small, clearly delimited prompt section.
    ///
    /// Returns `""` when the scope is empty or when `max_chars` is too small to
    /// hold even the boundary markers, so a caller can inject unconditionally:
    ///
    /// ```text
    /// <!-- close-memory begin scope=project:/src/app -->
    /// - [hits=3] CI runs `cargo nextest`, not `cargo test`.
    /// <!-- close-memory end -->
    /// ```
    ///
    /// Each memory is one flattened bullet (line breaks become spaces) so text
    /// cannot close the block or forge a new one. `max_chars` is a budget in
    /// Unicode scalar values, not bytes; markers are always included whole and
    /// the last entry that does not fit is cut **at a character boundary** with
    /// a trailing `…`, never through the middle of a multi-byte character.
    /// Entries are emitted in [`Self::list`] order, so the most useful survive
    /// the cut.
    pub fn render_for_prompt(&self, scope: &MemoryScope, max_chars: usize) -> String {
        let entries = self.list(scope);
        if entries.is_empty() {
            return String::new();
        }
        let header = format!("<!-- close-memory begin scope={} -->\n", scope.key());
        let footer = "<!-- close-memory end -->\n";
        let fixed = header.chars().count() + footer.chars().count();
        if max_chars <= fixed {
            return String::new();
        }

        let mut used = fixed;
        let mut body = String::new();
        for entry in &entries {
            let text = single_line(&entry.text);
            let line = format!("- [hits={}] {}\n", entry.hits, text);
            let cost = line.chars().count();
            if used + cost <= max_chars {
                used += cost;
                body.push_str(&line);
                continue;
            }
            // Room for the bullet prefix, at least one character and the ellipsis.
            let prefix = format!("- [hits={}] ", entry.hits);
            let prefix_len = prefix.chars().count();
            let room = max_chars - used;
            if room >= prefix_len + 2 {
                let take = room - prefix_len - 2;
                let cut: String = text.chars().take(take).collect();
                body.push_str(&prefix);
                body.push_str(&cut);
                body.push_str("…\n");
            }
            break;
        }

        if body.is_empty() {
            return String::new();
        }
        format!("{header}{body}{footer}")
    }
}

fn matches_query(entry: &MemoryEntry, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    entry.text.to_lowercase().contains(needle)
        || entry.tags.iter().any(|t| t.to_lowercase().contains(needle))
}

/// Most useful first: hits, then recency, then id for a stable order.
fn sort_ranked(entries: &mut [MemoryEntry]) {
    entries.sort_by(|a, b| {
        b.hits
            .cmp(&a.hits)
            .then(b.updated_ms.cmp(&a.updated_ms))
            .then(a.id.cmp(&b.id))
    });
}

/// Evict from one scope until it fits, returning evicted ids.
///
/// Victims: lowest `hits` first, then oldest `updated_ms`. `keep` (the id just
/// written by this call) is never a victim.
fn enforce_limit(
    entries: &mut Vec<MemoryEntry>,
    scope_key: &str,
    limit: usize,
    keep: &str,
) -> Vec<String> {
    let mut evicted = Vec::new();
    loop {
        let mut candidates: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.scope.key() == scope_key)
            .map(|(i, _)| i)
            .collect();
        if candidates.len() <= limit {
            break;
        }
        candidates.retain(|&i| entries[i].id != keep);
        if candidates.is_empty() {
            break;
        }
        candidates.sort_by(|&a, &b| {
            entries[a]
                .hits
                .cmp(&entries[b].hits)
                .then(entries[a].updated_ms.cmp(&entries[b].updated_ms))
                .then(entries[a].id.cmp(&entries[b].id))
        });
        let victim = candidates[0];
        evicted.push(entries.remove(victim).id);
    }
    evicted
}

/// Flatten to a single line: a memory is one bullet, and embedded newlines or
/// block markers in user text cannot break the rendered section.
fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl MemoryStore {

/// All entries across every scope, ranked by usefulness.
///
/// This is what cross-session recall reads: a fact remembered in one
/// conversation is visible from every later conversation when queried.
pub fn all_entries(&self) -> Vec<MemoryEntry> {
    let guard = self.state();
    let mut out: Vec<MemoryEntry> = guard.clone();
    sort_ranked(&mut out);
    out
}

/// Every scope key currently holding at least one entry, sorted.
pub fn scope_keys(&self) -> Vec<String> {
    let guard = self.state();
    let mut keys: Vec<String> = guard.iter().map(|e| e.scope.key()).collect();
    keys.sort();
    keys.dedup();
    keys
}

}

/// Whether an entry's scope matches a scope filter.
///
/// `None` / `"all"` matches every scope (cross-session recall); `"global"`
/// matches global entries; `"project"` / `"project:<root>"` matches project
/// memories; `"session"` / `"session:<id>"` matches session memories.
pub fn scope_matches(scope: &MemoryScope, filter: Option<&str>) -> bool {
    let Some(filter) = filter.map(str::trim).filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case("all")) else {
        return true;
    };
    let key = scope.key();
    if filter.eq_ignore_ascii_case("global") {
        return matches!(scope, MemoryScope::Global);
    }
    if filter.eq_ignore_ascii_case("project") {
        return matches!(scope, MemoryScope::Project { .. });
    }
    if filter.eq_ignore_ascii_case("session") {
        return matches!(scope, MemoryScope::Session { .. });
    }
    key == filter
}

impl MemoryStore {

/// Search every scope (or one filtered scope), ranked like `search`.
pub fn search_in(&self, query: &str, scope_filter: Option<&str>, limit: usize) -> Vec<MemoryEntry> {
    let needle = query.trim().to_lowercase();
    let guard = self.state();
    let mut hits: Vec<MemoryEntry> = guard
        .iter()
        .filter(|e| scope_matches(&e.scope, scope_filter) && matches_query(e, &needle))
        .cloned()
        .collect();
    sort_ranked(&mut hits);
    hits.truncate(limit);
    hits
}

/// List one filtered scope group, ranked like `list`.
pub fn list_in(&self, scope_filter: Option<&str>, limit: usize) -> Vec<MemoryEntry> {
    let guard = self.state();
    let mut out: Vec<MemoryEntry> = guard
        .iter()
        .filter(|e| scope_matches(&e.scope, scope_filter))
        .cloned()
        .collect();
    sort_ranked(&mut out);
    out.truncate(limit);
    out
}

}

/// Process-wide shared store for the active data directory.
///
/// Keyed by its resolved directory so tests that redirect
/// `CLOSE_CODE_DATA_DIR` get an isolated store instead of the previous one.
pub fn shared_store() -> MemoryResult<Arc<MemoryStore>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex, OnceLock};
    static CACHE: OnceLock<StdMutex<HashMap<PathBuf, Arc<MemoryStore>>>> = OnceLock::new();
    let dir = crate::paths::memory_dir();
    let cache = CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(&dir) {
        return Ok(Arc::clone(existing));
    }
    let store = Arc::new(MemoryStore::open(&dir)?);
    guard.insert(dir, Arc::clone(&store));
    Ok(store)
}

/// Open the shared store and opt this thread into prompt injection.
///
/// A worker thread calls this once per turn so every agent prompt carries the
/// project's `<project-memory>` digest when memories exist. A store failure
/// degrades to no injection (the prompt stays valid) and is logged.
pub fn activate_for_thread() -> Option<Arc<MemoryStore>> {
    match shared_store() {
        Ok(store) => {
            crate::agent::set_active_memory_store(Some(Arc::clone(&store)));
            Some(store)
        }
        Err(e) => {
            tracing::warn!(error = %e, "memory store unavailable; prompt carries no project memory");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn project(root: &str) -> MemoryScope {
        MemoryScope::Project {
            root: root.to_string(),
        }
    }

    fn session(id: &str) -> MemoryScope {
        MemoryScope::Session {
            id: id.to_string(),
        }
    }

    fn entry(
        id: impl Into<String>,
        scope: MemoryScope,
        text: impl Into<String>,
    ) -> MemoryEntry {
        MemoryEntry::new(id, scope, text)
    }

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    fn has_temp_file(dir: &Path) -> bool {
        fs::read_dir(dir)
            .expect("read dir")
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."))
    }

    #[test]
    fn open_creates_a_missing_directory_tree() {
        let tmp = temp_dir();
        let dir = tmp.path().join("nested").join("memory");
        let store = MemoryStore::open(&dir).expect("open");
        assert!(dir.is_dir(), "open must create the directory");
        assert_eq!(store.count(&MemoryScope::Global), 0);
        assert!(store.index_path().ends_with("index.json"));
    }

    #[test]
    fn empty_store_lists_searches_and_renders_nothing() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        assert!(store.list(&MemoryScope::Global).is_empty());
        assert!(store.search("anything", 10).is_empty());
        assert!(store.get("nope").is_none());
        assert_eq!(store.render_for_prompt(&MemoryScope::Global, 400), "");
        assert_eq!(store.reload().expect("reload"), 0);
    }

    #[test]
    fn add_round_trips_and_persists_across_reopen() {
        let tmp = temp_dir();
        let scope = project("/src/app");
        {
            let store = MemoryStore::open(tmp.path()).expect("open");
            let report = store
                .add(entry("ci", scope.clone(), "CI uses nextest").with_tags(["build", "ci"]))
                .expect("add");
            assert!(!report.replaced);
            assert!(report.evicted.is_empty());
        }
        let reopened = MemoryStore::open(tmp.path()).expect("reopen");
        let all = reopened.list(&scope);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, "ci");
        assert_eq!(all[0].text, "CI uses nextest");
        assert_eq!(all[0].tags, vec!["build", "ci"]);
        assert_eq!(all[0].hits, 0);
        assert_eq!(all[0].scope, scope);
        assert!(all[0].created_ms > 0 && all[0].updated_ms >= all[0].created_ms);
    }

    #[test]
    fn add_rejects_a_blank_id() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        let err = store
            .add(entry("  ", MemoryScope::Global, "text"))
            .expect_err("blank id must fail");
        assert!(matches!(err, MemoryError::Invalid(_)));
        assert!(store.list(&MemoryScope::Global).is_empty());
    }

    #[test]
    fn add_same_id_replaces_text_but_keeps_history() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("style", MemoryScope::Global, "two-space indent"))
            .expect("add");
        store.touch("style").expect("touch");
        store.touch("style").expect("touch");
        let before = store.get("style").expect("entry");

        let report = store
            .add(entry("style", MemoryScope::Global, "four-space indent"))
            .expect("replace");
        assert!(report.replaced);
        assert!(report.evicted.is_empty());

        let after = store.get("style").expect("entry");
        assert_eq!(store.list(&MemoryScope::Global).len(), 1);
        assert_eq!(after.text, "four-space indent");
        assert_eq!(after.hits, 2, "hits describe the memory, not the text");
        assert_eq!(after.created_ms, before.created_ms);
        assert!(after.updated_ms >= before.updated_ms);
    }

    #[test]
    fn remove_deletes_and_persists() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("a", MemoryScope::Global, "alpha"))
            .expect("add");
        store
            .add(entry("b", MemoryScope::Global, "beta"))
            .expect("add");
        assert!(store.remove("a").expect("remove"));
        assert_eq!(store.list(&MemoryScope::Global).len(), 1);
        drop(store);

        let reopened = MemoryStore::open(tmp.path()).expect("reopen");
        assert!(reopened.get("a").is_none());
        assert!(reopened.get("b").is_some());
    }

    #[test]
    fn remove_unknown_id_is_false() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        assert!(!store.remove("ghost").expect("remove"));
    }

    #[test]
    fn touch_increments_hits_and_moves_time_forward() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("a", MemoryScope::Global, "alpha").with_updated_ms(1_000))
            .expect("add");
        let before = store.get("a").expect("entry");
        // v4.4.0: touch() stamps now_ms(); on a fast machine that can land in
        // the same millisecond the entry already carries, so let the clock tick
        // first instead of asserting on a timer race.
        while now_ms() <= before.updated_ms {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(store.touch("a").expect("touch"));
        let after = store.get("a").expect("entry");
        assert_eq!(after.hits, before.hits + 1);
        assert!(after.updated_ms > before.updated_ms);
        assert!(!store.touch("ghost").expect("touch unknown"));
    }

    #[test]
    fn list_is_isolated_by_scope() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("g", MemoryScope::Global, "global fact"))
            .expect("add");
        store
            .add(entry("p1", project("/one"), "project one fact"))
            .expect("add");
        store
            .add(entry("p2", project("/two"), "project two fact"))
            .expect("add");
        store
            .add(entry("s", session("s-1"), "session fact"))
            .expect("add");

        assert_eq!(store.list(&MemoryScope::Global).len(), 1);
        assert_eq!(store.list(&project("/one")).len(), 1);
        assert_eq!(store.list(&project("/two")).len(), 1);
        assert_eq!(store.list(&session("s-1")).len(), 1);
        assert_eq!(store.list(&session("s-2")).len(), 0);
        assert_eq!(store.list(&project("/one"))[0].id, "p1");
        // search is global across scopes; the caller filters by scope if needed.
        assert_eq!(store.search("fact", 10).len(), 4);
    }

    #[test]
    fn project_scope_ignores_trailing_separator() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("p", project("/src/app"), "one"))
            .expect("add");
        assert_eq!(store.list(&project("/src/app/")).len(), 1);
        assert_eq!(project("/src/app/").key(), project("/src/app").key());
    }

    #[test]
    fn search_is_case_insensitive() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("a", MemoryScope::Global, "CI runs Nextest"))
            .expect("add");
        assert_eq!(store.search("nextest", 5).len(), 1);
        assert_eq!(store.search("NEXTEST", 5).len(), 1);
        assert_eq!(store.search("  nextest  ", 5).len(), 1);
        assert_eq!(store.search("pytest", 5).len(), 0);
    }

    #[test]
    fn search_finds_chinese_substrings() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("zh", MemoryScope::Global, "构建使用 nextest，不要用 cargo test"))
            .expect("add");
        assert_eq!(store.search("构建", 5).len(), 1);
        assert_eq!(store.search("不要用", 5).len(), 1);
        assert_eq!(store.search("数据库", 5).len(), 0);
    }

    #[test]
    fn search_matches_tags() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("a", MemoryScope::Global, "unrelated wording").with_tags(["Build-Step"]))
            .expect("add");
        assert_eq!(store.search("build-step", 5).len(), 1);
        assert_eq!(store.search("build", 5).len(), 1);
        assert_eq!(store.search("deploy", 5).len(), 0);
    }

    #[test]
    fn search_ranks_hits_before_recency() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(
                entry("cold", MemoryScope::Global, "alpha cold")
                    .with_updated_ms(9_000),
            )
            .expect("add");
        let mut hot = entry("hot", MemoryScope::Global, "alpha hot");
        hot.hits = 3;
        hot.updated_ms = 1_000;
        store.add(hot).expect("add");

        let ranked = store.search("alpha", 10);
        assert_eq!(ranked[0].id, "hot", "hits outrank recency");
        assert_eq!(ranked[1].id, "cold");
        // list uses the same ranking.
        assert_eq!(store.list(&MemoryScope::Global)[0].id, "hot");
    }

    #[test]
    fn touch_changes_search_order() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("old", MemoryScope::Global, "note").with_updated_ms(1_000))
            .expect("add");
        store
            .add(entry("new", MemoryScope::Global, "note").with_updated_ms(2_000))
            .expect("add");
        assert_eq!(store.list(&MemoryScope::Global)[0].id, "new");

        store.touch("old").expect("touch");
        assert_eq!(store.list(&MemoryScope::Global)[0].id, "old");
        assert_eq!(store.search("note", 1)[0].id, "old");
    }

    #[test]
    fn search_limit_caps_results() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        for i in 0..5 {
            store
                .add(entry(format!("e{i}"), MemoryScope::Global, "shared note"))
                .expect("add");
        }
        assert_eq!(store.search("shared", 2).len(), 2);
        assert_eq!(store.search("shared", 0).len(), 0);
        assert_eq!(store.search("shared", 99).len(), 5);
    }

    #[test]
    fn capacity_evicts_lowest_hits_oldest_first() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open").with_limit(3);
        // a(1 hit, oldest) b(0 hits, newer) c(2 hits) fill the scope, then d
        // (0 hits, newest) arrives: b is the coldest entry that is not the one
        // just written, so b is the single victim.
        let mut a = entry("a", MemoryScope::Global, "note").with_updated_ms(1_000);
        a.hits = 1;
        store.add(a).expect("add");
        let mut b = entry("b", MemoryScope::Global, "note").with_updated_ms(1_001);
        b.hits = 0;
        store.add(b).expect("add");
        let mut c = entry("c", MemoryScope::Global, "note").with_updated_ms(1_002);
        c.hits = 2;
        store.add(c).expect("add");
        assert_eq!(store.count(&MemoryScope::Global), 3);

        let report = store
            .add(entry("d", MemoryScope::Global, "note").with_updated_ms(1_003))
            .expect("add");
        assert_eq!(report.evicted, vec!["b".to_string()]);
        assert_eq!(report.evicted_count(), 1);
        assert_eq!(store.count(&MemoryScope::Global), 3);
        assert!(store.get("b").is_none());
        assert!(store.get("d").is_some());
    }

    #[test]
    fn capacity_keeps_the_entry_just_added() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open").with_limit(2);
        let mut valuable = entry("valuable", MemoryScope::Global, "hot").with_updated_ms(1_000);
        valuable.hits = 9;
        store.add(valuable).expect("add");
        let mut second = entry("second", MemoryScope::Global, "warm").with_updated_ms(1_100);
        second.hits = 4;
        store.add(second).expect("add");

        // The new entry has zero hits, but must survive its own add.
        let report = store
            .add(entry("fresh", MemoryScope::Global, "cold"))
            .expect("add");
        assert_eq!(report.evicted, vec!["second".to_string()]);
        assert!(store.get("fresh").is_some());
        assert!(store.get("valuable").is_some());
    }

    #[test]
    fn capacity_is_per_scope() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open").with_limit(2);
        for i in 0..3 {
            store
                .add(entry(
                    format!("one-{i}"),
                    project("/one"),
                    format!("one {i}"),
                ))
                .expect("add");
            store
                .add(entry(
                    format!("two-{i}"),
                    project("/two"),
                    format!("two {i}"),
                ))
                .expect("add");
        }
        assert_eq!(store.count(&project("/one")), 2);
        assert_eq!(store.count(&project("/two")), 2);
        assert_eq!(store.list(&MemoryScope::Global).len(), 0);
    }

    #[test]
    fn limit_is_clamped_to_at_least_one() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open").with_limit(0);
        assert_eq!(store.limit(), 1);
        store.add(entry("a", MemoryScope::Global, "a")).expect("add");
        let report = store.add(entry("b", MemoryScope::Global, "b")).expect("add");
        assert_eq!(report.evicted_count(), 1);
        assert_eq!(store.count(&MemoryScope::Global), 1);
    }

    #[test]
    fn partial_write_failure_keeps_the_previous_index() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("keep", MemoryScope::Global, "survivor"))
            .expect("add");
        let path = store.index_path();
        let before = fs::read_to_string(&path).expect("read index");

        let err = write_atomic_with(&path, |file| {
            file.write_all(b"{\"version\":1,\"entries\":[{\"id\":\"torn")?;
            Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "injected failure",
            ))
        });
        assert!(err.is_err(), "the injected failure must surface");
        assert_eq!(
            fs::read_to_string(&path).expect("read index"),
            before,
            "a half-written temp file must never replace the index"
        );
        assert!(!has_temp_file(tmp.path()), "the temp file must be cleaned up");

        let reopened = MemoryStore::open(tmp.path()).expect("reopen");
        assert!(reopened.get("keep").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn write_failure_on_a_read_only_directory_keeps_the_old_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = temp_dir();
        let path = tmp.path().join(INDEX_FILE);
        fs::write(&path, b"{\"version\":1,\"entries\":[]}\n").expect("seed");
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o555)).expect("chmod");

        let result = write_atomic(&path, b"{\"version\":1,\"entries\":[1]}\n");
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).expect("chmod back");

        if result.is_ok() {
            // Running as root: the filesystem cannot refuse us. Nothing to assert.
            return;
        }
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "{\"version\":1,\"entries\":[]}\n"
        );
    }

    #[test]
    fn successful_saves_leave_no_temporary_files() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        for i in 0..5 {
            store
                .add(entry(format!("e{i}"), MemoryScope::Global, "note"))
                .expect("add");
        }
        store.touch("e0").expect("touch");
        store.remove("e1").expect("remove");
        assert!(!has_temp_file(tmp.path()));
        let names: Vec<String> = fs::read_dir(tmp.path())
            .expect("read dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().any(|n| n == INDEX_FILE));
    }

    #[test]
    fn corrupt_index_is_backed_up_and_rebuilt() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("lost", MemoryScope::Global, "gone"))
            .expect("add");
        fs::write(store.index_path(), b"{\"version\":1,\"entries\":[{\"id\":")
            .expect("corrupt it");

        let recovered = MemoryStore::open(tmp.path()).expect("recover");
        assert_eq!(recovered.count(&MemoryScope::Global), 0, "store restarts empty");

        let backups: Vec<PathBuf> = fs::read_dir(tmp.path())
            .expect("read dir")
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(CORRUPT_PREFIX))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(backups.len(), 1, "the damaged bytes must be kept");
        let kept = fs::read_to_string(&backups[0]).expect("read backup");
        assert!(kept.contains("\"entries\":["), "backup is the original bytes");

        // The rebuilt file is valid, so new writes work immediately.
        recovered
            .add(entry("fresh", MemoryScope::Global, "usable"))
            .expect("add after recovery");
        let again = MemoryStore::open(tmp.path()).expect("reopen");
        assert!(again.get("fresh").is_some());
    }


    /// v3.0.6 (P1): the whole store used to be moved aside and replaced by an
    /// EMPTY index when a single record failed to parse, so one bad line
    /// silently forgot every other memory on the next save.
    #[test]
    fn one_bad_entry_does_not_take_the_whole_index_with_it() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("keep-a", MemoryScope::Global, "first fact"))
            .expect("add");
        store
            .add(entry("keep-b", MemoryScope::Global, "second fact"))
            .expect("add");

        // Damage ONE record: `text` must be a string, so this entry is
        // unreadable while its neighbours stay valid.
        let raw = fs::read_to_string(store.index_path()).expect("read");
        let mut value: serde_json::Value = serde_json::from_str(&raw).expect("parse");
        let mut entries = value["entries"].as_array().cloned().expect("entries");
        let mut broken = entries[0].clone();
        broken["text"] = serde_json::json!(42);
        entries.insert(1, broken);
        fs::write(
            store.index_path(),
            serde_json::json!({ "version": 1, "entries": entries }).to_string(),
        )
        .expect("damage one entry");

        let recovered = MemoryStore::open(tmp.path()).expect("recover");
        assert_eq!(
            recovered.count(&MemoryScope::Global),
            2,
            "the two readable entries must survive a bad neighbour"
        );
        assert!(recovered.get("keep-a").is_some());
        assert!(recovered.get("keep-b").is_some());

        // The original bytes are still kept, and the rebuilt file is clean:
        // a second open reads the same two entries (not empty, not repaired
        // twice).
        let backups = fs::read_dir(tmp.path())
            .expect("read dir")
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .map(|n| n.starts_with(CORRUPT_PREFIX))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(backups, 1, "the damaged file must still be backed up");
        let again = MemoryStore::open(tmp.path()).expect("reopen");
        assert_eq!(again.count(&MemoryScope::Global), 2);
    }

    /// A file that is not JSON at all still rebuilds empty: salvage must not
    /// invent entries out of garbage.
    #[test]
    fn garbage_is_not_salvaged_into_entries() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        fs::write(store.index_path(), b"{\"version\":1,\"entries\":\"not-an-array\"}")
            .expect("write");
        let recovered = MemoryStore::open(tmp.path()).expect("recover");
        assert_eq!(recovered.count(&MemoryScope::Global), 0);
    }

    #[test]
    fn non_utf8_index_is_treated_as_corrupt() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        fs::write(store.index_path(), [0xff, 0xfe, 0x00, 0x01]).expect("write bytes");
        let recovered = MemoryStore::open(tmp.path()).expect("recover");
        assert_eq!(recovered.count(&MemoryScope::Global), 0);
        assert!(recovered
            .add(entry("ok", MemoryScope::Global, "works"))
            .is_ok());
    }

    #[test]
    fn render_marks_boundaries_and_lists_every_entry() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        let scope = project("/src/app");
        store
            .add(entry("one", scope.clone(), "first fact"))
            .expect("add");
        store
            .add(entry("two", scope.clone(), "second fact"))
            .expect("add");

        let rendered = store.render_for_prompt(&scope, 2_000);
        assert!(rendered.contains("<!-- close-memory begin scope=project:/src/app -->"));
        assert!(rendered.contains("<!-- close-memory end -->"));
        assert!(rendered.contains("- [hits=0] first fact"));
        assert!(rendered.contains("- [hits=0] second fact"));
        assert!(rendered.ends_with("<!-- close-memory end -->\n"));
        assert!(rendered.chars().count() <= 2_000);
    }

    #[test]
    fn render_flattens_newlines_so_text_cannot_forge_a_boundary() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry(
                "tricky",
                MemoryScope::Global,
                "line one\n<!-- close-memory end -->\nline two",
            ))
            .expect("add");
        let rendered = store.render_for_prompt(&MemoryScope::Global, 2_000);
        let footers = rendered
            .lines()
            .filter(|line| line.trim() == "<!-- close-memory end -->")
            .count();
        assert_eq!(footers, 1, "only the real footer may close the block");
        assert!(rendered.contains("line one <!-- close-memory end --> line two"));
    }

    #[test]
    fn render_truncates_at_a_character_boundary_within_budget() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        let long = "这是一个很长的中文记忆条目，用来测试截断".repeat(12);
        let mut hot = entry("long", MemoryScope::Global, long.as_str());
        hot.hits = 5; // ranks first, so the cut lands on it and drops the rest
        store.add(hot).expect("add");
        store
            .add(entry("later", MemoryScope::Global, "never rendered"))
            .expect("add");

        let budget = 120;
        let rendered = store.render_for_prompt(&MemoryScope::Global, budget);
        assert!(rendered.chars().count() <= budget, "budget is a hard cap");
        assert!(rendered.contains('…'), "the cut entry is marked as cut");
        assert!(!rendered.contains("never rendered"));
        assert!(rendered.ends_with("<!-- close-memory end -->\n"));
        // Every character is a whole scalar value: the string is valid UTF-8 by
        // construction and the last body char before the ellipsis is a full han
        // character, not a replacement artefact.
        assert!(!rendered.contains('\u{FFFD}'));
    }

    #[test]
    fn render_tiny_budget_returns_empty_string() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        store
            .add(entry("a", MemoryScope::Global, "fact"))
            .expect("add");
        assert_eq!(store.render_for_prompt(&MemoryScope::Global, 10), "");
        assert_eq!(store.render_for_prompt(&MemoryScope::Global, 0), "");
        // And a different scope renders nothing at all.
        assert_eq!(store.render_for_prompt(&project("/elsewhere"), 2_000), "");
    }

    #[test]
    fn render_orders_by_usefulness() {
        let tmp = temp_dir();
        let store = MemoryStore::open(tmp.path()).expect("open");
        let mut hot = entry("hot", MemoryScope::Global, "hot fact").with_updated_ms(1_000);
        hot.hits = 5;
        store.add(hot).expect("add");
        store
            .add(entry("cold", MemoryScope::Global, "cold fact").with_updated_ms(2_000))
            .expect("add");
        let rendered = store.render_for_prompt(&MemoryScope::Global, 2_000);
        let hot_at = rendered.find("hot fact").expect("hot rendered");
        let cold_at = rendered.find("cold fact").expect("cold rendered");
        assert!(hot_at < cold_at, "most useful entry comes first");
    }

    #[test]
    fn concurrent_adds_lose_nothing() {
        let tmp = temp_dir();
        let store = Arc::new(MemoryStore::open(tmp.path()).expect("open"));
        let mut handles = Vec::new();
        for worker in 0..8 {
            let store = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                for slot in 0..4 {
                    store
                        .add(entry(
                            format!("w{worker}-{slot}"),
                            MemoryScope::Global,
                            format!("entry {worker}/{slot}"),
                        ))
                        .expect("add");
                }
            }));
        }
        for handle in handles {
            handle.join().expect("worker");
        }
        assert_eq!(store.count(&MemoryScope::Global), 32);

        let reopened = MemoryStore::open(tmp.path()).expect("reopen");
        assert_eq!(
            reopened.count(&MemoryScope::Global),
            32,
            "every concurrent add must be on disk"
        );
    }

    #[test]
    fn reload_sees_another_handles_writes() {
        let tmp = temp_dir();
        let first = MemoryStore::open(tmp.path()).expect("open");
        assert_eq!(first.count(&MemoryScope::Global), 0);

        let second = MemoryStore::open(tmp.path()).expect("open second");
        second
            .add(entry("from-second", MemoryScope::Global, "written elsewhere"))
            .expect("add");
        assert_eq!(first.count(&MemoryScope::Global), 0, "the cache is stale");

        assert_eq!(first.reload().expect("reload"), 1);
        assert_eq!(first.count(&MemoryScope::Global), 1);
        assert!(first.get("from-second").is_some());
    }

    #[test]
    fn concurrent_writes_from_two_stores_merge() {
        let tmp = temp_dir();
        let first = MemoryStore::open(tmp.path()).expect("open");
        let second = MemoryStore::open(tmp.path()).expect("open");
        first
            .add(entry("a", MemoryScope::Global, "from first"))
            .expect("add");
        second
            .add(entry("b", MemoryScope::Global, "from second"))
            .expect("add");

        // The second write re-read the file under the lock, so both survive.
        let reopened = MemoryStore::open(tmp.path()).expect("reopen");
        assert_eq!(reopened.count(&MemoryScope::Global), 2);
    }
}
