//! v5.3.1 — the public dictionary interface.
//!
//! Close Agent ships one built-in language, English, and lets a user replace
//! it with a dictionary of their own language. This suite pins the contract a
//! third-party dictionary has to meet:
//!
//!   1. default: with no dictionary installed the interface is English;
//!   2. coverage: a custom dictionary may define any subset of the keys, and
//!      the merged catalogue still carries every English key;
//!   3. fallback: a key the custom dictionary omits keeps its English text;
//!   4. placeholders: `{name}` is substituted in one safe pass, an unknown
//!      placeholder stays visible and a value is inserted literally;
//!   5. bad dictionaries: each rule violation is refused with a readable
//!      message and the interface stays English.
//!
//! Every non-English string in this file is BUILT AT RUNTIME from code points
//! and written into a temporary directory. Nothing non-English is committed,
//! and the tests never touch the real user configuration folder: they point
//! `CLOSE_CODE_HOME` at a temporary directory for the duration of the run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use close_core::i18n;

/// The built-in English catalogue of the terminal front end.
const BUILTIN_EN: &str = include_str!("../../close-cli/src/i18n/en.json");

/// The store is process-wide (it lives under the config root), so the tests
/// that touch it run one at a time.
fn store_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A temporary configuration root. The real `~/.close-code` folder is never
/// touched: `CLOSE_CODE_HOME` is redirected for the duration of the test.
struct TempHome {
    path: PathBuf,
    saved: Option<std::ffi::OsString>,
}

