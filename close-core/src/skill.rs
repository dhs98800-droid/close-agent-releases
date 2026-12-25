//! Skill store - versioned cache of self-evolved tools
//!
//! A skill is generated source + metadata, keyed by a blake3 hash of its
//! functional contract (name + description + schema). Compiled artifacts can
//! be cached alongside. This is the reuse layer of self-evolution.

use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};

/// Skill identifier (blake3 hex of the contract)
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SkillId(pub String);

impl SkillId {
    /// The id as ONE path-safe file-name component.
    ///
    /// v3.0.6 (P2): the id went straight into `format!("{id}.rs")` under the
    /// store root, so an id of `../../x` wrote (and deleted) files OUTSIDE the
    /// store. `skill_key` produces hex, but a `Skill` is also read back from
    /// JSON on disk and from model output.
    pub fn as_component(&self) -> anyhow::Result<&str> {
        let id = self.0.as_str();
        let safe = !id.is_empty()
            && id.len() <= 128
            && id != "."
            && !id.contains("..")
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !safe {
            anyhow::bail!("skill id {id:?} is not usable as a file name");
        }
        Ok(id)
    }
}

impl std::fmt::Display for SkillId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A stored skill
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    pub id: SkillId,
    pub name: String,
    pub description: String,
    pub source: String,
    pub version: u32,
    pub created_at: u64, // unix ms
    pub artifact: Option<PathBuf>,
    /// Tool status (P8.5): "trial" for freshly self-evolved tools, "active" once
    /// approved/used successfully.
    #[serde(default = "default_trial_status")]
    pub status: String,
}

fn default_trial_status() -> String {
    "trial".to_string()
}

/// Compute the cache key for a tool contract
pub fn skill_key(name: &str, description: &str, schema: &str) -> SkillId {
    let canonical = format!("{name}|{description}|{schema}");
    SkillId(blake3::hash(canonical.as_bytes()).to_hex().to_string())
}

/// Skill storage backed by a directory
pub struct SkillStore {
    root: PathBuf,
}

impl SkillStore {
    pub fn new(root: PathBuf) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// Root directory
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Persist a skill (writes `{id}.json` + `{id}.rs`).
    /// The caller's `artifact` path is preserved (compiled library), not
    /// overwritten by the source path.
    pub fn put(&self, skill: Skill) -> anyhow::Result<SkillId> {
        std::fs::create_dir_all(&self.root)?;

        let id = skill.id.as_component()?;
        // Source file
        let src_path = self.root.join(format!("{id}.rs"));
        std::fs::write(&src_path, &skill.source)?;

        // Manifest
        let manifest_path = self.root.join(format!("{id}.json"));
        let manifest = serde_json::to_string_pretty(&skill)?;
        std::fs::write(&manifest_path, manifest)?;

        Ok(skill.id)
    }

