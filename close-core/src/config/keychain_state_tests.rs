use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct HangingStore {
    delay: std::time::Duration,
    calls: AtomicUsize,
}

impl HangingStore {
    fn new(delay: std::time::Duration) -> Arc<Self> {
        Arc::new(Self {
            delay,
            calls: AtomicUsize::new(0),
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl crate::secrets::SecretStore for HangingStore {
    fn get(&self, _id: &str) -> Result<String, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        Ok("sk-from-keychain".to_string())
    }
    fn set(&self, _id: &str, _value: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete(&self, _id: &str) -> Result<(), String> {
        Ok(())
    }
    fn kind(&self) -> &'static str {
        "hanging-keychain"
    }
}

/// The SAME lock the secrets tests take: both modules replace the one
/// process-global store, so two mutexes would guard nothing.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    crate::secrets::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "close_cfg_key_{}_{}_{}",
        tag,
        std::process::id(),
        chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A config.toml that PARSES: Config has required sections (kernel, runtime,
/// plugins), and a test fixture that omits them tests the parser, not the
/// keychain.
fn write_cfg(d: &std::path::Path, key_line: &str) -> std::path::PathBuf {
    let p = d.join("config.toml");
    let body = format!(
        "providers = []\n[model]\nprovider = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\nmodel_name = \"m\"\n{key_line}\n[kernel]\nmax_tasks = 10\nmem_limit_mb = 64\n[runtime]\nlog_level = \"info\"\ncache_dir = \"/tmp/close-cache\"\nworkers = 2\n[plugins]\nbuiltin_paths = []\nuser_paths = []\nauto_load = false\n"
    );
    std::fs::write(&p, body).unwrap();
    p
}

fn config_with_ref(d: &std::path::Path) -> std::path::PathBuf {
    write_cfg(d, "api_key_ref = \"keyring:model\"")
}

fn restore() {
    crate::secrets::set_store(Arc::new(crate::secrets::MemoryStore::new()));
    set_key_state(KeyState::Ready);
}

/// The P0 itself: a config whose only key is a reference must load without
/// asking the OS anything.
#[test]
fn startup_does_not_touch_the_keychain() {
    let _guard = serial();
    let store = HangingStore::new(std::time::Duration::from_secs(2));
    crate::secrets::set_store(store.clone());
    let d = dir("startup");
    let p = config_with_ref(&d);
    defer_key_resolution();
    let t0 = std::time::Instant::now();
    let cfg = Config::load(&p).unwrap();
    let took = t0.elapsed();
    assert!(
        took < std::time::Duration::from_millis(500),
        "startup waited {took:?} on the keychain"
    );
    assert_eq!(
        store.calls(),
        0,
        "the startup path must not call the keychain at all"
    );
    assert_eq!(key_state(), KeyState::Deferred);
    assert!(cfg.model.as_ref().unwrap().api_key.is_empty());
    restore();
    std::fs::remove_dir_all(&d).ok();
}

/// State P: the key is in the file. The keychain may hang forever and the
/// model is still usable — this is the state that must never regress.
#[test]
fn a_plaintext_key_is_usable_while_the_keychain_hangs() {
    let _guard = serial();
    let store = HangingStore::new(std::time::Duration::from_secs(2));
    crate::secrets::set_store(store.clone());
    let d = dir("plain");
    let p = write_cfg(&d, "api_key = \"sk-plain\"");
    defer_key_resolution();
    let t0 = std::time::Instant::now();
    let cfg = Config::load(&p).unwrap();
    assert!(t0.elapsed() < std::time::Duration::from_millis(500));
    assert_eq!(store.calls(), 0);
    assert_eq!(cfg.model.as_ref().unwrap().api_key, "sk-plain");
    assert!(cfg.has_usable_provider(), "State P must be usable");
    // A prewarm with no references is instant and equally keychain-free.
    let report = prewarm_path_with_timeout(&p, std::time::Duration::from_millis(50));
    assert!(report.is_ready());
    assert_eq!(report.references, 0);
    assert_eq!(store.calls(), 0);
    restore();
    std::fs::remove_dir_all(&d).ok();
}

/// State M with a locked keychain: the prewarm gives up on time, and the
/// answer that arrives later must not flip anything.
#[test]
fn a_late_keychain_answer_does_not_flip_the_state() {
    let _guard = serial();
    let store = HangingStore::new(std::time::Duration::from_millis(400));
    crate::secrets::set_store(store.clone());
    let d = dir("late");
    let p = config_with_ref(&d);
    defer_key_resolution();
    let t0 = std::time::Instant::now();
    let report = prewarm_path_with_timeout(&p, std::time::Duration::from_millis(80));
    let took = t0.elapsed();
    assert!(
        took < std::time::Duration::from_secs(1),
        "bounded prewarm waited {took:?}"
    );
    assert_eq!(report.state, KeyState::Unavailable);
    assert_eq!(report.resolved, 0);
    // Let the late answer arrive and be discarded by the closed channel.
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert_eq!(
        key_state(),
        KeyState::Unavailable,
        "a late answer must not flip the state"
    );
    let before = store.calls();
    let cfg = Config::load(&p).unwrap();
    assert!(
        cfg.model.as_ref().unwrap().api_key.is_empty(),
        "no key may appear from a late answer"
    );
    assert_eq!(
        store.calls(),
        before,
        "Unavailable must not retry the OS on every read"
    );
    // v3.0 R20: the pane gets ONE short sentence per broken slot (no
    // repeated fix advice) plus the structured row it renders.
    assert!(
        cfg.key_errors
            .iter()
            .any(|e| e.contains("keychain") && !e.contains("Settings -> Security")),
        "the settings pane must get the level-two sentence: {:?}",
        cfg.key_errors
    );
    assert!(
        cfg.key_slots
            .iter()
            .any(|s| s.id == "model" && s.state == "unauthorized"),
        "and the structured row the pane renders: {:?}",
        cfg.key_slots
    );
    // last_load_error is a PROCESS-GLOBAL "the last bad config" slot that
    // other tests in this process write too, so it cannot be asserted from a
    // parallel test. What the settings pane renders is key_errors above;
    // prewarm sets the same sentence on last_load_error as well.
    restore();
    std::fs::remove_dir_all(&d).ok();
}

/// State M after the user unlocks: one retry, and the very first load
/// afterwards carries the key (the "first request succeeds" criterion).
#[test]
fn after_the_keychain_answers_the_first_load_has_the_key() {
    let _guard = serial();
    crate::secrets::set_store(Arc::new(crate::secrets::MemoryStore::durable()));
    crate::secrets::put("model", "sk-real-key").unwrap();
    let d = dir("ready");
    let p = config_with_ref(&d);
    defer_key_resolution();
    assert!(
        Config::load(&p)
            .unwrap()
            .model
            .as_ref()
            .unwrap()
            .api_key
            .is_empty(),
        "a deferred load has no key yet"
    );
    let report = prewarm_path_with_timeout(&p, std::time::Duration::from_secs(1));
    assert!(report.is_ready(), "{:?}", report.failures);
    assert_eq!(report.references, 1);
    assert_eq!(report.resolved, 1);
    let cfg = Config::load(&p).unwrap();
    assert_eq!(
        cfg.model.as_ref().unwrap().api_key,
        "sk-real-key",
        "the first request after unlocking must carry the key"
    );
    assert!(cfg.has_usable_provider());
    assert_eq!(key_state(), KeyState::Ready);
    restore();
    std::fs::remove_dir_all(&d).ok();
}

/// v3.0 R17-D: the prewarm's timeout is ONE budget for the whole list.
///
/// The boot path used to spend the deadline per reference: five keys could
/// hold the launch — and the retry button could hold its request — for five
/// times as long as the caller asked. With a 300 ms budget and two
/// references, the second read must not get a fresh 300 ms.
#[test]
fn the_prewarm_budget_is_total_not_per_reference() {
    let _guard = serial();
    let d = dir("budget");
    let p = d.join("config.toml");
    let body = "providers = []\n[model]\nprovider = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\nmodel_name = \"m\"\napi_key_ref = \"keyring:model\"\n[[profiles]]\nname = \"work\"\nbase_url = \"https://example.com/v1\"\nmodel = \"m2\"\napi_key_ref = \"keyring:profile:work\"\n[kernel]\nmax_tasks = 10\nmem_limit_mb = 64\n[runtime]\nlog_level = \"info\"\ncache_dir = \"/tmp/close-cache\"\nworkers = 2\n[plugins]\nbuiltin_paths = []\nuser_paths = []\nauto_load = false\n";
    std::fs::write(&p, body).unwrap();
    let (store, _done) = crate::secrets::SleepyStore::new(std::time::Duration::from_millis(400));
    crate::secrets::set_store(store);
    defer_key_resolution();
    let t0 = std::time::Instant::now();
    let report = prewarm_path_with_timeout(&p, std::time::Duration::from_millis(300));
    let took = t0.elapsed();
    assert_eq!(report.references, 2, "{:?}", report.failures);
    assert_eq!(
        report.resolved, 0,
        "a 400 ms store cannot answer inside 300 ms"
    );
    assert_eq!(report.failures.len(), 2);
    assert!(
        took < std::time::Duration::from_millis(600),
        "a per-reference budget would take >= 600 ms here; took {took:?}"
    );
    restore();
    std::fs::remove_dir_all(&d).ok();
}

/// v3.0.7: a slot the budget never reached says it was never tried.
///
/// The user’s screenshot quoted ONE real 1499ms and then four "0ms": with
/// a shared budget the first entry spends it, and the loop then handed the
/// rest a 0 ms deadline — a sentence about the loop, not about the OS. A
/// slot that was never attempted must not describe the keychain at all.
#[test]
fn a_slot_the_budget_never_reached_is_reported_as_not_tried() {
    let _guard = serial();
    let d = dir("budget-say");
    let p = d.join("config.toml");
    let body = "providers = []\n[model]\nprovider = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\nmodel_name = \"m\"\napi_key_ref = \"keyring:model\"\n[[profiles]]\nname = \"work\"\nbase_url = \"https://example.com/v1\"\nmodel = \"m2\"\napi_key_ref = \"keyring:profile:work\"\n[[profiles]]\nname = \"home\"\nbase_url = \"https://example.org/v1\"\nmodel = \"m3\"\napi_key_ref = \"keyring:profile:home\"\n[kernel]\nmax_tasks = 10\nmem_limit_mb = 64\n[runtime]\nlog_level = \"info\"\ncache_dir = \"/tmp/close-cache\"\nworkers = 2\n[plugins]\nbuiltin_paths = []\nuser_paths = []\nauto_load = false\n";
    std::fs::write(&p, body).unwrap();
    let (store, _done) = crate::secrets::SleepyStore::new(std::time::Duration::from_millis(400));
    crate::secrets::set_store(store);
    defer_key_resolution();
    let report = prewarm_path_with_timeout(&p, std::time::Duration::from_millis(300));
    assert_eq!(report.references, 3, "{:?}", report.failures);
    assert_eq!(
        report.resolved, 0,
        "a 400 ms store cannot answer inside 300 ms"
    );
    assert_eq!(report.failures.len(), 3);
    // The FIRST one really was tried and really did not answer.
    assert!(
        report.failures[0].contains(crate::secrets::UNAUTHORIZED_MARKER),
        "the first slot was tried: {:?}",
        report.failures
    );
    // The rest never got their turn, and say exactly that.
    for f in &report.failures[1..] {
        assert!(
            f.contains(crate::secrets::BUDGET_MARKER),
            "a slot that was never tried must say so, not blame the keychain: {f}"
        );
    }
    // And no sentence carries deadline arithmetic.
    for f in &report.failures {
        for bad in ["0ms", "within 0", "1499ms"] {
            assert!(!f.contains(bad), "the report must not leak {bad}: {f}");
        }
    }
    restore();
    std::fs::remove_dir_all(&d).ok();
}

/// v3.0 R17-B (put, through Config::save — the R16 finding): a keychain that
/// never answers must not fail the save, and must not spin for 20 s either.
///
/// The save SUCCEEDS with the key left in the file as plaintext — the only
/// honest outcome — and the warning that says so is returned, so the pane can
/// tell the user instead of leaving a refused keychain looking saved. The late
/// write that lands after the deadline must not turn the file into a
/// reference: the timed-out call reported fallback and stays fallback.
#[test]
fn a_config_save_survives_a_hanging_keychain_and_keeps_the_plaintext() {
    let _guard = serial();
    let (store, done) = crate::secrets::SleepyStore::new(std::time::Duration::from_secs(6));
    crate::secrets::set_store(store);
    let d = dir("save-slow");
    let p = write_cfg(&d, "api_key = \"sk-live-123\"");
    let cfg = Config::load(&p).expect("the fixture loads");
    let out = d.join("saved.toml");

    let t0 = std::time::Instant::now();
    let warnings = cfg
        .save_reporting(&out)
        .expect("the save must still succeed");
    let took = t0.elapsed();
    assert!(
        took < std::time::Duration::from_secs(2),
        "the save must degrade inside 2 s, waited {took:?}"
    );

    let raw = std::fs::read_to_string(&out).unwrap();
    assert!(
        raw.contains("sk-live-123"),
        "the key must still be in the file: {raw}"
    );
    assert!(
        !raw.contains("api_key_ref"),
        "no reference may be written for a key the store never took: {raw}"
    );
    assert!(
        warnings.iter().any(|w| {
            w.contains("OS keychain unavailable")
                && w.contains("stays in config.toml")
                && w.contains("mode 0600")
        }),
        "the caller must get the sentence the pane shows: {warnings:?}"
    );
    assert_eq!(
        cfg.model.as_ref().unwrap().api_key,
        "sk-live-123",
        "the in-memory value is never cleared on failure"
    );

    // The late write lands in the store; the file must be unchanged.
    assert_eq!(
        done.recv_timeout(std::time::Duration::from_secs(8))
            .expect("the store answers"),
        "set"
    );
    let after = std::fs::read_to_string(&out).unwrap();
    assert!(
        after.contains("sk-live-123") && !after.contains("api_key_ref"),
        "a late write must not rewrite the file: {after}"
    );
    restore();
    std::fs::remove_dir_all(&d).ok();
}
