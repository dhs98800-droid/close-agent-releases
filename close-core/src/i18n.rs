//! User-replaceable language dictionaries (schema v1).
//!
//! Close Agent ships exactly one built-in language: English. The English
//! dictionaries of the GUI and of the terminal front end are plain JSON files
//! in the repository. A third party can replace them with a dictionary of
//! their own language that uses the same schema:
//!
//! ```json
//! {
//!   "schema": 1,
//!   "locale": "xx",
//!   "name": "My language",
//!   "fallback": "en",
//!   "strings": { "key": "text with {placeholder}" }
//! }
//! ```
//!
//! This module owns the shared contract between the CLI/TUI and the GUI:
//! parsing and validating a dictionary, the on-disk store under
//! `<config root>/i18n/`, activation (by file name), the `CLOSE_I18N_FILE`
//! environment override, and safe `{placeholder}` substitution. Both front
//! ends merge a custom dictionary over their built-in English strings, so any
//! key the custom dictionary omits falls back to English.
//!
//! Resolution order (highest first):
//!   1. `CLOSE_I18N_FILE` — path to a dictionary JSON file (per process);
//!   2. `<config root>/i18n/active` — the dictionary imported and enabled
//!      through `close lang use`, `/language`, or the GUI settings;
//!   3. built-in English.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Schema version understood by this build. A dictionary with any other
/// `schema` value is rejected with a readable error.
pub const SCHEMA_VERSION: u32 = 1;
/// Environment variable naming a dictionary file to use for this process.
pub const ENV_DICT_FILE: &str = "CLOSE_I18N_FILE";
/// Subdirectory of the config root that holds dictionaries and the active flag.
pub const I18N_SUBDIR: &str = "i18n";
const ACTIVE_FILE: &str = "active";
const MAX_DICT_BYTES: usize = 4 * 1024 * 1024;
const MAX_KEYS: usize = 50_000;
const MAX_KEY_LEN: usize = 128;
const MAX_VALUE_BYTES: usize = 16 * 1024;

/// One parsed dictionary file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dictionary {
    pub schema: u32,
    pub locale: String,
    pub name: String,
    pub fallback: String,
    pub strings: BTreeMap<String, String>,
}

/// One dictionary installed in the user store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub locale: String,
    pub keys: usize,
    pub file: String,
}

/// A custom dictionary resolved from the environment or the active flag.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub dictionary: Dictionary,
    /// `env` or `active`.
    pub source: String,
    pub path: PathBuf,
}

/// What both front ends show for "current dictionary".
#[derive(Debug, Clone)]
pub struct DictionaryStatus {
    pub active: bool,
    pub source: String,
    pub name: String,
    pub locale: String,
    pub path: Option<String>,
    pub keys: usize,
    pub dir: String,
    pub error: Option<String>,
    pub installed: Vec<Installed>,
}

impl Dictionary {
    /// Parse and validate a dictionary from raw JSON text.
    pub fn parse(raw: &str) -> Result<Dictionary, String> {
        if raw.len() > MAX_DICT_BYTES {
            return Err(format!(
                "dictionary is too large ({} bytes; limit {MAX_DICT_BYTES})",
                raw.len()
            ));
        }
        let value: Value = serde_json::from_str(raw)
            .map_err(|e| format!("dictionary is not valid JSON: {e}"))?;
        Dictionary::from_value(&value)
    }