    /// Load a skill by id
    pub fn get(&self, id: &SkillId) -> anyhow::Result<Option<Skill>> {
        let manifest_path = self.root.join(format!("{}.json", id.as_component()?));
        if !manifest_path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&manifest_path)?;
        let skill: Skill = serde_json::from_str(&raw)?;
        Ok(Some(skill))
    }

    /// Check existence
    pub fn contains(&self, id: &SkillId) -> bool {
        self.root
            .join(format!("{}.json", id.as_component().unwrap_or("\u{0}")))
            .exists()
    }

    /// Number of stored skills
    pub fn count(&self) -> usize {
        match std::fs::read_dir(&self.root) {
            Ok(entries) => entries.filter_map(|e| e.ok()).filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false)).count(),
            Err(_) => 0,
        }
    }

    /// Delete a skill
    pub fn remove(&self, id: &SkillId) -> anyhow::Result<()> {
        // An id that cannot be a file name cannot name a stored skill either.
        let id = id.as_component()?;
        // P2-85: remove_file errors were swallowed with .ok(), so a file that
        // could not be deleted still produced "deleted" (Ok) while get/contains
        // stayed true. Only NotFound is benign here.
        for ext in ["json", "rs"] {
            let path = self.root.join(format!("{id}.{ext}"));
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(anyhow::anyhow!(
                        "skill {id}: could not remove {}: {e}",
                        path.display()
                    ))
                }
            }
        }
        Ok(())
    }

    /// List all stored skill ids
    pub fn list(&self) -> Vec<SkillId> {
        match std::fs::read_dir(&self.root) {
            Ok(entries) => entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
                .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().to_string()))
                .map(SkillId)
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root() -> PathBuf {
        // unique per call so parallel tests don't collide
        let unique = uuid::Uuid::new_v4();
        std::env::temp_dir().join(format!("close_skills_{}_{}", std::process::id(), unique))
    }


    /// v3.0.6 (P2): the id went straight into a file name under the store root,
    /// so an id of `../../x` wrote and deleted files OUTSIDE the store.
    #[test]
    fn an_id_that_escapes_the_store_is_refused() {
        let root = tmp_root();
        let store = SkillStore::new(root.clone()).unwrap();
        for bad in ["../escape", "../../escape", "a/b", ".", "..", ""] {
            let id = SkillId(bad.to_string());
            let skill = Skill {
                id: id.clone(),
                name: "x".into(),
                description: "x".into(),
                source: "pub fn x() {}".into(),
                version: 1,
                created_at: 0,
                artifact: None,
                status: "trial".into(),
            };
            assert!(store.put(skill).is_err(), "{bad:?} must not be written");
            assert!(store.get(&id).is_err(), "{bad:?} must not be read");
            assert!(store.remove(&id).is_err(), "{bad:?} must not be deleted");
        }
        assert!(
            !root.parent().map(|p| p.join("escape.json")).unwrap_or_default().exists(),
            "nothing may be written outside the store"
        );
        std::fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn skill_key_is_stable() {
        let a = skill_key("add", "adds", "{}");
        let b = skill_key("add", "adds", "{}");
        assert_eq!(a, b);
        let c = skill_key("add", "different", "{}");
        assert_ne!(a, c);
    }

    #[test]
    fn put_get_roundtrip() {
        let root = tmp_root();
        let store = SkillStore::new(root.clone()).unwrap();
        let id = skill_key("add", "adds", "{}");
        let skill = Skill {
            id: id.clone(),
            name: "add".into(),
            description: "adds".into(),
            source: "pub fn add(a:i32,b:i32)->i32 { a+b }".into(),
            version: 1,
            created_at: 0,
            artifact: None,
            status: "trial".into(),
        };
        store.put(skill).unwrap();
        assert!(store.contains(&id));
        let loaded = store.get(&id).unwrap().unwrap();
        assert_eq!(loaded.name, "add");
        assert!(loaded.source.contains("a+b"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_skill_returns_none() {
        let root = tmp_root();
        let store = SkillStore::new(root.clone()).unwrap();
        let missing = skill_key("x", "y", "z");
        assert!(!store.contains(&missing));
        assert!(store.get(&missing).unwrap().is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn remove_deletes() {
        let root = tmp_root();
        let store = SkillStore::new(root.clone()).unwrap();
        let id = skill_key("add", "adds", "{}");
        store.put(Skill { id: id.clone(), name: "add".into(), description: "adds".into(), source: "fn".into(), version: 1, created_at: 0, artifact: None, status: "trial".into() }).unwrap();
        store.remove(&id).unwrap();
        assert!(!store.contains(&id));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn list_returns_all() {
        let root = tmp_root();
        let store = SkillStore::new(root.clone()).unwrap();
        for i in 0..3 {
            let id = skill_key(&format!("t{i}"), "d", "{}");
            store.put(Skill { id, name: format!("t{i}"), description: "d".into(), source: "fn".into(), version: 1, created_at: 0, artifact: None, status: "trial".into() }).unwrap();
        }
        assert_eq!(store.list().len(), 3);
        assert_eq!(store.count(), 3);
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-85: remove_file errors were swallowed with .ok(), so a file that
    /// could not be deleted still made remove() return Ok(()).
    #[test]
    fn p2_85_remove_reports_a_file_it_could_not_delete() {
        let root = std::env::temp_dir().join(format!(
            "close_p2c_skill_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let store = SkillStore::new(root.clone()).unwrap();
        let id = skill_key("locked", "d", "{}");
        let component = id.as_component().unwrap();
        // A directory where the manifest file should be cannot be removed by
        // remove_file; the old code swallowed that error and returned Ok(()).
        std::fs::create_dir_all(root.join(format!("{component}.json"))).unwrap();
        let err = store
            .remove(&id)
            .expect_err("a failed delete must not be reported as success")
            .to_string();
        assert!(err.contains("could not remove"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }
}
