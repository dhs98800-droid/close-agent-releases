//! AppPaths — ONE place that decides where Close keeps its files.
//!
//! Before v1.0.70 the same decision was re-implemented in `config.rs`,
//! `journal.rs`, `close-gui/src/db.rs`, `close-cli/src/tui/sessions.rs` and
//! `tools/self_evolve.rs`, each with its own `HOME` / `USERPROFILE` /
//! `LOCALAPPDATA` fallback chain. Any divergence there silently splits a
//! user's undo history, config or database across two directories.
//!
//! Hard compatibility rule (invariant I2 / audit B-08): this module must return
//! the SAME paths 1.0.69 already used. Consolidating the code must never move
//! user data — a migration would invalidate every existing undo manifest.
//!
//! Historical layout, relative to the resolved roots:
//!
//! ```text
//! config / user tools :  <home>/.close-code/         (CLOSE_CODE_HOME overrides)
//! data root (Windows) :  %LOCALAPPDATA%/Close/
//! data root (POSIX)   :  <home>/.local/share/<app>/
//! journal             :  <data>/close_journal/<task>/
//! trash               :  <data>/close_trash/<task>/
//! attachments         :  <data>/attachments/
//! plans               :  <data>/plans/
//! database            :  <data>/close.db
//! ```
//!
//! `CLOSE_CODE_DATA_DIR` redirects the data root (test hook used by the whole
//! suite) and `CLOSE_CODE_HOME` redirects the config root.

use std::path::PathBuf;

/// Environment override for the data root (tests + portable installs).
pub const ENV_DATA_DIR: &str = "CLOSE_CODE_DATA_DIR";
/// Environment override for the config / user-tools root.
pub const ENV_HOME: &str = "CLOSE_CODE_HOME";

/// Subdirectory names. Kept as constants so the layout is auditable in one
/// place instead of being spread across five crates.
const APP_DIR_UNIX: &str = "close";
#[cfg_attr(not(windows), allow(dead_code))]
const APP_DIR_WIN: &str = "Close";
const JOURNAL_SUBDIR: &str = "close_journal";
const TRASH_SUBDIR: &str = "close_trash";
const ATTACHMENTS_SUBDIR: &str = "attachments";
const PLANS_SUBDIR: &str = "plans";
const DB_FILE: &str = "close.db";
const AUDIT_FILE: &str = "audit.log";
const PLUGINS_SUBDIR: &str = "plugins";
const CONFIG_DIR: &str = ".close-code";
const TOOLS_SUBDIR: &str = "tools";

/// The user's home directory, or `.` when no home variable is set.
/// Public view of the user's home directory (absolute, never empty).
///
/// v3.1.1 (G04): the first-run folder picker starts here when no workspace
/// has been chosen yet.
pub fn home_dir() -> PathBuf {
    home()
}

fn home() -> PathBuf {
    // v3.0.6 (P2): this used to fall back to `.`, which silently turned the
    // config root and the data root into RELATIVE paths -- so the same binary
    // resolved a different config.toml and a different database depending on the
    // directory it was started from. A home that cannot be determined is now
    // resolved to one ABSOLUTE directory (the current one) and reported, never
    // to ".".
    for key in ["USERPROFILE", "HOME"] {
        if let Some(value) = non_empty_env(key) {
            let path = PathBuf::from(&value);
            if path.is_absolute() {
                return path;
            }
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            fallback = %cwd.display(),
            "no absolute HOME/USERPROFILE: config and data roots fall back to the current directory"
        );
    });
    cwd
}

fn non_empty_env(key: &str) -> Option<String> {
    match std::env::var(key) {
        Ok(v) if !v.trim().is_empty() => Some(v),
        _ => None,
    }
}

