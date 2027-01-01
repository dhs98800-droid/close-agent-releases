//! v3.0 R13-B — provider keys live in the OS keychain, not in config.toml.
//!
//! Before this module, ~/.close-code/config.toml held every provider key in
//! plaintext: readable by any process running as the user, copied into every
//! backup, and pasted into bug reports. The fix has four parts and this file owns
//! three of them.
//!
//! 1. **A store, not a command.** \`keyring\` (one crate, three native backends:
//!    Keychain on macOS, Credential Manager on Windows, Secret Service on Linux).
//!    Deliberately NOT \`security\`/\`cmdkey\`/\`secret-tool\`: a shell-out is a
//!    platform-only command, and the platform-neutrality gate would fail.
//! 2. **Migration is a text edit.** \`migrate_config_file\` backs the file up to
//!    config.toml.bak-<ts>, moves each plaintext value into the store, and
//!    replaces that ONE line with \`api_key_ref = "keyring:<id>"\`. Rewriting the
//!    file through the TOML serializer would have deleted every comment in it —
//!    the user's own documentation of their own config.
//! 3. **A missing entry is loud.** A reference that cannot be resolved produces
//!    an error naming the entry and what to do; it never degrades into "no key
//!    configured", which is what a user sees today after switching machines and
//!    cannot distinguish from a fresh install.
//!
//! The fourth part (config/save wiring) is in config.rs; the log rule (a
//! reference may be logged, a value never) is enforced by only ever logging the
//! keyring:<id> string.

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// The service name every entry is filed under. Changing it orphans every
/// existing key, so it is a constant and not a setting.
pub const SERVICE: &str = "close-code";

/// api_key_ref values look like this.
pub const REF_PREFIX: &str = "keyring:";

/// The id used for the legacy [model] section.
pub const ID_MODEL: &str = "model";
pub const ID_IMAGE: &str = "image";

/// One secret backend. A trait so the tests (and a machine with no Secret
/// Service) can run against memory without touching the real keychain.
pub trait SecretStore: Send + Sync {
    fn get(&self, id: &str) -> Result<String, String>;
    fn set(&self, id: &str, value: &str) -> Result<(), String>;
    fn delete(&self, id: &str) -> Result<(), String>;
    /// For tests/UI: where the value actually lives, in one word.
    fn kind(&self) -> &'static str;

    /// Does a value written here still exist in the NEXT process?
    ///
    /// v3.0 R14-K: the in-process store does not, so a "keyring:" reference
    /// written into config.toml because of one is a key that dies at exit. This
    /// capability is what stops that: put() refuses, the caller keeps the
    /// plaintext, and the user still has a key after a restart. The default is
    /// true so every real backend (and any future one) stays persistent unless
    /// it says otherwise.
    fn persistent(&self) -> bool {
        true
    }

    /// v5.3.1: can this backend actually store a key on THIS machine right
    /// now? Probed once per process. A headless Linux box with no Secret
    /// Service answers false and every save silently keeps the plaintext key
    /// (config.toml is mode 0600) instead of logging an ERROR per slot.
    fn available(&self) -> bool {
        true
    }
}

/// The real one.
pub struct KeyringStore;

impl SecretStore for KeyringStore {
    fn get(&self, id: &str) -> Result<String, String> {
        let entry = keyring::Entry::new(SERVICE, id)
            .map_err(|e| format!("keychain entry {SERVICE}/{id}: {e}"))?;
        match entry.get_password() {
            Ok(v) => Ok(v),
            Err(keyring::Error::NoEntry) => Err(format!(
                "{MISSING_MARKER} {SERVICE}/{id} on this machine"
            )),
            Err(e) => Err(format!("keychain entry {SERVICE}/{id}: {e}")),
        }
    }

    fn set(&self, id: &str, value: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(SERVICE, id)
            .map_err(|e| format!("keychain entry {SERVICE}/{id}: {e}"))?;
        entry
            .set_password(value)
            .map_err(|e| format!("keychain entry {SERVICE}/{id}: {e}"))
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(SERVICE, id)
            .map_err(|e| format!("keychain entry {SERVICE}/{id}: {e}"))?;
        match entry.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("keychain entry {SERVICE}/{id}: {e}")),
        }
    }

    fn kind(&self) -> &'static str {
        "os-keychain"
    }

    fn available(&self) -> bool {
        // A read of a sentinel entry distinguishes "service reachable" (value
        // present OR NoEntry) from "no Secret Service / DBus name not
        // activatable / platform storage failure". Bounded so a locked or
        // unresponsive keychain can never hold up the first save or startup.
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let ok = match keyring::Entry::new(SERVICE, "__close_probe__") {
                Ok(entry) => matches!(entry.get_password(), Ok(_) | Err(keyring::Error::NoEntry)),
                Err(_) => false,
            };
            let _ = tx.send(ok);
        });
        rx.recv_timeout(Duration::from_millis(800)).unwrap_or(false)
    }
}

static STORE_AVAILABLE: RwLock<Option<bool>> = RwLock::new(None);

/// v5.3.1: probe the active backend ONCE and cache the answer.
///
/// Platform-neutral: macOS Keychain, Windows Credential Manager, Linux Secret
/// Service and the env-selected memory/file stores all answer through
/// `SecretStore::available`. When the answer is false the caller keeps the
/// key in config.toml (mode 0600) and the process logs ONE info line instead
/// of an ERROR for every save.
pub fn store_available() -> bool {
    if let Ok(g) = STORE_AVAILABLE.read() {
        if let Some(v) = *g {
            return v;
        }
    }
    let backend = store();
    let v = backend.available();
    if let Ok(mut g) = STORE_AVAILABLE.write() {
        *g = Some(v);
    }
    if !v {
        tracing::info!(
            target: "secrets",
            store = backend.kind(),
            "OS keychain unavailable; provider keys stay in config.toml (mode 0600)"
        );
    }
    v
}

/// Forget the cached capability (tests, or after swapping the backend).
pub fn reset_store_availability() {
    if let Ok(mut g) = STORE_AVAILABLE.write() {
        *g = None;
    }
}

/// v3.0 R20: the marker a MISSING entry carries.
///
/// It is a constant, and the producers use it, so the classifier below and
/// the message the user sees cannot drift apart.
pub const MISSING_MARKER: &str = "no keychain entry";

/// v3.0 R20: the marker an UNAUTHORIZED keychain carries (it did not answer).
///
/// v3.0.7: the number that used to follow this marker is gone. It was the
/// REMAINING budget, not the time the keychain took, so five entries reported
/// "1499ms" and then "0ms" — a deadline arithmetic trace, not a fact about
/// the OS. A person reading "it did not answer" needs the cause, not the
/// arithmetic.
pub const UNAUTHORIZED_MARKER: &str = "did not answer";

