//! CLI/TUI display strings - English dictionary plus a user-replaceable dictionary.
//!
//! Close Agent ships one built-in language: English. The English catalogue is
//! the plain JSON file `close-cli/src/i18n/en.json` (schema v1, see
//! `docs/i18n.md`). A third party can replace the terminal text with a
//! dictionary of their own language:
//!
//!   * `close lang import <file> [name]` stores a dictionary under
//!     `<config root>/i18n/`; `close lang use <name|file>` enables it and
//!     `close lang reset` returns to English;
//!   * `CLOSE_I18N_FILE=<path>` enables a dictionary file for one process;
//!   * the TUI `/language` command mirrors all of the above and reloads the
//!     interface immediately.
//!
//! Missing keys always fall back to the built-in English string, and
//! `{placeholder}` substitution is a single safe pass (unknown placeholders
//! stay visible). The GUI uses the same schema and the same store
//! (`close_core::i18n`), so one dictionary file can translate both front ends.

use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

/// Locale handle. Only English is built in; the type keeps the historical
/// call-site API (`t(lang, key)`, `Lang::En`) stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    En,
}

impl Lang {
    pub const ALL: [Lang; 1] = [Lang::En];

    pub fn code(self) -> &'static str {
        "en"
    }

    /// Recognise a locale code. Only `en` is a built-in locale; custom
    /// dictionaries are selected by dictionary file, not by locale code.
    pub fn from_code(code: &str) -> Option<Lang> {
        let head = code
            .trim()
            .to_lowercase()
            .replace('_', "-")
            .split(['-', '.', '@'])
            .next()
            .unwrap_or("")
            .to_string();
        if head == "en" {
            Some(Lang::En)
        } else {
            None
        }
    }

    /// Parse an environment locale. Always English: the built-in catalogue is
    /// English and custom dictionaries are opt-in files.
    pub fn parse_locale(_raw: &str) -> Lang {
        Lang::En
    }

    /// Kept for source compatibility: the English catalogue carries no CJK.
    pub fn is_cjk(self) -> bool {
        false
    }

    /// Position in the registry (only English exists).
    pub fn index(self) -> usize {
        0
    }

    /// The tool-row template table to read (close-core/data/tool-text.json).
    pub fn tool_table(self) -> &'static str {
        "en"
    }
}

/// Detect the display locale. Always English; a custom dictionary is chosen by
/// file (`CLOSE_I18N_FILE` or the stored active flag), never by `LANG`.
pub fn detect() -> Lang {
    Lang::En
}

/// Same as `detect` with an injectable lookup, for tests. Always English.
pub fn detect_with<F: Fn(&str) -> Option<String>>(_get: F) -> Lang {
    Lang::En
}

/// The built-in English catalogue, compiled into the binary.
pub const BUILTIN_JSON: &str = include_str!("i18n/en.json");

fn builtin() -> &'static BTreeMap<String, String> {
    static BASE: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    BASE.get_or_init(|| {
        close_core::i18n::Dictionary::parse(BUILTIN_JSON)
            .expect("built-in English CLI dictionary is valid")
            .strings
    })
}

type Overlay = Option<BTreeMap<String, String>>;

fn active() -> &'static RwLock<Overlay> {
    static ACTIVE: OnceLock<RwLock<Overlay>> = OnceLock::new();
    ACTIVE.get_or_init(|| RwLock::new(None))
}

fn ensure_loaded() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(reload);
}

/// Re-resolve the active custom dictionary (environment override first, then
/// the stored active flag). An unreadable or invalid dictionary never crashes
/// the front end: the terminal falls back to English and the problem is
/// reported by `close lang status` / `/language`.
pub fn reload() {
    let map = match close_core::i18n::resolve() {
        Ok(Some(resolved)) => Some(resolved.dictionary.strings),
        _ => None,
    };
    if let Ok(mut guard) = active().write() {
        *guard = map;
    }
}

/// The built-in English dictionary file text (for `close lang export`).
pub fn builtin_dictionary_json() -> &'static str {
    BUILTIN_JSON
}

/// Number of keys in the built-in English dictionary.
pub fn builtin_keys() -> usize {
    builtin().len()
}