    /// Validate a parsed JSON value.
    pub fn from_value(value: &Value) -> Result<Dictionary, String> {
        let obj = value
            .as_object()
            .ok_or_else(|| "dictionary root must be a JSON object".to_string())?;
        let schema = obj
            .get("schema")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "dictionary is missing an integer \"schema\" field".to_string())?;
        if schema != u64::from(SCHEMA_VERSION) {
            return Err(format!(
                "unsupported dictionary schema {schema} (this build understands schema {SCHEMA_VERSION})"
            ));
        }
        let optional_str = |key: &str, default: &str| -> Result<String, String> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(default.to_string()),
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        Ok(default.to_string())
                    } else if trimmed.chars().count() > 80 {
                        Err(format!("dictionary \"{key}\" is too long (max 80 characters)"))
                    } else {
                        Ok(trimmed.to_string())
                    }
                }
                Some(_) => Err(format!("dictionary \"{key}\" must be a string")),
            }
        };
        let locale = optional_str("locale", "custom")?;
        let name = optional_str("name", "Custom dictionary")?;
        let fallback = optional_str("fallback", "en")?;
        let strings_value = obj
            .get("strings")
            .ok_or_else(|| "dictionary is missing a \"strings\" object".to_string())?;
        let strings_obj = strings_value
            .as_object()
            .ok_or_else(|| "dictionary \"strings\" must be a JSON object".to_string())?;
        if strings_obj.len() > MAX_KEYS {
            return Err(format!(
                "dictionary has {} keys (limit {MAX_KEYS})",
                strings_obj.len()
            ));
        }
        let mut strings = BTreeMap::new();
        for (key, val) in strings_obj {
            validate_key(key)?;
            let Some(text) = val.as_str() else {
                return Err(format!("dictionary value for key \"{key}\" must be a string"));
            };
            if text.is_empty() {
                return Err(format!("dictionary value for key \"{key}\" is empty"));
            }
            if text.len() > MAX_VALUE_BYTES {
                return Err(format!(
                    "dictionary value for key \"{key}\" is too large (limit {MAX_VALUE_BYTES} bytes)"
                ));
            }
            strings.insert(key.clone(), text.to_string());
        }
        if strings.is_empty() {
            return Err("dictionary \"strings\" is empty".to_string());
        }
        Ok(Dictionary {
            schema: SCHEMA_VERSION,
            locale,
            name,
            fallback,
            strings,
        })
    }

    /// Serialize in the canonical pretty form written to the store / export.
    pub fn to_json_string(&self) -> String {
        let mut strings = serde_json::Map::new();
        for (k, v) in &self.strings {
            strings.insert(k.clone(), Value::String(v.clone()));
        }
        let root = serde_json::json!({
            "schema": self.schema,
            "locale": self.locale,
            "name": self.name,
            "fallback": self.fallback,
            "strings": Value::Object(strings),
        });
        let mut out = serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string());
        out.push('\n');
        out
    }

    /// Merge this dictionary over a base map. Keys absent from the custom
    /// dictionary keep their base (English) value.
    pub fn overlay(&self, base: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut out = base.clone();
        for (k, v) in &self.strings {
            out.insert(k.clone(), v.clone());
        }
        out
    }
}

/// Keys end up as JavaScript object properties in the GUI, so reject the
/// prototype-polluting names and anything that is not a short plain string.
pub fn validate_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("dictionary contains an empty key".to_string());
    }
    if key.len() > MAX_KEY_LEN {
        return Err(format!("dictionary key is too long (max {MAX_KEY_LEN} bytes): {key:.32}..."));
    }
    if key.chars().any(|c| c.is_control()) {
        return Err(format!("dictionary key contains a control character: {key:?}"));
    }
    if matches!(key, "__proto__" | "constructor" | "prototype") {
        return Err(format!("dictionary key \"{key}\" is reserved"));
    }
    Ok(())
}

/// Validate a dictionary name (the file stem under the i18n store). A trailing
/// `.json` is accepted and stripped. Returns the normalized stem.
pub fn validate_name(name: &str) -> Result<String, String> {
    let raw = name.trim();
    let stem = raw.strip_suffix(".json").unwrap_or(raw);
    if stem.is_empty() || stem.len() > 64 {
        return Err("dictionary name must be 1-64 characters".to_string());
    }
    if stem.starts_with('.') {
        return Err("dictionary name must not start with a dot".to_string());
    }
    if !stem
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(
            "dictionary name may contain only ASCII letters, digits, '-', '_' and '.'".to_string(),
        );
    }
    Ok(stem.to_string())
}

/// The user dictionary store: `<config root>/i18n`.
pub fn store_dir() -> PathBuf {
    crate::paths::config_root().join(I18N_SUBDIR)
}

fn store_dir_in(dir: &Path) -> &Path {
    dir
}