/// v3.0.7: the marker a slot carries when the shared budget was already spent
/// before its turn came.
///
/// It used to be indistinguishable from a real timeout — the fourth and fifth
/// entries were handed a 0 ms deadline and reported "did not answer within
/// 0ms", which is a sentence about the loop counter, not about the keychain.
/// A slot that was never tried now says so.
pub const BUDGET_MARKER: &str = "the read budget was spent before this entry was tried";

/// v3.0 R20: why a key could not be read back.
///
/// The three answers are the three things a user can DO something about, so
/// the settings pane must not lump them together: a locked keychain needs the
/// unlock, a missing entry needs a new key, and anything else needs the OS to
/// behave. The old pane printed the raw sentence for every slot, so six
/// broken keys produced six copies of the same advice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyFailureKind {
    /// The OS keychain did not answer: it is locked, or this build is not
    /// authorized for the entry.
    Unauthorized,
    /// The entry is not in the keychain any more.
    Missing,
    /// The keychain answered, and the answer was no.
    Unavailable,
}

impl KeyFailureKind {
    /// The machine-readable code a front end branches on.
    pub fn as_str(&self) -> &'static str {
        match self {
            KeyFailureKind::Unauthorized => "unauthorized",
            KeyFailureKind::Missing => "missing",
            KeyFailureKind::Unavailable => "unavailable",
        }
    }
}

/// v3.0 R20: the ONE place that reads a keychain failure as a kind.
///
/// Every producer of these strings lives in this file (the stores' `get`, the
/// bounded reader's timeout), so the classifier sits next to them and there is
/// exactly one answer per cause. A front end branches on the KIND, never on
/// the wording.
pub fn classify_key_failure(cause: &str) -> KeyFailureKind {
    let c = cause.to_ascii_lowercase();
    if c.contains(MISSING_MARKER) {
        KeyFailureKind::Missing
    } else if c.contains(BUDGET_MARKER) {
        // v3.0.7: never tried is not the same as refused, but the ONLY way out
        // is the same one: ask the keychain again, with a window a person can
        // answer. Calling it Unavailable would send the user to "wait a while".
        KeyFailureKind::Unauthorized
    } else if c.contains(UNAUTHORIZED_MARKER)
        || c.contains("not authorized")
        || c.contains("interactionnotallowed")
        || c.contains("is locked")
    {
        KeyFailureKind::Unauthorized
    } else {
        KeyFailureKind::Unavailable
    }
}

/// In-process store. Used by the tests and by CLOSE_CODE_KEYRING=memory
/// (headless CI, and the QA harness that must not pop a Keychain prompt).
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<BTreeMap<String, String>>,
    /// v3.0 R14-K: false for the QA/CI store selected by
    /// CLOSE_CODE_KEYRING=memory — it forgets everything at exit, so nothing may
    /// be moved out of config.toml on its word. Tests that exercise the MIGRATION
    /// itself need a store that claims persistence, or they would be testing the
    /// refusal instead of the move; they ask for durable() explicitly.
    durable: bool,
}

impl MemoryStore {
    /// The store CLOSE_CODE_KEYRING=memory selects: gone at exit.
    pub fn new() -> Self {
        Self::default()
    }

    /// A memory store that claims to survive a restart. Test-only: it makes the
    /// migration path runnable without touching the login keychain.
    pub fn durable() -> Self {
        Self { durable: true, ..Self::default() }
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, id: &str) -> Result<String, String> {
        match self.map.lock() {
            Ok(g) => g
                .get(id)
                .cloned()
                .ok_or_else(|| format!("{MISSING_MARKER} {SERVICE}/{id} on this machine")),
            Err(p) => p
                .into_inner()
                .get(id)
                .cloned()
                .ok_or_else(|| format!("{MISSING_MARKER} {SERVICE}/{id} on this machine")),
        }
    }

    fn set(&self, id: &str, value: &str) -> Result<(), String> {
        match self.map.lock() {
            Ok(mut g) => {
                g.insert(id.to_string(), value.to_string());
                Ok(())
            }
            Err(p) => {
                p.into_inner().insert(id.to_string(), value.to_string());
                Ok(())
            }
        }
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        match self.map.lock() {
            Ok(mut g) => {
                g.remove(id);
                Ok(())
            }
            Err(p) => {
                p.into_inner().remove(id);
                Ok(())
            }
        }
    }

    fn kind(&self) -> &'static str {
        "memory"
    }

    fn persistent(&self) -> bool {
        self.durable
    }
}

/// v3.2: explicit file-backed store for headless/CI environments where no OS
/// keychain is available. Selected only by `CLOSE_CODE_KEYRING=file:<dir>`.
/// Each entry is a private file named after the escaped id; never the default.
pub struct FileStore {
    dir: std::path::PathBuf,
}

impl FileStore {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path_for(&self, id: &str) -> std::path::PathBuf {
        let mut name = String::new();
        for b in id.as_bytes() {
            if b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.' {
                name.push(*b as char);
            } else {
                name.push_str(&format!("_{:02x}", b));
            }
        }
        if name.is_empty() {
            name.push_str("_empty");
        }
        self.dir.join(format!("{name}.key"))
    }
}

impl SecretStore for FileStore {
    fn get(&self, id: &str) -> Result<String, String> {
        match std::fs::read_to_string(self.path_for(id)) {
            Ok(v) => Ok(v),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(format!("{MISSING_MARKER} {SERVICE}/{id} on this machine"))
            }
            Err(e) => Err(format!("file secret store {}: {e}", self.dir.display())),
        }
    }

    fn set(&self, id: &str, value: &str) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("file secret store {}: {e}", self.dir.display()))?;
        let path = self.path_for(id);
        let tmp = path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts
                .open(&tmp)
                .map_err(|e| format!("file secret store {}: {e}", self.dir.display()))?;
            use std::io::Write;
            f.write_all(value.as_bytes())
                .map_err(|e| format!("file secret store {}: {e}", self.dir.display()))?;
            f.flush()
                .map_err(|e| format!("file secret store {}: {e}", self.dir.display()))?;
        }
        std::fs::rename(&tmp, &path)
            .map_err(|e| format!("file secret store {}: {e}", self.dir.display()))
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        match std::fs::remove_file(self.path_for(id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(format!("{MISSING_MARKER} {SERVICE}/{id} on this machine"))
            }
            Err(e) => Err(format!("file secret store {}: {e}", self.dir.display())),
        }
    }

    fn kind(&self) -> &'static str {
        "file"
    }
}