/// The effective terminal catalogue: built-in English with the active custom
/// dictionary overlaid. Handy for tests and for inspecting what is active.
pub fn effective_strings() -> BTreeMap<String, String> {
    ensure_loaded();
    let mut out = builtin().clone();
    if let Ok(guard) = active().read() {
        if let Some(custom) = guard.as_ref() {
            for (k, v) in custom {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Current dictionary status (for `close lang status` and `/language`).
pub fn current_status() -> close_core::i18n::DictionaryStatus {
    close_core::i18n::status(builtin().len())
}

fn template(key: &str) -> Option<String> {
    ensure_loaded();
    if let Ok(guard) = active().read() {
        if let Some(custom) = guard.as_ref() {
            if let Some(value) = custom.get(key) {
                return Some(value.clone());
            }
        }
    }
    builtin().get(key).cloned()
}

/// English (or active-dictionary) text for `key`. Returns `None` only for an
/// unknown key.
pub fn lookup(_lang: Lang, key: &str) -> Option<String> {
    template(key)
}

/// Translate `key`. A missing key returns the key itself so a missing entry is
/// visible in tests instead of rendering a blank line; a key missing from a
/// custom dictionary falls back to the built-in English string.
pub fn t(_lang: Lang, key: &'static str) -> String {
    lookup(_lang, key).unwrap_or_else(|| key.to_string())
}

/// Fill `{name}` placeholders in one pass. Unknown placeholders stay visible
/// so a missing variable can never vanish.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    close_core::i18n::fill(template, vars)
}

/// Translate and fill placeholders.
pub fn tf(lang: Lang, key: &str, vars: &[(&str, &str)]) -> String {
    match lookup(lang, key) {
        Some(tmpl) => fill(&tmpl, vars),
        None => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else { break };
            let name = &after[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                out.insert(name.to_string());
            }
            rest = &after[close + 1..];
        }
        out
    }

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            let u = c as u32;
            (0x3040..=0x30FF).contains(&u)
                || (0x3400..=0x4DBF).contains(&u)
                || (0x4E00..=0x9FFF).contains(&u)
                || (0xAC00..=0xD7AF).contains(&u)
                || (0xF900..=0xFAFF).contains(&u)
                || (0xFF00..=0xFFEF).contains(&u)
                || (0x0400..=0x04FF).contains(&u)
        })
    }

    #[test]
    fn english_dictionary_is_valid_unique_and_has_core_keys() {
        let base = builtin();
        assert!(base.len() >= 85, "terminal English catalogue shrank: {}", base.len());
        for (k, v) in base {
            assert!(!k.trim().is_empty());
            assert!(!v.trim().is_empty(), "{k} has no English text");
            assert!(!has_cjk(v), "English dictionary leaked a non-English script in {k}: {v:?}");
        }
        for key in [
            "cli.noSubcommand",
            "tui.plan",
            "tui.picker.title",
            "tui.status.stopped",
            "automation.title",
            "lang.title",
            "lang.usage",
        ] {
            assert!(base.contains_key(key), "missing key {key}");
        }
        // The raw JSON is a valid schema-v1 dictionary and pure ASCII text.
        assert!(BUILTIN_JSON.is_ascii(), "English CLI dictionary file must be ASCII");
        let parsed = close_core::i18n::Dictionary::parse(BUILTIN_JSON).expect("en.json parses");
        assert_eq!(parsed.schema, 1);
        assert_eq!(parsed.locale, "en");
    }

    #[test]
    fn lookups_resolve_builtin_english_for_every_lang_handle() {
        assert_eq!(t(Lang::En, "tui.plan"), "Plan");
        assert_eq!(t(Lang::En, "cli.noSubcommand"), "close: no subcommand");
        assert_eq!(tf(Lang::En, "tui.plan.more", &[("n", "8")]), "… 8 more");
        assert_eq!(tf(Lang::En, "sum.read", &[("n", "2")]), "viewed 2 files");
        assert_eq!(tf(Lang::En, "tui.fold.edited", &[("n", "14")]), "Edited 14 files");
        assert_eq!(tf(Lang::En, "missing.key", &[]), "missing.key");
        for l in Lang::ALL {
            assert_eq!(l.code(), "en");
            assert_eq!(l.tool_table(), "en");
            assert_eq!(l.index(), 0);
            assert!(!l.is_cjk());
            assert_eq!(t(l, "automation.title"), "Automation");
        }
    }

    #[test]
    fn detection_always_resolves_to_english() {
        let get = |name: &str| -> Option<String> {
            match name {
                "CLOSE_LANG" => Some("fr_FR.UTF-8".into()),
                "LC_ALL" => Some("ja_JP.UTF-8".into()),
                "LANG" => Some("de_DE.UTF-8".into()),
                _ => None,
            }
        };
        assert_eq!(detect_with(get), Lang::En);
        assert_eq!(detect(), Lang::En);
        assert_eq!(Lang::from_code("en"), Some(Lang::En));
        assert_eq!(Lang::from_code("en-US"), Some(Lang::En));
        for other in ["zh_CN.UTF-8", "ja-JP", "pt_BR", "C", "POSIX"] {
            assert_eq!(Lang::parse_locale(other), Lang::En);
        }
    }

    #[test]
    fn placeholders_are_balanced_in_every_english_template() {
        for (key, value) in builtin() {
            let opened = value.matches('{').count();
            let closed = value.matches('}').count();
            assert_eq!(opened, closed, "unbalanced placeholders in {key}");
            let _ = placeholders(value);
        }
    }

    #[test]
    fn fill_expands_known_placeholders_and_keeps_unknown_ones() {
        assert_eq!(fill("a {x} b {y}", &[("x", "1")]), "a 1 b {y}");
        assert_eq!(fill("bad {open", &[("open", "1")]), "bad {open");
        assert_eq!(fill("literal $& {x}", &[("x", "$1")]), "literal $& $1");
        assert_eq!(tf(Lang::En, "sum.read", &[("n", "5")]), "viewed 5 files");
    }

    #[test]
    fn custom_dictionary_overlays_and_missing_keys_fall_back_to_english() {
        // Runtime-built non-ASCII value: repository sources stay ASCII-only.
        let custom_value: String = [0x4F60u32, 0x597Du32]
            .iter()
            .map(|c| char::from_u32(*c).expect("valid scalar"))
            .collect();
        let raw = format!(
            r#"{{"schema":1,"locale":"xx","name":"Test","strings":{{"tui.plan":"{}","tui.fold.extra":"{{n}} extra"}}}}"#,
            custom_value
        );
        let dict = close_core::i18n::Dictionary::parse(&raw).expect("custom dict parses");
        let merged = dict.overlay(builtin());
        assert_eq!(merged.get("tui.plan").map(String::as_str), Some(custom_value.as_str()));
        assert_eq!(merged.get("tui.plan.more").map(String::as_str), Some("… {n} more"));
        assert_eq!(
            close_core::i18n::fill(&merged["tui.fold.extra"], &[("n", "3")]),
            "3 extra"
        );
        // A custom dictionary can only add/replace keys; English keys it omits
        // stay untouched.
        assert!(merged.contains_key("tui.status.stopped"));
    }
}