/// Read and validate a dictionary file from disk.
pub fn read_dictionary(path: &Path) -> Result<Dictionary, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot read dictionary {}: {e}", path.display()))?;
    if meta.len() as usize > MAX_DICT_BYTES {
        return Err(format!(
            "dictionary {} is too large ({} bytes; limit {MAX_DICT_BYTES})",
            path.display(),
            meta.len()
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read dictionary {}: {e}", path.display()))?;
    Dictionary::parse(&raw)
}

fn write_active_in(dir: &Path, name: &str) -> Result<(), String> {
    let stem = validate_name(name)?;
    let path = dir.join(format!("{stem}.json"));
    if !path.is_file() {
        return Err(format!("no installed dictionary named \"{stem}\""));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    std::fs::write(dir.join(ACTIVE_FILE), format!("{stem}\n"))
        .map_err(|e| format!("cannot write active dictionary flag: {e}"))
}

fn clear_active_in(dir: &Path) -> Result<(), String> {
    let flag = dir.join(ACTIVE_FILE);
    match std::fs::remove_file(&flag) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot clear active dictionary flag: {e}")),
    }
}

fn active_name_in(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join(ACTIVE_FILE)).ok()?;
    validate_name(raw.trim()).ok()
}

fn import_json_in(
    dir: &Path,
    raw: &str,
    name: &str,
    activate: bool,
) -> Result<Dictionary, String> {
    let dict = Dictionary::parse(raw)?;
    let stem = validate_name(name)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    std::fs::write(dir.join(format!("{stem}.json")), dict.to_json_string())
        .map_err(|e| format!("cannot write dictionary {stem}: {e}"))?;
    if activate {
        write_active_in(dir, &stem)?;
    }
    Ok(dict)
}

fn import_file_in(
    dir: &Path,
    src: &Path,
    name: Option<&str>,
    activate: bool,
) -> Result<Dictionary, String> {
    let meta = std::fs::metadata(src)
        .map_err(|e| format!("cannot read dictionary {}: {e}", src.display()))?;
    if meta.len() as usize > MAX_DICT_BYTES {
        return Err(format!(
            "dictionary {} is too large ({} bytes; limit {MAX_DICT_BYTES})",
            src.display(),
            meta.len()
        ));
    }
    let raw = std::fs::read_to_string(src)
        .map_err(|e| format!("cannot read dictionary {}: {e}", src.display()))?;
    let fallback_stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dictionary");
    let use_name = name.filter(|n| !n.trim().is_empty()).unwrap_or(fallback_stem);
    import_json_in(dir, &raw, use_name, activate)
}

fn list_in(dir: &Path) -> Vec<Installed> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if file == ACTIVE_FILE || !file.ends_with(".json") {
            continue;
        }
        let Some(stem) = file.strip_suffix(".json") else {
            continue;
        };
        let Ok(dict) = read_dictionary(&path) else {
            continue;
        };
        out.push(Installed {
            name: dict.name,
            locale: dict.locale,
            keys: dict.strings.len(),
            file: file.to_string(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn resolve_in(dir: &Path, env_path: Option<&str>) -> Result<Option<Resolved>, String> {
    if let Some(raw) = env_path.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(raw);
        let dict = read_dictionary(&path)
            .map_err(|e| format!("{ENV_DICT_FILE}: {e}"))?;
        return Ok(Some(Resolved {
            dictionary: dict,
            source: "env".to_string(),
            path,
        }));
    }
    let Some(name) = active_name_in(dir) else {
        return Ok(None);
    };
    let path = dir.join(format!("{name}.json"));
    let dict = read_dictionary(&path)
        .map_err(|e| format!("active dictionary \"{name}\": {e}"))?;
    Ok(Some(Resolved {
        dictionary: dict,
        source: "active".to_string(),
        path,
    }))
}

/// Import a dictionary from raw JSON text into the user store. When
/// `activate` is true the dictionary becomes the active one.
pub fn import_json(name: &str, raw: &str, activate: bool) -> Result<Dictionary, String> {
    import_json_in(&store_dir(), raw, name, activate)
}

/// Import a dictionary file from disk into the user store.
pub fn import_file(src: &Path, name: Option<&str>, activate: bool) -> Result<Dictionary, String> {
    import_file_in(&store_dir(), src, name, activate)
}

/// The stored stem of an installed dictionary, matched either by its stored
/// file name or by the display name the dictionary carries in its `name`
/// field. Returns `None` when nothing matches.
fn installed_stem(dir: &Path, spec: &str) -> Option<String> {
    if dir.join(format!("{spec}.json")).is_file() {
        return Some(spec.to_string());
    }
    list_in(dir)
        .into_iter()
        .find(|item| item.name == spec)
        .map(|item| item.file.strip_suffix(".json").unwrap_or(&item.file).to_string())
}

/// Enable an installed dictionary by stored name or by display name.
pub fn activate(name: &str) -> Result<(), String> {
    let dir = store_dir();
    let trimmed = name.trim();
    match installed_stem(&dir, trimmed) {
        Some(stem) => write_active_in(&dir, &stem),
        None => Err(format!("no installed dictionary named \"{trimmed}\"")),
    }
}

/// Enable a dictionary by name if installed, otherwise import the file at that
/// path and enable it. Used by CLI/TUI "use".
pub fn use_name_or_file(spec: &str) -> Result<String, String> {
    let dir = store_dir();
    let trimmed = spec.trim();
    let candidate_path = PathBuf::from(trimmed);
    if candidate_path.is_file() {
        let dict = import_file_in(&dir, &candidate_path, None, true)?;
        return Ok(dict.name);
    }
    let stem = validate_name(trimmed)?;
    match installed_stem(&dir, &stem) {
        Some(found) => {
            write_active_in(&dir, &found)?;
            Ok(found)
        }
        None => {
            let _ = stem;
            Err(format!("no installed dictionary named \"{trimmed}\""))
        }
    }
}

/// Return to built-in English (drops the active flag; installed files stay so
/// they can be re-enabled with one command).
pub fn reset() -> Result<(), String> {
    clear_active_in(&store_dir())
}

/// Installed dictionaries in the user store, sorted by name.
pub fn list() -> Vec<Installed> {
    list_in(&store_dir())
}

/// Resolve the active custom dictionary using the real environment.
pub fn resolve() -> Result<Option<Resolved>, String> {
    let env = std::env::var(ENV_DICT_FILE).ok();
    resolve_in(&store_dir(), env.as_deref())
}

/// Human-readable status for `close lang status`, `/language` and the GUI.
pub fn status(fallback_keys: usize) -> DictionaryStatus {
    let dir = store_dir();
    let installed = list_in(&dir);
    let env = std::env::var(ENV_DICT_FILE).ok();
    match resolve_in(&dir, env.as_deref()) {
        Ok(Some(resolved)) => DictionaryStatus {
            active: true,
            source: resolved.source,
            name: resolved.dictionary.name.clone(),
            locale: resolved.dictionary.locale.clone(),
            path: Some(resolved.path.display().to_string()),
            keys: resolved.dictionary.strings.len(),
            dir: dir.display().to_string(),
            error: None,
            installed,
        },
        Ok(None) => DictionaryStatus {
            active: false,
            source: "builtin".to_string(),
            name: "English".to_string(),
            locale: "en".to_string(),
            path: None,
            keys: fallback_keys,
            dir: dir.display().to_string(),
            error: None,
            installed,
        },
        Err(err) => DictionaryStatus {
            active: false,
            source: "builtin".to_string(),
            name: "English".to_string(),
            locale: "en".to_string(),
            path: None,
            keys: fallback_keys,
            dir: dir.display().to_string(),
            error: Some(err),
            installed,
        },
    }
}

/// Built-in strings with the active custom dictionary overlaid (if any), plus
/// the status of that resolution. An invalid or missing custom dictionary is
/// never fatal: English is returned and the problem is reported in
/// `status.error`.
pub fn effective(
    base: BTreeMap<String, String>,
    fallback_keys: usize,
) -> (BTreeMap<String, String>, DictionaryStatus) {
    let status = status(fallback_keys);
    match resolve() {
        Ok(Some(resolved)) => (resolved.dictionary.overlay(&base), status),
        _ => (base, status),
    }
}

/// Fill `{name}` placeholders in one pass. Unknown placeholders stay visible
/// so a missing variable can never silently vanish.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        match vars.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close-i18n-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn non_ascii_word() -> String {
        // Built at runtime so the repository source stays ASCII-only.
        let chars = [0x4F60u32, 0x597Du32];
        chars
            .iter()
            .map(|c| char::from_u32(*c).expect("valid scalar"))
            .collect()
    }

    #[test]
    fn parse_accepts_minimal_and_full_dictionaries() {
        let minimal = r#"{"schema":1,"strings":{"greeting":"Hello"}}"#;
        let dict = Dictionary::parse(minimal).expect("minimal parses");
        assert_eq!(dict.locale, "custom");
        assert_eq!(dict.name, "Custom dictionary");
        assert_eq!(dict.fallback, "en");
        assert_eq!(dict.strings.get("greeting").map(String::as_str), Some("Hello"));

        let full = format!(
            r#"{{"schema":1,"locale":"xx","name":"Test","fallback":"en","strings":{{"greeting":"Hello {{name}}"}}}}"#
        );
        let dict = Dictionary::parse(&full).expect("full parses");
        assert_eq!(dict.locale, "xx");
        assert_eq!(dict.strings.len(), 1);
    }

    #[test]
    fn parse_rejects_invalid_dictionaries_with_readable_errors() {
        let cases = [
            ("not json", "not valid JSON"),
            ("[]", "root must be a JSON object"),
            (r#"{"strings":{"a":"b"}}"#, "schema"),
            (r#"{"schema":2,"strings":{"a":"b"}}"#, "unsupported dictionary schema"),
            (r#"{"schema":1}"#, "strings"),
            (r#"{"schema":1,"strings":[]}"#, "must be a JSON object"),
            (r#"{"schema":1,"strings":{"a":1}}"#, "must be a string"),
            (r#"{"schema":1,"strings":{"a":""}}"#, "empty"),
            (r#"{"schema":1,"strings":{"__proto__":"x"}}"#, "reserved"),
            (r#"{"schema":1,"strings":{}}"#, "is empty"),
        ];
        for (raw, needle) in cases {
            let err = Dictionary::parse(raw).expect_err(&format!("must reject {raw}"));
            assert!(err.contains(needle), "error for {raw} was {err:?}, expected {needle:?}");
        }
    }

    #[test]
    fn overlay_keeps_english_for_missing_keys() {
        let mut base = BTreeMap::new();
        base.insert("a".to_string(), "Alpha".to_string());
        base.insert("b".to_string(), "Beta".to_string());
        let custom = Dictionary::parse(&format!(
            r#"{{"schema":1,"locale":"xx","strings":{{"a":"{}"}}}}"#,
            non_ascii_word()
        ))
        .expect("custom parses");
        let merged = custom.overlay(&base);
        assert_eq!(merged.get("a").map(String::as_str), Some(non_ascii_word().as_str()));
        assert_eq!(merged.get("b").map(String::as_str), Some("Beta"));
    }

    #[test]
    fn import_activate_resolve_reset_round_trip() {
        let dir = tmpdir("store");
        let raw = r#"{"schema":1,"locale":"xx","name":"Custom","strings":{"greeting":"Hello {name}"}}"#;
        let dict = import_json_in(&dir, raw, "custom", true).expect("import");
        assert_eq!(dict.strings.len(), 1);
        assert!(dir.join("custom.json").is_file());
        assert_eq!(active_name_in(&dir).as_deref(), Some("custom"));
        let resolved = resolve_in(&dir, None).expect("resolve").expect("some");
        assert_eq!(resolved.source, "active");
        assert_eq!(resolved.dictionary.strings.get("greeting").map(String::as_str), Some("Hello {name}"));
        let listed = list_in(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Custom");
        assert_eq!(listed[0].locale, "xx");
        assert_eq!(listed[0].keys, 1);

        // Environment override wins over the active flag.
        let alt = dir.join("alt-src.json");
        std::fs::write(&alt, r#"{"schema":1,"locale":"yy","strings":{"greeting":"Hi"}}"#).expect("write alt");
        let env_resolved = resolve_in(&dir, Some(alt.to_str().unwrap())).expect("env resolve").expect("some");
        assert_eq!(env_resolved.source, "env");
        assert_eq!(env_resolved.dictionary.locale, "yy");

        clear_active_in(&dir).expect("clear");
        assert!(active_name_in(&dir).is_none());
        assert!(resolve_in(&dir, None).expect("resolve").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_import_does_not_write_a_dictionary() {
        let dir = tmpdir("invalid");
        let err = import_json_in(&dir, r#"{"schema":1,"strings":{"a":7}}"#, "bad", true)
            .expect_err("must reject");
        assert!(err.contains("must be a string"), "{err}");
        assert!(!dir.join("bad.json").exists());
        assert!(active_name_in(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dictionary_names_reject_traversal_and_odd_characters() {
        assert_eq!(validate_name("my-lang.json").unwrap(), "my-lang");
        assert_eq!(validate_name("lang_1").unwrap(), "lang_1");
        for bad in ["", "../x", "a/b", ".hidden", "a b", "x".repeat(65).as_str()] {
            assert!(validate_name(bad).is_err(), "must reject name {bad:?}");
        }
    }

    #[test]
    fn import_file_uses_file_stem_when_no_name_is_given() {
        let dir = tmpdir("file");
        let src = dir.join("my-pack.json");
        std::fs::write(&src, r#"{"schema":1,"strings":{"k":"v"}}"#).expect("write src");
        let dict = import_file_in(&dir, &src, None, false).expect("import file");
        assert_eq!(dict.strings.len(), 1);
        assert!(dir.join("my-pack.json").is_file());
        assert!(active_name_in(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fill_replaces_known_placeholders_and_keeps_unknown_ones() {
        assert_eq!(fill("a {x} b {y}", &[("x", "1")]), "a 1 b {y}");
        assert_eq!(fill("bad {open", &[("open", "1")]), "bad {open");
        // Braces are not an escape syntax: the outer brace pair leaves the inner text untouched.
        assert_eq!(fill("{{x}}", &[("x", "1")]), "{{x}}");
        assert_eq!(fill("literal $& {x}", &[("x", "$1")]), "literal $& $1");
    }
}