/// Config, API keys and user-authored native tools.
///
/// Kept on the historical dot-directory (NOT `Library/Application Support`)
/// because `self_evolve` cdylibs and the user's config file live there and are
/// referenced by path in existing installs.
pub fn config_root() -> PathBuf {
    if let Some(dir) = non_empty_env(ENV_HOME) {
        return PathBuf::from(dir);
    }
    home().join(CONFIG_DIR)
}

/// Directory holding `self_evolve` native tools.
pub fn self_evolve_tools_dir() -> PathBuf {
    config_root().join(TOOLS_SUBDIR)
}

/// Root for the undo journal, trash, database, attachments and plans.
pub fn data_root() -> PathBuf {
    if let Some(dir) = non_empty_env(ENV_DATA_DIR) {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(appdata).join(APP_DIR_WIN);
        }
        return home().join(".close-data");
    }
    #[cfg(not(windows))]
    {
        home().join(".local").join("share").join(APP_DIR_UNIX)
    }
}

pub fn journal_root() -> PathBuf {
    data_root().join(JOURNAL_SUBDIR)
}

pub fn journal_dir(task_id: &str) -> PathBuf {
    journal_root().join(task_id)
}

pub fn trash_root() -> PathBuf {
    data_root().join(TRASH_SUBDIR)
}

pub fn trash_dir(task_id: &str) -> PathBuf {
    trash_root().join(task_id)
}

/// Where the `browser` tool's screenshot action writes.
///
/// v1.0.83: was `$TMPDIR/close_screens`, which the OS may purge; a purged file
/// turns an already-written message into a broken image. v1.0.92: the
/// `screenshot` tool no longer captures anything, so this is `browser` only.
/// v1.0.93: `/api/asset` no longer keeps a root allow-list, so this is simply
/// a user-visible directory like any other.
pub fn screenshots_dir() -> PathBuf {
    data_root().join("screenshots")
}

pub fn attachments_dir() -> PathBuf {
    data_root().join(ATTACHMENTS_SUBDIR)
}

pub fn plans_dir() -> PathBuf {
    data_root().join(PLANS_SUBDIR)
}

pub fn database_path() -> PathBuf {
    data_root().join(DB_FILE)
}

pub fn audit_log_path() -> PathBuf {
    data_root().join(AUDIT_FILE)
}

/// Durable project/session/global memory directory (`<data>/memory`).
///
/// The agent's `memory_*` tools and the GUI/CLI memory panels all share this
/// one store; tests redirect it through `CLOSE_CODE_DATA_DIR` like every other
/// data path.
pub fn memory_dir() -> PathBuf {
    data_root().join("memory")
}

pub fn plugin_dir() -> PathBuf {
    data_root().join(PLUGINS_SUBDIR)
}

/// v3.2 (agent loop): durable turn/step/tool/retry/inbox records live here,
/// one JSONL file per session.
pub fn loop_log_dir() -> PathBuf {
    data_root().join("loop_log")
}

/// Resumable loop checkpoints (turn, step, phase, inbox, retry counters).
pub fn loop_checkpoint_dir() -> PathBuf {
    data_root().join("loop_checkpoints")
}

/// Make a session/task id safe as a single file name. Empty ids fall back to
/// `default`; path separators and control characters become `_`.
fn safe_file_stem(id: &str) -> String {
    let cleaned: String = id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "default".to_string()
    } else {
        cleaned
    }
}

pub fn loop_log_path(session_id: &str) -> PathBuf {
    loop_log_dir().join(format!("{}.jsonl", safe_file_stem(session_id)))
}