impl TempHome {
    fn new(label: &str) -> TempHome {
        let mut path = std::env::temp_dir();
        let unique = format!(
            "close-dict-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        path.push(unique);
        std::fs::create_dir_all(&path).expect("the temporary home is created");
        let saved = std::env::var_os("CLOSE_CODE_HOME");
        std::env::set_var("CLOSE_CODE_HOME", &path);
        TempHome { path, saved }
    }

    fn store(&self) -> PathBuf {
        self.path.join("i18n")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        match self.saved.take() {
            Some(value) => std::env::set_var("CLOSE_CODE_HOME", value),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Non-English text, built at runtime so the repository stays ASCII.
fn other_language_text() -> String {
    [0x4F60u32, 0x597Du32, 0x4E16u32, 0x754Cu32]
        .iter()
        .map(|cp| char::from_u32(*cp).expect("a valid scalar value"))
        .collect()
}

/// The English base catalogue as a map.
fn english_base() -> BTreeMap<String, String> {
    i18n::Dictionary::parse(BUILTIN_EN)
        .expect("the built-in English catalogue parses")
        .strings
}

fn write_temp_dictionary(dir: &Path, name: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("the temporary directory is created");
    let path = dir.join(name);
    std::fs::write(&path, body).expect("the dictionary file is written");
    path
}

#[test]
fn the_built_in_language_is_english() {
    let parsed = i18n::Dictionary::parse(BUILTIN_EN).expect("the built-in catalogue parses");
    assert_eq!(parsed.schema, 1);
    assert_eq!(parsed.locale, "en");
    assert_eq!(parsed.fallback, "en");
    assert!(
        BUILTIN_EN.is_ascii(),
        "the built-in English catalogue must be plain ASCII"
    );
    assert!(
        parsed.strings.len() > 50,
        "the built-in catalogue shrank to {} keys",
        parsed.strings.len()
    );
    for (key, value) in &parsed.strings {
        assert!(!key.trim().is_empty(), "an empty key in the catalogue");
        assert!(!value.trim().is_empty(), "{key} has no English text");
        assert_eq!(
            value.matches('{').count(),
            value.matches('}').count(),
            "unbalanced placeholders in {key}"
        );
    }
}

#[test]
fn without_a_dictionary_the_interface_is_english() {
    let _guard = store_lock();
    let home = TempHome::new("default");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let base = english_base();
    let status = i18n::status(base.len());
    assert!(!status.active, "no dictionary may be active");
    assert_eq!(status.source, "builtin");
    assert_eq!(status.name, "English");
    assert_eq!(status.locale, "en");
    assert_eq!(status.keys, base.len());
    assert!(status.error.is_none(), "the built-in path must not report an error");
    assert!(status.installed.is_empty());

    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert_eq!(merged, base, "the effective catalogue is the English one");
    assert!(!status.active);
    assert!(home.store().join("active").exists() == false);
}

#[test]
fn a_custom_dictionary_overlays_english_and_the_missing_keys_fall_back() {
    let _guard = store_lock();
    let home = TempHome::new("overlay");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let base = english_base();
    let sample_key = base
        .keys()
        .next()
        .cloned()
        .expect("the English catalogue has keys");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"fallback\":\"en\",\"strings\":{{\"{sample_key}\":\"{other}\"}}}}"
    );
    let path = write_temp_dictionary(&home.path, "custom.json", &body);

    let imported = i18n::import_file(&path, Some("custom"), true).expect("the dictionary imports");
    assert_eq!(imported.locale, "xx");
    assert_eq!(imported.strings.len(), 1);

    // The imported dictionary is stored in the user configuration folder.
    let stored = home.store().join("custom.json");
    assert!(stored.is_file(), "the dictionary must be stored in the config root");
    assert!(home.store().join("active").is_file(), "the active flag must be written");

    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert!(status.active, "the imported dictionary must be active");
    assert_eq!(status.source, "active");
    assert_eq!(status.name, "Other language");
    assert_eq!(status.locale, "xx");
    assert_eq!(status.keys, 1);
    assert_eq!(
        merged.get(&sample_key).map(String::as_str),
        Some(other.as_str()),
        "the custom text must win for the key it defines"
    );
    // Coverage: every English key survives the merge.
    assert_eq!(merged.len(), base.len(), "the merge must not lose a key");
    for (key, value) in &base {
        if key == &sample_key {
            continue;
        }
        assert_eq!(
            merged.get(key),
            Some(value),
            "{key} must fall back to the English text"
        );
    }

    // Restoring English drops the active flag; the installed file stays.
    i18n::reset().expect("the reset succeeds");
    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert!(!status.active, "the reset must return to the built-in language");
    assert_eq!(merged, base);
    assert!(stored.is_file(), "the installed dictionary must stay installed");
}

#[test]
fn the_environment_override_wins_over_the_active_dictionary() {
    let _guard = store_lock();
    let home = TempHome::new("env");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let base = english_base();
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Env language\",\"strings\":{{\"tui.plan\":\"{other}\"}}}}"
    );
    let path = write_temp_dictionary(&home.path, "env.json", &body);

    let imported = i18n::import_file(&path, Some("env"), true).expect("the dictionary imports");
    assert_eq!(imported.strings.len(), 1);

    let env_body = format!(
        "{{\"schema\":1,\"locale\":\"yy\",\"name\":\"Env override\",\"strings\":{{\"tui.plan\":\"{other}!\"}}}}"
    );
    let env_path = write_temp_dictionary(&home.path, "override.json", &env_body);
    std::env::set_var(i18n::ENV_DICT_FILE, &env_path);

    let status = i18n::status(base.len());
    assert_eq!(status.source, "env", "the environment override wins");
    assert_eq!(status.name, "Env override");

    std::env::remove_var(i18n::ENV_DICT_FILE);
    let status = i18n::status(base.len());
    assert_eq!(status.source, "active", "without the override the active flag wins");
}

#[test]
fn placeholder_substitution_is_one_safe_pass() {
    // A known placeholder is replaced.
    assert_eq!(
        i18n::fill("Ran {cmd}", &[("cmd", "git status")]),
        "Ran git status"
    );
    // An unknown placeholder stays visible instead of vanishing.
    assert_eq!(i18n::fill("Ran {cmd}", &[]), "Ran {cmd}");
    assert_eq!(
        i18n::fill("Ran {cmd} in {dir}", &[("cmd", "ls")]),
        "Ran ls in {dir}"
    );
    // The value is inserted literally: no regular-expression replacement.
    assert_eq!(
        i18n::fill("value $& and $1", &[("x", "ignored")]),
        "value $& and $1"
    );
    assert_eq!(
        i18n::fill("value {x}", &[("x", "$1")]),
        "value $1"
    );
    // An unbalanced brace is left alone.
    assert_eq!(i18n::fill("Ran {cmd", &[("cmd", "ls")]), "Ran {cmd");
    assert_eq!(i18n::fill("Ran }cmd{", &[("cmd", "ls")]), "Ran }cmd{");
    // A substituted value is not scanned again.
    assert_eq!(
        i18n::fill("{a}", &[("a", "{b}"), ("b", "second")]),
        "{b}"
    );
}

#[test]
fn a_custom_dictionary_cannot_break_the_placeholder_contract() {
    let _guard = store_lock();
    let home = TempHome::new("placeholder");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let base = english_base();
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"strings\":{{\"tui.plan\":\"{other} {{n}}\"}}}}"
    );
    let path = write_temp_dictionary(&home.path, "custom.json", &body);
    i18n::import_file(&path, Some("custom"), true).expect("the dictionary imports");

    let (merged, _) = i18n::effective(base, 1);
    let template = merged.get("tui.plan").expect("the key exists");
    assert_eq!(i18n::fill(template, &[("n", "3")]), format!("{other} 3"));
    // A placeholder the product does not supply stays visible.
    assert_eq!(i18n::fill(template, &[]), format!("{other} {{n}}"));
}

#[test]
fn a_bad_dictionary_is_refused_and_the_interface_stays_english() {
    let _guard = store_lock();
    let home = TempHome::new("bad");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let base = english_base();
    let other = other_language_text();
    let cases: Vec<(&str, String)> = vec![
        ("not JSON at all", "this is not json".to_string()),
        (
            "a wrong schema version",
            "{\"schema\":2,\"locale\":\"xx\",\"strings\":{\"a\":\"b\"}}".to_string(),
        ),
        (
            "a missing schema field",
            "{\"locale\":\"xx\",\"strings\":{\"a\":\"b\"}}".to_string(),
        ),
        (
            "a missing strings object",
            "{\"schema\":1,\"locale\":\"xx\"}".to_string(),
        ),
        (
            "an empty strings object",
            "{\"schema\":1,\"locale\":\"xx\",\"strings\":{}}".to_string(),
        ),
        (
            "a non-string value",
            "{\"schema\":1,\"locale\":\"xx\",\"strings\":{\"a\":42}}".to_string(),
        ),
        (
            "an empty value",
            "{\"schema\":1,\"locale\":\"xx\",\"strings\":{\"a\":\"\"}}".to_string(),
        ),
        (
            "a reserved key",
            "{\"schema\":1,\"locale\":\"xx\",\"strings\":{\"__proto__\":\"x\"}}".to_string(),
        ),
    ];

    for (label, body) in &cases {
        let path = write_temp_dictionary(&home.path, "bad.json", body);
        let err = i18n::import_file(&path, Some("bad"), true)
            .err()
            .unwrap_or_else(|| panic!("{label} must be refused"));
        assert!(
            !err.is_empty(),
            "{label} must be refused with a readable message"
        );
        // The interface keeps its English text.
        let (merged, status) = i18n::effective(base.clone(), base.len());
        assert_eq!(merged, base, "{label} must not change the interface");
        assert!(!status.active, "{label} must not activate anything");
        assert!(!home.store().join("active").exists(), "{label} must not write the active flag");
    }

    // A dictionary with a good schema but a broken file is reported, and the
    // interface still works.
    let path = write_temp_dictionary(&home.path, "broken.json", "{\"schema\":1,");
    std::env::set_var(i18n::ENV_DICT_FILE, &path);
    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert_eq!(merged, base, "a broken dictionary must not change the interface");
    assert!(status.error.is_some(), "a broken dictionary must be reported");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    // A good dictionary still works afterwards.
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"strings\":{{\"tui.plan\":\"{other}\"}}}}"
    );
    let path = write_temp_dictionary(&home.path, "good.json", &body);
    i18n::import_file(&path, Some("good"), true).expect("a good dictionary imports");
    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert!(status.active);
    assert_eq!(
        merged.get("tui.plan").map(String::as_str),
        Some(other.as_str())
    );
}

