//! v3.0 R13-B — the keychain round trip, end to end on a real config file.
//!
//! The backend is the in-process store (CLOSE_CODE_KEYRING=memory is the same
//! switch the QA harness uses), because a test must never pop a system Keychain
//! prompt. What is real here is everything else: a config.toml on disk, the
//! production \`save\`/\`load\` path, and the production migration.

use std::sync::{Arc, Mutex, MutexGuard};

use close_core::config::Config;
use close_core::secrets::{self, MemoryStore};

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// v3.0 R14-K: these tests exercise the MIGRATION, so the store has to claim
/// persistence (the real backends do). MemoryStore::new() is the QA store, which
/// put() now refuses on purpose; `a_temporary_store_cannot_swallow_a_key` covers
/// that side.
fn fresh_store() {
    secrets::set_store(Arc::new(MemoryStore::durable()));
}

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close_keyring_test_{}_{}_{}",
        tag,
        std::process::id(),
        chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const FAKE_KEY: &str = "sk-r13-fake-0000000000000000";

#[test]
fn saving_a_config_with_a_plaintext_key_puts_it_in_the_keychain_and_leaves_a_reference() {
    let _g = serial();
    fresh_store();
    let dir = tmpdir("save");
    let path = dir.join("config.toml");

    let mut cfg = Config::default();
    let mut model = cfg.model.clone().unwrap_or_default();
    model.api_key = FAKE_KEY.to_string();
    model.base_url = "https://api.deepseek.com/v1".into();
    cfg.model = Some(model);
    cfg.save(&path).unwrap();

    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        !on_disk.contains("sk-r13-fake"),
        "the key must not be written to config.toml:\n{on_disk}"
    );
    assert!(
        on_disk.contains("api_key_ref = \"keyring:model\""),
        "the file must carry a reference instead:\n{on_disk}"
    );
    assert_eq!(secrets::resolve("keyring:model").unwrap(), FAKE_KEY);

    // …and the same value comes back on the next load, through resolve_key_refs.
    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.model.as_ref().unwrap().api_key, FAKE_KEY);
    assert!(loaded.key_errors.is_empty(), "no error when the entry exists: {:?}", loaded.key_errors);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_deleted_keyring_entry_is_a_loud_error_not_a_silent_no_key() {
    let _g = serial();
    fresh_store();
    let dir = tmpdir("deleted");
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        "providers = []\n[model]\nprovider = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\nmodel_name = \"m\"\napi_key_ref = \"keyring:model\"\n\
         \n[kernel]\nmax_tasks = 10\nmem_limit_mb = 64\n\
         \n[runtime]\nlog_level = \"info\"\ncache_dir = \"/tmp/close-cache\"\nworkers = 2\n\
         \n[plugins]\nbuiltin_paths = []\nuser_paths = []\nauto_load = false\n",
    )
    .unwrap();

    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.model.as_ref().unwrap().api_key, "");
    assert_eq!(loaded.key_errors.len(), 1, "one error per unresolved reference: {:?}", loaded.key_errors);
    let msg = &loaded.key_errors[0];
    assert!(msg.contains("keyring:model"), "the entry must be named: {msg}");
    assert!(
        msg.contains("the entry was deleted"),
        "it must say the entry is gone, in words a person reads: {msg}"
    );
    // v3.0 R20: the sentence no longer carries the fix. Six broken keys
    // used to print six copies of "go to Settings → Security", which is
    // what filled the settings page with red prose; the fix is a BUTTON
    // on the row now, and the machine-readable part is in key_slots.
    assert!(
        !msg.contains("Settings -> Security"),
        "the per-slot sentence must not repeat the fix advice: {msg}"
    );
    assert!(
        msg.contains("no plaintext key in the config file"),
        "and that no plaintext key is left to fall back on: {msg}"
    );
    // The STRUCTURED view is what the pane renders: one row per slot,
    // with a state and a reason code it can write once for the list.
    let slot = loaded
        .key_slots
        .iter()
        .find(|s| s.id == "model")
        .expect("the broken slot must be reported");
    assert_eq!(slot.state, "missing", "the row must say the entry is gone");
    assert_eq!(slot.reason, "missing", "and carry the reason code");
    assert_eq!(slot.storage, "keychain", "the key was never on the disk");
    assert!(!loaded.has_usable_provider(), "a missing key is not a usable provider");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_whole_migration_path_never_prints_the_key() {
    let _g = serial();
    fresh_store();
    let dir = tmpdir("quiet");
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "providers = []\n[model]\nprovider = \"deepseek\"\nbase_url = \"https://api.deepseek.com/v1\"\nmodel_name = \"m\"\napi_key = \"{FAKE_KEY}\"\n\
             \n[kernel]\nmax_tasks = 10\nmem_limit_mb = 64\n\
             \n[runtime]\nlog_level = \"info\"\ncache_dir = \"/tmp/close-cache\"\nworkers = 2\n\
             \n[plugins]\nbuiltin_paths = []\nuser_paths = []\nauto_load = false\n\nproviders = []\n"
        ),
    )
    .unwrap();

    let report = secrets::migrate_config_file(&path).unwrap();
    assert_eq!(report.moved.len(), 1);
    for line in &report.lines {
        assert!(!line.contains(FAKE_KEY), "a report line carried the key: {line}");
    }
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.matches("sk-r13-fake").count(),
        0,
        "grep -c sk- must be 0 after migration:\n{text}"
    );
    // The value is retrievable, so nothing was merely deleted.
    assert_eq!(secrets::resolve("keyring:model").unwrap(), FAKE_KEY);
    // The backup keeps the original, and it is the only place the value survives.
    let backup = report.backup.unwrap();
    assert!(std::fs::read_to_string(&backup).unwrap().contains(FAKE_KEY));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_keychain_that_refuses_the_write_leaves_the_plaintext_and_says_so() {
    let _g = serial();
    struct Broken;
    impl secrets::SecretStore for Broken {
        fn get(&self, _: &str) -> Result<String, String> {
            Err("no secret service".into())
        }
        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            Err("no secret service".into())
        }
        fn delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn kind(&self) -> &'static str {
            "broken"
        }
    }
    secrets::set_store(Arc::new(Broken));

    let dir = tmpdir("broken");
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    let mut model = cfg.model.clone().unwrap_or_default();
    model.api_key = FAKE_KEY.to_string();
    cfg.model = Some(model);
    // The save must still succeed — a user without a Secret Service must be able
    // to use the app — and it must say, in an error, that the key stayed put.
    cfg.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(FAKE_KEY), "with no keychain the key cannot be moved:\n{text}");

    let warnings = {
        let mut c = Config::default();
        c.model = Some(close_core::config::ModelConfig {
            api_key: FAKE_KEY.to_string(),
            ..Default::default()
        });
        c.seal_key_refs()
    };
    assert!(
        warnings.iter().any(|w| {
            w.contains("OS keychain unavailable")
                && w.contains("stays in config.toml")
                && w.contains("mode 0600")
        }),
        "level one of the copy: the keychain refused but the key is still in the file: {warnings:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// v5.3.1: a machine with no keychain at all (headless Linux without Secret
/// Service) degrades silently: probe ONCE, keep the plaintext key, return no
/// warning, and never call the backend's set(). This is the sandbox failure
/// where every save logged six DBus ERROR lines and a GUI-only Chinese hint.
#[test]
fn an_absent_keychain_degrades_silently_after_one_probe() {
    let _g = serial();
    struct Absent {
        probes: std::sync::atomic::AtomicUsize,
        writes: std::sync::atomic::AtomicUsize,
    }
    impl secrets::SecretStore for Absent {
        fn get(&self, _: &str) -> Result<String, String> {
            Err("no secret service".into())
        }
        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            self.writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("no secret service".into())
        }
        fn delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn kind(&self) -> &'static str {
            "absent"
        }
        fn available(&self) -> bool {
            self.probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            false
        }
    }
    let store = Arc::new(Absent {
        probes: std::sync::atomic::AtomicUsize::new(0),
        writes: std::sync::atomic::AtomicUsize::new(0),
    });
    secrets::set_store(store.clone());
    let dir = tmpdir("absent");
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    let mut model = cfg.model.clone().unwrap_or_default();
    model.api_key = FAKE_KEY.to_string();
    cfg.model = Some(model);
    let warnings = cfg.save_reporting(&path).expect("save succeeds");
    assert!(warnings.is_empty(), "no warning when the machine has no keychain: {warnings:?}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(FAKE_KEY), "plaintext key stays in config.toml:\n{text}");
    assert!(!text.contains("api_key_ref"), "no dangling reference may be written");
    assert_eq!(
        store.writes.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "an unavailable backend must not be asked to write on every save"
    );
    // A second save reuses the cached probe result (one probe per process).
    let _ = cfg.save_reporting(&path).expect("second save succeeds");
    assert_eq!(
        store.probes.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "capability is probed once and cached"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "plaintext key file must stay 0600");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// v3.0 R14-K: the in-process store must never swallow a key. Before this, a
/// save under CLOSE_CODE_KEYRING=memory wrote api_key_ref into config.toml and
/// the next start had no key at all — a silently lost key.
#[test]
fn a_temporary_store_cannot_swallow_a_key() {
    let _g = serial();
    secrets::set_store(Arc::new(MemoryStore::new()));
    let dir = tmpdir("ephemeral");
    let path = dir.join("config.toml");

    let mut cfg = Config::default();
    let mut model = cfg.model.clone().unwrap_or_default();
    model.api_key = FAKE_KEY.to_string();
    model.base_url = "https://api.deepseek.com/v1".into();
    cfg.model = Some(model);
    cfg.save(&path).unwrap();

    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains(FAKE_KEY), "the key must stay usable:\n{on_disk}");
    assert!(
        !on_disk.contains("api_key_ref"),
        "no dead reference may be written:\n{on_disk}"
    );
    assert!(
        secrets::migrate_config_file(&path).is_err(),
        "migration into a store that dies at exit must be refused"
    );
    std::fs::remove_dir_all(&dir).ok();
}