/// v3.0 R14-K: references already read from the backend, so a later config load
/// does not touch the OS at all.
///
/// It lives HERE, next to the store, because replacing the store must invalidate
/// it: a cache that outlives its backend hands back a key the backend no longer
/// has (the R13 keyring test caught exactly that once the in-process store was
/// swapped between cases).
static KEY_CACHE: std::sync::OnceLock<RwLock<BTreeMap<String, String>>> = std::sync::OnceLock::new();

fn key_cache() -> &'static RwLock<BTreeMap<String, String>> {
    KEY_CACHE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

pub fn cached_key(reference: &str) -> Option<String> {
    match key_cache().read() {
        Ok(g) => g.get(reference).cloned(),
        Err(p) => p.into_inner().get(reference).cloned(),
    }
}

pub fn cache_key(reference: &str, value: &str) {
    let mut g = match key_cache().write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    g.insert(reference.to_string(), value.to_string());
}

pub fn clear_key_cache() {
    match key_cache().write() {
        Ok(mut g) => g.clear(),
        Err(p) => p.into_inner().clear(),
    }
}

/// v3.0 R14-K: the store is PROCESS-GLOBAL, so every test in this crate that
/// replaces it has to take this one lock. The secrets tests and the config
/// keychain tests used to guard separately — two mutexes, one store — and the
/// "moved key" test read a hanging store installed by a config test.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

/// v3.0 R17-B: a backend that answers after `delay` and then says so.
///
/// The four degradation tests need the same shape: a store that is slower than
/// the deadline, plus a signal for when the late answer actually arrived, so
/// "the deadline fired" and "the late answer changed nothing" are two separate,
/// checkable moments instead of one sleep long enough to be believable.
#[cfg(test)]
pub(crate) struct SleepyStore {
    delay: Duration,
    done: Mutex<std::sync::mpsc::Sender<&'static str>>,
}

#[cfg(test)]
impl SleepyStore {
    pub(crate) fn new(
        delay: Duration,
    ) -> (std::sync::Arc<Self>, std::sync::mpsc::Receiver<&'static str>) {
        let (tx, rx) = channel();
        (
            std::sync::Arc::new(Self { delay, done: Mutex::new(tx) }),
            rx,
        )
    }

    fn finish(&self, op: &'static str) {
        std::thread::sleep(self.delay);
        match self.done.lock() {
            Ok(tx) => {
                let _ = tx.send(op);
            }
            Err(p) => {
                let _ = p.into_inner().send(op);
            }
        }
    }
}

#[cfg(test)]
impl SecretStore for SleepyStore {
    fn get(&self, _: &str) -> Result<String, String> {
        self.finish("get");
        Ok("late-value".to_string())
    }

    fn set(&self, _: &str, _: &str) -> Result<(), String> {
        self.finish("set");
        Ok(())
    }

    fn delete(&self, _: &str) -> Result<(), String> {
        self.finish("delete");
        Ok(())
    }

    fn kind(&self) -> &'static str {
        "sleepy"
    }
}

static STORE: RwLock<Option<Arc<dyn SecretStore>>> = RwLock::new(None);

fn store_slot() -> std::sync::RwLockWriteGuard<'static, Option<Arc<dyn SecretStore>>> {
    match STORE.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Replace the backend (tests, and anything that wants a memory store).
pub fn set_store(store: Arc<dyn SecretStore>) {
    // Different backend, different answers: nothing cached from the old one may
    // survive into the new one.
    clear_key_cache();
    reset_store_availability();
    *store_slot() = Some(store);
}

/// The backend in force. CLOSE_CODE_KEYRING=memory selects the in-process one,
/// which is how the QA harness runs a real binary without a Keychain prompt.
pub fn store() -> Arc<dyn SecretStore> {
    if let Some(s) = store_slot().as_ref() {
        return s.clone();
    }
    let selected = std::env::var("CLOSE_CODE_KEYRING").ok().unwrap_or_default();
    let chosen: Arc<dyn SecretStore> = match selected.as_str() {
        "memory" => Arc::new(MemoryStore::new()),
        other if other.starts_with("file:") => {
            let dir = other.trim_start_matches("file:");
            if dir.is_empty() {
                tracing::warn!(
                    target: "secrets",
                    "CLOSE_CODE_KEYRING=file: needs a directory; using the OS keychain instead"
                );
                Arc::new(KeyringStore)
            } else {
                Arc::new(FileStore::new(dir))
            }
        }
        // v3.0 R20: the QA store that CLAIMS persistence.
        //
        // The write path (Rewrite Keychain / Migrate to Keychain) cannot be exercised
        // with the ephemeral store: put() refuses a store that dies with the
        // process, and that refusal is CORRECT — a reference that resolves to
        // nothing after a restart is a lost key. The QA harness needs the
        // other half of the contract (the write succeeds, the row turns
        // green), so it gets a store that claims persistence and says so in
        // the log. It is NOT persistent in fact: the key dies with the
        // process. That is why it is a separate value, never the default, and
        // why the warning is loud.
        "qa-memory" => {
            tracing::warn!(
                target: "secrets",
                "CLOSE_CODE_KEYRING=qa-memory: a QA-only store that CLAIMS persistence but \
                 forgets everything at exit. Never use it for a real key."
            );
            Arc::new(MemoryStore::durable())
        }
        _ => Arc::new(KeyringStore),
    };
    *store_slot() = Some(chosen.clone());
    chosen
}

/// The ref a slot writes into config.toml.
pub fn reference_for(id: &str) -> String {
    format!("{REF_PREFIX}{id}")
}

/// Store a value and return the reference. The value is never returned to the
/// caller through a log line — only the reference is.
///
/// v3.0 R14-K: a store that does not survive the process MUST refuse. Returning
/// a "keyring:" reference for the in-process store looked like success while
/// writing a reference that resolves to nothing on the next start — a silently
/// lost key. The caller (config::seal_slot) keeps the plaintext on Err and
/// records why, which is the only honest outcome here.
pub fn put(id: &str, value: &str) -> Result<String, String> {
    if !store_available() {
        return Err(format!(
            "OS keychain is not available on this system; keeping the key for '{id}' in config.toml (mode 0600)"
        ));
    }
    let backend = store();
    if !backend.persistent() {
        return Err(format!(
            "the '{}' store does not survive a restart, so the key for '{id}' was left in \
             config.toml in plaintext instead of being replaced by a reference that would fail \
             to resolve on the next start",
            backend.kind()
        ));
    }
    backend.set(id, value)?;
    let reference = reference_for(id);
    // v4.2.1: the write is the new truth. A stale cached value from the boot
    // prewarm used to survive a save: the next `load_for_write` resolved the
    // OLD key from this cache, plan_switch verified with it (401), and the
    // rollback re-sealed the OLD value over the slot the user had just fixed.
    cache_key(&reference, value);
    Ok(reference)
}

