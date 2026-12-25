//! Project trust store and permission-preset matrix.
//!
//! Every workspace directory has a trust level; unknown projects default to
//! **untrusted**. The matrix decides which permission presets a project may
//! use and what a request for a wider preset becomes (with an explicit
//! downgrade notice the UI/CLI shows, never a silent widening or crash):
//!
//! | trust     | allowed presets                         | default         | danger request            | approval=never |
//! |-----------|-----------------------------------------|-----------------|---------------------------|----------------|
//! | untrusted | read-only, workspace-write              | read-only       | downgraded to workspace-write | forced to ask |
//! | trusted   | all configured (incl. danger-full-access)| configured default | allowed              | allowed        |
//!
//! Trust is stored in <config_root>/project-trust.json keyed by the canonical
//! project path; writes are atomic (temp + rename). Every change appends one
//! structured project/trust audit event.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProjectTrust {
    /// Unknown or explicitly untrusted: confined presets only, approvals on.
    #[default]
    Untrusted,
    /// The user explicitly trusted this project: every preset is selectable.
    Trusted,
}

impl ProjectTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::Trusted => "trusted",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "trusted" | "trust" | "yes" | "true" => Some(Self::Trusted),
            "untrusted" | "distrust" | "no" | "false" => Some(Self::Untrusted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct TrustFile {
    #[serde(default)]
    projects: BTreeMap<String, TrustRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustRecord {
    pub trust: ProjectTrust,
    pub updated_at: String,
}

/// The trust store path under the active config root.
pub fn store_path() -> PathBuf {
    crate::paths::config_root().join("project-trust.json")
}

fn canonical_key(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path)
    };
    std::fs::canonicalize(&absolute)
        .unwrap_or(absolute)
        .to_string_lossy()
        .to_string()
}

fn load() -> TrustFile {
    let path = store_path();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<TrustFile>(&text).ok())
        .unwrap_or_default()
}

fn save(file: &TrustFile) -> Result<(), String> {
    let path = store_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    Ok(())
}

/// The trust level of a project directory. Unknown projects are untrusted.
pub fn trust_for(path: &Path) -> ProjectTrust {
    let key = canonical_key(path);
    load()
        .projects
        .get(&key)
        .map(|r| r.trust)
        .unwrap_or(ProjectTrust::Untrusted)
}

/// The stored record for one project, if any.
pub fn record_for(path: &Path) -> Option<TrustRecord> {
    let key = canonical_key(path);
    load().projects.get(&key).cloned()
}

/// Set one project's trust level and append a project/trust audit event.
pub fn set_trust(path: &Path, trust: ProjectTrust) -> Result<TrustRecord, String> {
    let key = canonical_key(path);
    let mut file = load();
    let record = TrustRecord {
        trust,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    file.projects.insert(key.clone(), record.clone());
    save(&file)?;
    crate::audit::emit(
        "project/trust",
        serde_json::json!({"path": key, "trust": trust.as_str()}),
    );
    Ok(record)
}

/// Forget a project's explicit record (it falls back to untrusted).
pub fn clear_trust(path: &Path) -> Result<bool, String> {
    let key = canonical_key(path);
    let mut file = load();
    let removed = file.projects.remove(&key).is_some();
    if removed {
        save(&file)?;
        crate::audit::emit(
            "project/trust",
            serde_json::json!({"path": key, "trust": "untrusted", "cleared": true}),
        );
    }
    Ok(removed)
}

/// Every recorded project, ordered by path.
pub fn list_trust() -> Vec<(String, TrustRecord)> {
    load().projects.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn with_temp_home<T>(tag: &str, f: impl FnOnce(&Path) -> T) -> T {
        let home = std::env::temp_dir().join(format!(
            "close-trust-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        let previous_home = std::env::var_os("CLOSE_CODE_HOME");
        std::env::set_var("CLOSE_CODE_HOME", &home);
        let _audit = crate::audit::with_test_root(&home, || {});
        let out = f(&home);
        match previous_home {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
        out
    }

    #[test]
    fn unknown_projects_are_untrusted() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        with_temp_home("default", |_| {
            assert_eq!(trust_for(dir.path()), ProjectTrust::Untrusted);
            assert!(record_for(dir.path()).is_none());
        });
    }

    #[test]
    fn set_list_and_clear_round_trip_through_the_store() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("repo");
        std::fs::create_dir_all(&project).unwrap();
        with_temp_home("roundtrip", |home| {
            let audit_root = home.join("audit-root");
            std::fs::create_dir_all(&audit_root).unwrap();
            crate::audit::with_test_root(&audit_root, || {
                let rec = set_trust(&project, ProjectTrust::Trusted).unwrap();
                assert_eq!(rec.trust, ProjectTrust::Trusted);
                assert!(store_path().ends_with("project-trust.json"));
                assert!(store_path().exists());
                assert_eq!(trust_for(&project), ProjectTrust::Trusted);
                let list = list_trust();
                assert_eq!(list.len(), 1);
                assert!(list[0].0.ends_with("repo"));
                // audit event recorded
                let events = crate::audit::events_of(&audit_root, "project/trust");
                assert_eq!(events.len(), 1);
                assert_eq!(events[0]["trust"], "trusted");
                // canonical alias spelling resolves to the same record
                let alias = project.join(".");
                assert_eq!(trust_for(&alias), ProjectTrust::Trusted);
                assert!(clear_trust(&project).unwrap());
                assert_eq!(trust_for(&project), ProjectTrust::Untrusted);
                assert!(!clear_trust(&project).unwrap());
            });
        });
    }

    #[test]
    fn corrupt_store_fails_closed_to_untrusted() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        with_temp_home("corrupt", |_| {
            std::fs::create_dir_all(crate::paths::config_root()).unwrap();
            std::fs::write(store_path(), "{not json").unwrap();
            assert_eq!(trust_for(dir.path()), ProjectTrust::Untrusted);
        });
    }

    #[test]
    fn parse_accepts_documented_spellings_only() {
        assert_eq!(ProjectTrust::parse("trusted"), Some(ProjectTrust::Trusted));
        assert_eq!(ProjectTrust::parse("UNTRUSTED"), Some(ProjectTrust::Untrusted));
        assert_eq!(ProjectTrust::parse("maybe"), None);
        assert_eq!(ProjectTrust::default(), ProjectTrust::Untrusted);
    }
}