pub fn loop_checkpoint_path(session_id: &str) -> PathBuf {
    loop_checkpoint_dir().join(format!("{}.json", safe_file_stem(session_id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set several env vars, run `f`, restore. Holds [`ENV_LOCK`] exactly once.
    ///
    /// NOTE: this must NOT be nested. `ENV_LOCK` is a plain `std::sync::Mutex`,
    /// so a nested call would deadlock the whole test binary — which is exactly
    /// what a two-level `with_env(with_env(...))` did.
    fn with_envs<R>(vars: &[(&str, Option<&str>)], f: impl FnOnce() -> R) -> R {
        let _g = crate::test_support::lock_env();
        let prev: Vec<(String, Option<String>)> = vars
            .iter()
            .map(|(k, _)| ((*k).to_string(), std::env::var(k).ok()))
            .collect();
        for (k, v) in vars {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let out = f();
        for (k, v) in prev {
            match v {
                Some(val) => std::env::set_var(&k, val),
                None => std::env::remove_var(&k),
            }
        }
        out
    }

    fn with_env<R>(key: &str, value: Option<&str>, f: impl FnOnce() -> R) -> R {
        with_envs(&[(key, value)], f)
    }


    /// v3.0.6 (P2): a relative HOME used to produce a relative config root, so
    /// the same binary read different files depending on where it was started.
    #[test]
    fn a_relative_home_still_yields_an_absolute_root() {
        with_envs(&[("HOME", Some("relative/home")), ("USERPROFILE", None)], || {
            let root = config_root();
            assert!(
                root.is_absolute(),
                "the config root must stay absolute, got {}",
                root.display()
            );
            let data = data_root();
            assert!(data.is_absolute(), "data root: {}", data.display());
        });
    }

    /// With no home at all the roots stay absolute (the current directory).
    #[test]
    fn no_home_at_all_does_not_produce_a_relative_root() {
        with_envs(&[("HOME", None), ("USERPROFILE", None), (ENV_DATA_DIR, None), (ENV_HOME, None)], || {
            let root = config_root();
            assert!(root.is_absolute(), "{}", root.display());
        });
    }
    #[test]
    fn data_root_honours_override() {
        with_env(ENV_DATA_DIR, Some("/tmp/close-paths-test"), || {
            assert_eq!(data_root(), PathBuf::from("/tmp/close-paths-test"));
            assert_eq!(
                journal_dir("t1"),
                PathBuf::from("/tmp/close-paths-test").join(JOURNAL_SUBDIR).join("t1")
            );
            assert_eq!(
                trash_dir("t1"),
                PathBuf::from("/tmp/close-paths-test").join(TRASH_SUBDIR).join("t1")
            );
            assert_eq!(
                database_path(),
                PathBuf::from("/tmp/close-paths-test").join(DB_FILE)
            );
        });
    }

    #[test]
    fn config_root_honours_override() {
        with_env(ENV_HOME, Some("/tmp/close-home-test"), || {
            assert_eq!(config_root(), PathBuf::from("/tmp/close-home-test"));
            assert_eq!(
                self_evolve_tools_dir(),
                PathBuf::from("/tmp/close-home-test").join(TOOLS_SUBDIR)
            );
        });
    }

    #[test]
    fn empty_override_is_ignored() {
        with_env(ENV_DATA_DIR, Some("   "), || {
            // Falls back to the platform default rather than creating a
            // directory literally named " spaces ".
            assert_ne!(data_root(), PathBuf::from("   "));
        });
    }

    #[test]
    fn default_layout_is_unchanged_since_1_0_69() {
        // No overrides: the on-disk layout must stay identical to 1.0.69 so
        // existing undo manifests keep resolving.
        with_envs(&[(ENV_DATA_DIR, None), (ENV_HOME, None)], || {
            let root = data_root();
            assert!(
                root.ends_with(APP_DIR_UNIX) || root.ends_with(APP_DIR_WIN),
                "{}",
                root.display()
            );
            assert_eq!(journal_root(), root.join(JOURNAL_SUBDIR));
            assert_eq!(trash_root(), root.join(TRASH_SUBDIR));
            assert_eq!(attachments_dir(), root.join(ATTACHMENTS_SUBDIR));
            assert_eq!(plans_dir(), root.join(PLANS_SUBDIR));
            assert!(config_root().ends_with(CONFIG_DIR));
        })
    }
}