/// The one deadline every non-interactive keychain call shares.
///
/// v3.0 R14-K: after an ad-hoc re-sign the Keychain ACL no longer matches the
/// new binary, and SecKeychainFindGenericPassword blocks on a hidden
/// authorization prompt nobody can answer. Observed in the field: the app
/// stopped at "file logging started" with no port listening.
///
/// v3.0 R17-B: the product promise is "the main flow degrades within 2 s". The
/// deadline is therefore 1.5 s, not 2.0 s: the hand-off (spawn, timeout, the
/// caller's own work) has to fit inside the same promise, and a deadline of
/// exactly 2 s would land a few milliseconds past it. A healthy read answers in
/// single-digit milliseconds, so 1.5 s is still far longer than any healthy
/// answer and shorter than a user's patience.
pub const KEYCHAIN_DEADLINE: Duration = Duration::from_millis(1500);

/// How long a keychain read may take before the caller gives up.
pub const READ_TIMEOUT: Duration = KEYCHAIN_DEADLINE;

/// Run a blocking keychain read with a hard deadline.
///
/// The read runs on its own thread. On timeout the receiver is DROPPED, so a
/// late answer is discarded by the channel itself and cannot reach any shared
/// state: the closure is a read (get), never a write, and this function never
/// stores its result anywhere. That is what makes "the late result must not flip
/// anything" true by construction rather than by a flag.
pub fn bounded<T, F>(timeout: Duration, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("keychain-read".into())
        .spawn(move || {
            // The receiver may already be gone (timeout). Sending then fails,
            // which is exactly how the late value is thrown away.
            let _ = tx.send(f());
        })
        .map_err(|e| format!("could not start the keychain read thread: {e}"))?;
    match rx.recv_timeout(timeout) {
        Ok(v) => Ok(v),
        Err(RecvTimeoutError::Timeout) => {
            drop(rx);
            // No number in this sentence: the caller's deadline is a BUDGET, and
            // what is left of it is not how long the OS took. See
            // UNAUTHORIZED_MARKER.
            Err(format!(
                "the OS keychain {UNAUTHORIZED_MARKER} before the deadline (it is locked, or this \
                 build is not authorized for the entry). Unlock the keychain and try again from \
                 Settings → Security"
            ))
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err("the keychain read thread stopped before answering".to_string())
        }
    }
}

/// resolve(), with the deadline above.
pub fn bounded_resolve(reference: &str, timeout: Duration) -> Result<String, String> {
    let r = reference.to_string();
    bounded(timeout, move || resolve(&r))?
}

/// How long a keychain WRITE may take before a config save gives up.
///
/// v3.0 R14-K: the save path has the same failure as the read path — after an
/// ad-hoc re-sign, adding a key in Settings parks in
/// SecKeychainFindGenericPassword and the HTTP request never answers.
///
/// v3.0 R17-B: this used to be 20 s, which is not a deadline from the user's
/// point of view — Save spun for twenty seconds and then wrote the plaintext
/// anyway. It is now the shared 1.5 s deadline: the save returns with the
/// plaintext kept AND a sentence the pane can show, and the user who wants the
/// keychain can click Migrate to Keychain afterwards. The plaintext is kept on failure.
pub const WRITE_TIMEOUT: Duration = KEYCHAIN_DEADLINE;

/// How long a keychain WRITE may take when a PERSON is waiting for it.
///
/// v3.0 R20: the 1.5 s deadline above is right for a SAVE, because a save
/// must never block the UI and the plaintext is kept when the write fails.
/// It is wrong for Rewrite Keychain: there the user has just typed the key and
/// is watching the row wait, and the OS may be showing an authorization sheet
/// that only a human can answer. This is the same reasoning as
/// [AUTHORIZE_TIMEOUT], with its own number so the two paths can move
/// independently.
pub const WRITE_TIMEOUT_HUMAN: Duration = Duration::from_secs(20);

/// How long a keychain DELETE may take. Deleting is never worth a hang: the
/// entry is already unreferenced when this is called, so a timeout only means
/// "the OS still has a stale secret", which the next migration overwrites.
pub const DELETE_TIMEOUT: Duration = KEYCHAIN_DEADLINE;

/// How long the human-triggered "Retry Keychain" may wait for the OS sheets.
///
/// v3.0 R17-D, from the real machine: this app is ad-hoc signed, so every
/// rebuild is a new code identity and the Keychain asks again — once per item.
/// The boot prewarm keeps the 1.5 s bound (a launch must never hang), but a
/// button a person pressed has a person waiting on the other end of it: 60 s is
/// long enough to answer five authorization sheets and short enough that a
/// walked-away prompt does not hold the request forever.
pub const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(60);

pub fn put_bounded(id: &str, value: &str, timeout: Duration) -> Result<String, String> {
    let (i, v) = (id.to_string(), value.to_string());
    bounded(timeout, move || put(&i, &v))?
}

/// delete(), with a deadline.
///
/// The caller's decision (the profile is gone, the reference is gone) is made
/// before this runs and is never rolled back by a timeout: a stale keychain
/// entry with no reference in config.toml cannot be used by anything, so a late
/// delete is a harmless side effect, not a reason to resurrect the profile.
pub fn delete_bounded(id: &str, timeout: Duration) -> Result<(), String> {
    let i = id.to_string();
    bounded(timeout, move || store().delete(&i))??;
    evict_key(&reference_for(id));
    Ok(())
}

/// v4.2.1: drop one cached reference (after its slot was deleted).
pub fn evict_key(reference: &str) {
    let mut g = match key_cache().write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    g.remove(reference);
}

/// Read a reference back. keyring: is stripped; anything else is refused rather
/// than treated as a literal key, so a typo cannot become a request header.
pub fn resolve(reference: &str) -> Result<String, String> {
    let id = reference.trim().strip_prefix(REF_PREFIX).ok_or_else(|| {
        format!("unsupported key reference '{reference}' (expected {REF_PREFIX}<id>)")
    })?;
    if id.is_empty() {
        return Err(format!("empty key reference '{reference}'"));
    }
    store().get(id)
}

/// Human-readable store location, for the settings pane.
pub fn store_kind() -> &'static str {
    store().kind()
}