#[test]
fn the_english_catalogue_can_be_exported_and_re_imported() {
    let _guard = store_lock();
    let home = TempHome::new("export");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let exported = i18n::Dictionary::parse(BUILTIN_EN)
        .expect("the built-in catalogue parses")
        .to_json_string();
    let reparsed = i18n::Dictionary::parse(&exported).expect("the export parses again");
    assert_eq!(reparsed.schema, 1);
    assert_eq!(reparsed.locale, "en");
    assert_eq!(reparsed.strings.len(), english_base().len());

    let path = write_temp_dictionary(&home.path, "exported.json", &exported);
    let imported = i18n::import_file(&path, Some("exported"), true).expect("the export imports");
    assert_eq!(imported.strings.len(), english_base().len());

    // Enabling the exported English dictionary changes nothing visible: it is
    // the same text.
    let base = english_base();
    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert!(status.active);
    assert_eq!(merged, base);
}

#[test]
fn the_dictionary_name_and_key_rules_are_enforced() {
    assert!(i18n::validate_name("my-language").is_ok());
    assert!(i18n::validate_name("my_language.json").is_ok());
    assert!(i18n::validate_name("").is_err(), "an empty name is refused");
    assert!(
        i18n::validate_name("../escape").is_err(),
        "a name with a path is refused"
    );
    assert!(
        i18n::validate_name("name with spaces").is_err(),
        "a name with spaces is refused"
    );
    assert!(i18n::validate_key("app.title").is_ok());
    assert!(i18n::validate_key("").is_err(), "an empty key is refused");
    assert!(i18n::validate_key("__proto__").is_err());
    assert!(i18n::validate_key("constructor").is_err());
    assert!(i18n::validate_key("prototype").is_err());
    assert!(i18n::validate_key("bad\nkey").is_err());
}

#[test]
fn an_unreadable_dictionary_is_reported_but_never_fatal() {
    let _guard = store_lock();
    let home = TempHome::new("unreadable");
    std::env::remove_var(i18n::ENV_DICT_FILE);

    let base = english_base();
    let missing = home.path.join("does-not-exist.json");
    std::env::set_var(i18n::ENV_DICT_FILE, &missing);
    let (merged, status) = i18n::effective(base.clone(), base.len());
    assert_eq!(merged, base, "a missing dictionary must not change the interface");
    assert!(status.error.is_some(), "a missing dictionary must be reported");
    std::env::remove_var(i18n::ENV_DICT_FILE);
}