/// v3.0 R14-K: does the backend outlive this process? The migrate route refuses
/// when it does not, instead of writing references that resolve to nothing.
pub fn store_is_persistent() -> bool {
    store().persistent()
}

/// One migrated slot, for the report and the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migrated {
    pub id: String,
    pub reference: String,
}

/// What migrate_config_file did. lines are the summary lines it emitted —
/// deliberately free of values, so the same strings that reach the log file are
/// safe to keep as evidence.
#[derive(Debug, Clone, Default)]
pub struct MigrateReport {
    pub moved: Vec<Migrated>,
    pub backup: Option<std::path::PathBuf>,
    pub lines: Vec<String>,
}

impl MigrateReport {
    pub fn is_noop(&self) -> bool {
        self.moved.is_empty()
    }
}

fn is_plaintext_secret(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    // An environment reference is not a secret in this file; leave it alone.
    !v.starts_with("${") && !v.starts_with('$')
}

fn ts_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn toml_string(value: &str) -> String {
    // A TOML basic string: escape backslash and quote. Keys are high-entropy
    // tokens, but an escape must still be correct rather than "usually fine".
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_value_of(line: &str) -> Option<String> {
    let rest = line.split_once('=')?.1.trim();
    let rest = rest.strip_prefix('"')?;
    // Walk to the closing quote, honouring backslash escapes.
    let mut out = String::new();
    let mut escaped = false;
    for c in rest.chars() {
        if escaped {
            match c {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => return Some(out),
            other => out.push(other),
        }
    }
    None
}

fn key_of_line(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') {
        return None;
    }
    let (key, _) = t.split_once('=')?;
    Some(key.trim())
}

/// Which table a line belongs to. Profiles and providers repeat, so the block
/// identity is remembered between headers.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Table {
    Top,
    Model,
    Profiles,
    Providers,
    Image,
    Other,
}

fn table_of_header(header: &str) -> Table {
    let h = header.trim().trim_start_matches('[').trim_end_matches(']').trim();
    match h {
        "model" => Table::Model,
        "profiles" => Table::Profiles,
        "providers" => Table::Providers,
        "image" => Table::Image,
        _ => Table::Other,
    }
}

/// How long ONE keychain write may take inside an explicit migration.
///
/// This is the only keychain call allowed to outlive the shared deadline, and
/// the reason is a human: `POST /api/settings/keyring/migrate` is a button the
/// user pressed, and the OS authorization sheet it may raise can only be
/// answered by them. The route runs the whole migration on a blocking thread and
/// answers "waiting for system authorization" meanwhile, so the app itself never blocks. The
/// degradation test drives the same function with a 2 s bound and proves the
/// file is left untouched when it fires.
pub const MIGRATE_TIMEOUT: Duration = Duration::from_secs(90);

/// Move every plaintext api_key in path into the keychain.
///
/// Idempotent: a second run finds nothing to move. The file is edited line by
/// line so comments, ordering and formatting survive — the app rewrites
/// config.toml through the TOML serializer on every settings save, and that
/// already costs the user their comments; this migration does not add to it.
pub fn migrate_config_file(path: &std::path::Path) -> anyhow::Result<MigrateReport> {
    migrate_config_file_with_timeout(path, MIGRATE_TIMEOUT)
}

/// The same migration, with the per-write deadline injected.
///
/// The deadline is a parameter so the degradation test can prove the whole
/// operation gives up on time (and leaves the file alone) without waiting for a
/// human's authorization window.
pub fn migrate_config_file_with_timeout(
    path: &std::path::Path,
    timeout: Duration,
) -> anyhow::Result<MigrateReport> {
    // v3.0 R14-K: refuse up front and say why. Without this, the first put()
    // fails with a per-slot message and the user reads "could not move the key"
    // before they read "this store is temporary".
    if !store_available() {
        anyhow::bail!(
            "OS keychain is not available on this system; config.toml was left unchanged and keys stay in plaintext (mode 0600)"
        );
    }
    if !store().persistent() {
        anyhow::bail!(
            "the '{}' key store does not survive a restart, so moving a key into it would \
             destroy it. Migration is unavailable in this mode; config.toml was left unchanged \
             and the key stays in plaintext",
            store().kind()
        );
    }
    let mut report = MigrateReport::default();
    if !path.exists() {
        return Ok(report);
    }
    let raw = std::fs::read_to_string(path)?;
    let mut out_lines: Vec<String> = Vec::with_capacity(raw.lines().count() + 4);
    let lines: Vec<&str> = raw.lines().collect();
    // Pass 1 copies the text; the ids cannot be known yet because a profile's
    // name is free to appear AFTER its api_key line.
    for line in &lines {
        out_lines.push(line.to_string());
    }

    // Split the file into blocks first. A profile's `name` is free to appear
    // AFTER its `api_key` (that is how the GUI writes it), so the id cannot be
    // known while walking the key line — this was the "profile:unnamed" bug.
    struct Block {
        table: Table,
        start: usize,
        end: usize,
    }
    let mut blocks: Vec<Block> = vec![Block { table: Table::Top, start: 0, end: lines.len() }];
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with('[') {
            if let Some(last) = blocks.last_mut() {
                last.end = i;
            }
            blocks.push(Block { table: table_of_header(line.trim()), start: i, end: lines.len() });
        }
    }
    // v3.1.1 (P0-7): (line, block index, id, value) -- the block index lets the
    // rewrite remove a pre-existing api_key_ref in the same table (TOML forbids
    // duplicate keys) and keep one reference per block.
    let mut pending: Vec<(usize, usize, String, String)> = Vec::new();
    for (block_index, block) in blocks.iter().enumerate() {
        let mut block_name = String::new();
        for line in &lines[block.start..block.end] {
            if let Some(k) = key_of_line(line) {
                if (block.table == Table::Profiles && k == "name")
                    || (block.table == Table::Providers && k == "id")
                {
                    if let Some(v) = toml_value_of(line) {
                        block_name = v;
                        break;
                    }
                }
            }
        }
        let base_id = match block.table {
            Table::Model => Some(ID_MODEL.to_string()),
            Table::Image => Some(ID_IMAGE.to_string()),
            Table::Profiles => Some(format!(
                "profile:{}",
                if block_name.is_empty() { "unnamed" } else { &block_name }
            )),
            Table::Providers => Some(format!(
                "provider:{}",
                if block_name.is_empty() { "unnamed" } else { &block_name }
            )),
            _ => None,
        };
        let Some(id) = base_id else { continue };
        for (i, line) in lines.iter().enumerate().take(block.end).skip(block.start + 1) {
            if key_of_line(line) != Some("api_key") {
                continue;
            }
            let Some(value) = toml_value_of(line) else { continue };
            if !is_plaintext_secret(&value) {
                continue;
            }
            pending.push((i, block_index, id.clone(), value));
        }
    }
    pending.sort_by_key(|(i, _, _, _)| *i);

    if pending.is_empty() {
        return Ok(report);
    }

    // The backup comes FIRST: if the keychain write fails halfway, the user must
    // still have the file they started with.
    let backup = path.with_file_name(format!(
        "{}.bak-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("config.toml"),
        ts_stamp()
    ));
    std::fs::copy(path, &backup)?;
    report.backup = Some(backup.clone());
    // v3.0.6 (P2): the backup is a byte copy of a file full of plaintext keys.
    // It must not be MORE readable than the original, and the user must be told
    // it still holds them (a silent plaintext copy defeats the migration).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600));
    }
    report.lines.push(format!(
        "note: the backup {} still holds the plaintext keys (that is what makes it a backup); \
         delete it once the migration looks right",
        backup.display()
    ));

    // One target line per block (the last plaintext api_key in that block wins),
    // and drop every OTHER api_key_ref already present in the same block as well
    // as any extra plaintext api_key lines. Otherwise the rewrite emitted two
    // api_key_ref keys in one table and the config stopped parsing.
    let mut target_for_block: std::collections::HashMap<usize, usize> =
        std::collections::HashMap::new();
    for (pending_index, (_, block_index, _, _)) in pending.iter().enumerate() {
        target_for_block.insert(*block_index, pending_index);
    }
    let mut remove_lines: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    for (block_index, block) in blocks.iter().enumerate() {
        if !target_for_block.contains_key(&block_index) {
            continue;
        }
        for i in block.start..block.end {
            if key_of_line(lines[i]) == Some("api_key_ref") {
                remove_lines.insert(i);
            }
        }
    }
    for (pending_index, (line_index, block_index, _, _)) in pending.iter().enumerate() {
        if target_for_block.get(block_index) != Some(&pending_index) {
            remove_lines.insert(*line_index);
        }
    }

    let mut replaced: Vec<String> = Vec::new();
    for (pending_index, (idx, block_index, id, value)) in pending.iter().enumerate() {
        if target_for_block.get(block_index) != Some(&pending_index) {
            continue;
        }
        let reference = match put_bounded(id, value, timeout) {
            Ok(r) => r,
            Err(e) => {
                anyhow::bail!(
                    "could not move the key for '{id}' into the keychain ({e}). \
                     config.toml was NOT changed; the backup is {}",
                    backup.display()
                );
            }
        };
        // Only the reference is ever logged.
        report.lines.push(format!("moved key for '{id}' to {reference}"));
        report.moved.push(Migrated { id: id.clone(), reference: reference.clone() });
        let indent: String = lines[*idx].chars().take_while(|c| c.is_whitespace()).collect();
        out_lines[*idx] = format!("{indent}api_key_ref = {}", toml_string(&reference));
        replaced.push(reference);
    }

    let kept_lines: Vec<String> = out_lines
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !remove_lines.contains(i))
        .map(|(_, line)| line)
        .collect();
    let mut body = kept_lines.join("\n");
    if raw.ends_with('\n') {
        body.push('\n');
    }
    // v3.0.6 (P2): fs::write creates the temp file with the DEFAULT mode, so the
    // rename replaced a 0600 config.toml with a world-readable one -- on the one
    // file whose job is to stop holding keys in the clear. The original mode is
    // carried over; a new file gets 0600 because it names credentials.
    #[cfg(unix)]
    let original_mode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| m.mode() & 0o7777)
    };
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, body.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = original_mode.unwrap_or(0o600);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    }
    std::fs::rename(&tmp, path)?;
    report.lines.push(format!(
        "config.toml: {} plaintext key line(s) replaced with {}, backup {}",
        report.moved.len(),
        replaced.join(", "),
        backup.display()
    ));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests replace the PROCESS-GLOBAL store, so they must not overlap:
    /// one test's fresh MemoryStore is another test's missing key. The lock is
    /// shared with the config keychain tests for the same reason.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close_secrets_{}_{}_{}",
            tag,
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// v3.0 R20: the classifier is the ONE place that reads a keychain
    /// failure as a kind, so every branch is pinned here.
    ///
    /// The three kinds are the three things a user can DO something about:
    /// an entry that is gone needs a new key, a keychain that did not
    /// answer needs an unlock, and anything else needs the OS to behave.
    #[test]
    fn a_keychain_failure_is_read_as_one_of_three_kinds() {
        // The entry is gone: the user has to type the key again.
        assert_eq!(
            classify_key_failure(&format!("{MISSING_MARKER} close-code/model on this machine")),
            KeyFailureKind::Missing,
        );
        // The keychain did not answer: the user has to unlock it.
        assert_eq!(
            classify_key_failure(
                "the OS keychain did not answer before the deadline (it is locked, or this build \
                 is not authorized for the entry)",
            ),
            KeyFailureKind::Unauthorized,
        );
        // v3.0.7: a sentence written by an OLD build (it still carries the
        // number) must keep classifying the same way — the string is in the
        // user's log, not only in this process.
        assert_eq!(
            classify_key_failure("the OS keychain did not answer within 1500ms"),
            KeyFailureKind::Unauthorized,
        );
        // v3.0.7: a slot that was never tried is not a refusal, but the way out
        // is the same: ask again with a window a person can answer.
        assert_eq!(
            classify_key_failure(BUDGET_MARKER),
            KeyFailureKind::Unauthorized,
        );
        assert!(
            BUDGET_MARKER.contains("budget"),
            "the never-tried sentence must not pretend to be a timeout: {BUDGET_MARKER}"
        );
        // Anything else: the keychain answered, and the answer was no.
        assert_eq!(
            classify_key_failure("keychain entry close-code/model: error while executing fsevent operation"),
            KeyFailureKind::Unavailable,
        );
        // The two that must never be confused: a deleted entry is not a
        // locked keychain, and a locked keychain is not a deleted entry.
        assert_ne!(
            classify_key_failure(&format!("{MISSING_MARKER} close-code/model")),
            classify_key_failure("the OS keychain did not answer within 1500ms"),
        );
        // An empty cause is not a crash: it is just "unavailable".
        assert_eq!(classify_key_failure(""), KeyFailureKind::Unavailable);
    }

    #[test]
    fn a_plaintext_key_is_moved_and_the_value_disappears_from_the_file() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::durable()));
        let dir = tmpdir("move");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# my settings\n[model]\nprovider = \"deepseek\"\napi_key = \"sk-live-123\"\nmodel_name = \"m\"\n\n[[profiles]]\napi_key = \"sk-live-456\"\nname = \"work\"\nmodel = \"m2\"\n",
        )
        .unwrap();

        let report = migrate_config_file(&path).unwrap();
        assert_eq!(report.moved.len(), 2, "both keys move: {:?}", report.moved);
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(!after.contains("sk-live-123"), "the [model] key must be gone:\n{after}");
        assert!(!after.contains("sk-live-456"), "the profile key must be gone:\n{after}");
        assert!(after.contains("api_key_ref = \"keyring:model\""), "{after}");
        assert!(after.contains("api_key_ref = \"keyring:profile:work\""), "{after}");
        assert!(after.contains("# my settings"), "comments must survive:\n{after}");
        assert!(report.backup.as_ref().is_some_and(|b| b.exists()), "a backup is mandatory");
        assert_eq!(resolve("keyring:model").unwrap(), "sk-live-123");
        assert_eq!(resolve(&report.moved[1].reference).unwrap(), "sk-live-456");
        for line in &report.lines {
            assert!(!line.contains("sk-live"), "no report line may carry a value: {line}");
        }
        // Idempotent: nothing left to move.
        let again = migrate_config_file(&path).unwrap();
        assert!(again.is_noop(), "second run must be a no-op");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// v3.0.6 (P2): the rewrite used fs::write + rename, which creates the temp
    /// file with the DEFAULT mode -- so a 0600 config.toml came back 0644, on
    /// the one file whose job is to stop holding keys in the clear. The backup
    /// must not be more readable than the original either.
    #[cfg(unix)]
    #[test]
    fn the_rewritten_config_and_its_backup_keep_the_restrictive_mode() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = serial();
        set_store(Arc::new(MemoryStore::durable()));
        let dir = tmpdir("mode");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[model]\nprovider = \"deepseek\"\napi_key = \"sk-live-mode\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let report = migrate_config_file(&path).unwrap();
        assert_eq!(report.moved.len(), 1);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the rewritten config must keep its mode");
        let backup = report.backup.expect("a backup is mandatory");
        let bmode = std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777;
        assert_eq!(bmode, 0o600, "the backup holds plaintext keys: {bmode:o}");
        // And the report SAYS the backup still holds them.
        assert!(
            report.lines.iter().any(|l| l.contains("plaintext keys")),
            "the user must be told the backup still has the keys: {:?}",
            report.lines
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_environment_reference_is_not_a_secret_and_is_left_alone() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::durable()));
        let dir = tmpdir("env");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[model]\napi_key = \"${MY_KEY}\"\n").unwrap();
        let report = migrate_config_file(&path).unwrap();
        assert!(report.is_noop());
        assert!(std::fs::read_to_string(&path).unwrap().contains("${MY_KEY}"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_entry_is_an_error_naming_the_reference() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::new()));
        let err = resolve("keyring:profile:gone").unwrap_err();
        assert!(err.contains("profile:gone"), "{err}");
        assert!(err.contains("no keychain entry"), "{err}");
        assert!(resolve("plain-sk-123").is_err(), "a bare value is not a reference");
    }

    /// v3.0 R14-K: the QA store must never receive a reference written into
    /// config.toml, because at the next start that reference resolves to
    /// nothing and the key is simply gone.
    #[test]
    fn a_temporary_store_refuses_a_key_instead_of_returning_a_dead_reference() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::new()));
        let err = put("model", "sk-live-123").unwrap_err();
        assert!(err.contains("does not survive a restart"), "{err}");
        assert!(resolve("keyring:model").is_err(), "nothing may have been stored");
        // The durable variant is what the real backend does.
        set_store(Arc::new(MemoryStore::durable()));
        assert_eq!(put("model", "sk-live-123").unwrap(), "keyring:model");
        assert_eq!(resolve("keyring:model").unwrap(), "sk-live-123");
    }

    /// And migration refuses as a whole, before it has touched the user's file.
    #[test]
    fn migration_refuses_a_temporary_store_and_leaves_the_file_alone() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::new()));
        let dir = tmpdir("refuse");
        let path = dir.join("config.toml");
        let original = "[model]\napi_key = \"sk-live-123\"\n";
        std::fs::write(&path, original).unwrap();
        let err = migrate_config_file(&path).unwrap_err().to_string();
        assert!(err.contains("does not survive a restart"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "file untouched");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The deadline is a deadline: a read that never answers returns in about
    /// the timeout, with an error a user can act on.
    #[test]
    fn a_bounded_read_gives_up_instead_of_waiting_for_the_os() {
        let started = std::time::Instant::now();
        let err = bounded(Duration::from_millis(120), || {
            std::thread::sleep(Duration::from_secs(5));
            "late-value".to_string()
        })
        .unwrap_err();
        let took = started.elapsed();
        assert!(took < Duration::from_secs(1), "bounded() waited {took:?}");
        assert!(err.contains("did not answer"), "{err}");
        // The late answer is dropped by the channel; there is no way for it to
        // reach a caller after this point.
    }

    /// v3.0 R14-K: the SAVE path has the same failure as the read path. A
    /// keychain that parks on write must not leave the settings pane spinning.
    #[test]
    fn a_bounded_write_gives_up_and_leaves_the_plaintext_to_the_caller() {
        let _guard = serial();
        struct Slow;
        impl SecretStore for Slow {
            fn get(&self, _: &str) -> Result<String, String> {
                Err("no".into())
            }
            fn set(&self, _: &str, _: &str) -> Result<(), String> {
                std::thread::sleep(Duration::from_secs(5));
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn kind(&self) -> &'static str {
                "slow"
            }
        }
        set_store(Arc::new(Slow));
        let started = std::time::Instant::now();
        let err = put_bounded("model", "sk-x", Duration::from_millis(100)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1), "put_bounded waited {:?}", started.elapsed());
        assert!(err.contains("did not answer"), "{err}");
        set_store(Arc::new(MemoryStore::new()));
    }

    /// v3.0 R17-B (resolve): a keychain that never answers degrades inside the
    /// 2 s promise, and the answer that arrives later cannot change the result.
    ///
    /// The cache is the state a late read could flip: populating it after the
    /// timeout would make the NEXT config load report a key the user was told
    /// they did not have. `bounded_resolve` therefore never writes it, and the
    /// late value is thrown away by the dropped channel.
    #[test]
    fn a_bounded_resolve_degrades_in_two_seconds_and_never_caches_the_late_value() {
        let _guard = serial();
        clear_key_cache();
        let (store, done) = SleepyStore::new(Duration::from_secs(6));
        set_store(store);
        let started = std::time::Instant::now();
        let err = bounded_resolve("keyring:model", KEYCHAIN_DEADLINE).unwrap_err();
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "resolve must degrade inside 2 s, waited {took:?}"
        );
        assert!(err.contains("did not answer"), "{err}");
        assert!(
            cached_key("keyring:model").is_none(),
            "a timed-out read must not populate the cache"
        );
        // The late answer arrives and is discarded; the state above is final.
        assert_eq!(done.recv_timeout(Duration::from_secs(8)).expect("the store answers"), "get");
        assert!(
            cached_key("keyring:model").is_none(),
            "a late answer must not flip the state"
        );
        set_store(Arc::new(MemoryStore::new()));
    }

    /// v3.0 R17-B (delete): deleting a keychain entry is never worth a hang.
    ///
    /// The caller's decision (the reference is gone from config.toml) is made
    /// BEFORE the delete runs and must survive the timeout untouched: a stale
    /// entry with no reference is unusable, so a late delete is a harmless side
    /// effect, never a reason to report success or resurrect the reference.
    #[test]
    fn a_bounded_delete_degrades_in_two_seconds_and_keeps_the_callers_decision() {
        let _guard = serial();
        let (store, done) = SleepyStore::new(Duration::from_secs(6));
        set_store(store);
        let dir = tmpdir("delete-slow");
        let path = dir.join("config.toml");
        // What the route has already written: the profile, and its reference,
        // are gone before the keychain is touched.
        let after_removal = "[model]\nprovider = \"deepseek\"\nmodel_name = \"m\"\n";
        std::fs::write(&path, after_removal).unwrap();

        let started = std::time::Instant::now();
        let err = delete_bounded("profile:gone", DELETE_TIMEOUT).unwrap_err();
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "delete must degrade inside 2 s, waited {took:?}"
        );
        assert!(err.contains("did not answer"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            after_removal,
            "the removal is already on disk and must not be rolled back"
        );

        // The late delete lands in the store. It must not rewrite the caller's
        // outcome or the file.
        assert_eq!(done.recv_timeout(Duration::from_secs(8)).expect("the store answers"), "delete");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after_removal);
        set_store(Arc::new(MemoryStore::new()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The bounded wrapper is not a timeout-only path: when the store answers,
    /// the entry really is gone, so a successful delete can be reported as one.
    #[test]
    fn a_bounded_delete_removes_the_entry_when_the_store_answers() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::durable()));
        put("profile:temp", "sk-temp").unwrap();
        assert_eq!(resolve("keyring:profile:temp").unwrap(), "sk-temp");
        delete_bounded("profile:temp", DELETE_TIMEOUT).expect("the store answers");
        assert!(
            resolve("keyring:profile:temp").is_err(),
            "the entry must be gone after a successful delete"
        );
    }

    /// v3.0 R17-B (migrate): a migration that cannot get its key into the
    /// keychain gives up on time, leaves the file byte-identical, and a late
    /// write does not turn the plaintext into a reference behind the user's back.
    ///
    /// The deadline is injected (1.5 s here) so the test does not have to wait
    /// out the human authorization window the production route allows; it is the
    /// same bounded call, not a test-only path.
    #[test]
    fn a_migration_degrades_in_two_seconds_and_leaves_the_file_untouched() {
        let _guard = serial();
        let (store, done) = SleepyStore::new(Duration::from_secs(6));
        set_store(store);
        let dir = tmpdir("migrate-slow");
        let path = dir.join("config.toml");
        let original = "[model]\nprovider = \"deepseek\"\napi_key = \"sk-live-123\"\nmodel_name = \"m\"\n";
        std::fs::write(&path, original).unwrap();

        let started = std::time::Instant::now();
        let err = migrate_config_file_with_timeout(&path, KEYCHAIN_DEADLINE)
            .unwrap_err()
            .to_string();
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "migration must degrade inside 2 s, waited {took:?}"
        );
        assert!(err.contains("could not move the key"), "{err}");
        assert!(err.contains("did not answer"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original,
            "a failed migration must leave the file exactly as it was"
        );
        assert!(
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains(".bak-")),
            "the backup must already exist, so the user still has a file if anything else fails"
        );

        // The late write lands in the store. The file must still hold plaintext
        // and no reference: the timed-out call reported failure and stays failed.
        assert_eq!(done.recv_timeout(Duration::from_secs(8)).expect("the store answers"), "set");
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, original, "a late write must not rewrite the file");
        assert!(!after.contains("api_key_ref"), "{after}");
        set_store(Arc::new(MemoryStore::new()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_line_rewriter_keeps_indentation_and_escapes_correctly() {
        assert_eq!(toml_string("sk-a\"b\\c"), "\"sk-a\\\"b\\\\c\"");
        assert_eq!(toml_value_of("  api_key = \"sk-x\""), Some("sk-x".to_string()));
        assert_eq!(toml_value_of("api_key = \"sk-a\\\"b\""), Some("sk-a\"b".to_string()));
        assert_eq!(toml_value_of("api_key = \"\""), Some(String::new()));
    }
}

#[cfg(test)]
mod p0_v311_tests {
    use super::*;

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close_secrets_{}_{}_{}",
            tag,
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn migrating_a_block_that_already_has_a_reference_keeps_toml_valid() {
        let _guard = serial();
        set_store(Arc::new(MemoryStore::durable()));
        let dir = tmpdir("dup-ref");
        let path = dir.join("config.toml");
        let original = "[model]\nprovider = \"deepseek\"\napi_key = \"sk-dup-1\"\napi_key_ref = \"keyring:model-old\"\nmodel_name = \"m\"\n";
        std::fs::write(&path, original).unwrap();

        let report = migrate_config_file(&path).unwrap();
        assert_eq!(report.moved.len(), 1, "{:?}", report.moved);
        let after = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Value =
            toml::from_str(&after).expect("migrated config must stay valid TOML");
        let model = parsed
            .get("model")
            .and_then(|v| v.as_table())
            .expect("model table");
        assert!(model.contains_key("api_key_ref"), "{after}");
        assert!(!model.contains_key("api_key"), "{after}");
        assert_eq!(after.matches("api_key_ref").count(), 1, "{after}");
        assert!(!after.contains("sk-dup-1"), "{after}");
        let reference = model["api_key_ref"].as_str().expect("string reference");
        assert_eq!(resolve(reference).unwrap(), "sk-dup-1");

        // Second run is a no-op and the file is still parseable.
        let again = migrate_config_file(&path).unwrap();
        assert!(again.is_noop());
        let _: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}