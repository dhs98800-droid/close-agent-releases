//! Versioned installed-extension registry.
//!
//! The registry is the durable list the CLI and GUI show: one record per
//! installed plugin (wasm module or manifest bundle) with its exact version,
//! kind, source, integrity hashes, enabled flag and install timestamp. It is
//! stored beside the wasm plugins as registry.json and is reconciled against
//! the files on disk so artifacts installed by the older CLI paths still show
//! up with a version.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// One installed extension.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledRecord {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub version: String,
    /// "wasm" or "manifest".
    pub kind: String,
    /// Where it came from: "local", "market:<index>", "cli".
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub market_name: Option<String>,
    #[serde(default)]
    pub blake3: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub signature_verified: bool,
    pub installed_at: u64,
    pub enabled: bool,
}

impl InstalledRecord {
    pub fn new(id: &str, name: &str, version: &str, kind: &str, source: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            version: version.to_string(),
            kind: kind.to_string(),
            source: source.to_string(),
            market_name: None,
            blake3: None,
            sha256: None,
            signature_verified: false,
            installed_at: now_ms(),
            enabled: true,
        }
    }
}

/// The durable registry document.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExtensionRegistry {
    #[serde(default)]
    pub installed: BTreeMap<String, InstalledRecord>,
    /// Configured market index sources (local paths or https URLs).
    #[serde(default)]
    pub indexes: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Default registry location: beside the wasm plugin files.
pub fn default_registry_path() -> PathBuf {
    crate::plugins_dir().join("registry.json")
}

impl ExtensionRegistry {
    pub fn load() -> Self {
        Self::load_from(&default_registry_path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        std::fs::write(&tmp, body.as_bytes())?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&default_registry_path())?;
        self.sync_enabled_sidecar();
        Ok(())
    }

    /// Mirror disabled manifest-plugin ids into the sidecar file the core
    /// plugin_manifest loader reads, so a disabled bundle stops loading.
    pub fn sync_enabled_sidecar(&self) {
        let disabled: Vec<String> = self
            .installed
            .values()
            .filter(|r| r.kind == "manifest" && !r.enabled)
            .map(|r| r.id.clone())
            .collect();
        let root = close_core::plugin_manifest::install_root();
        if std::fs::create_dir_all(&root).is_err() {
            return;
        }
        let path = root.join("disabled.json");
        if let Ok(body) = serde_json::to_string(&disabled) {
            let _ = std::fs::write(path, body);
        }
    }

    pub fn list(&self) -> Vec<InstalledRecord> {
        self.installed.values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<&InstalledRecord> {
        self.installed.get(id)
    }

    pub fn upsert(&mut self, record: InstalledRecord) {
        self.installed.insert(record.id.clone(), record);
    }

    pub fn remove(&mut self, id: &str) -> Option<InstalledRecord> {
        self.installed.remove(id)
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> anyhow::Result<()> {
        let rec = self
            .installed
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("extension '{id}' is not installed"))?;
        rec.enabled = enabled;
        Ok(())
    }

    /// Add or replace one configured market index source.
    pub fn add_index(&mut self, source: &str) {
        let s = source.trim();
        if s.is_empty() || self.indexes.iter().any(|x| x == s) {
            return;
        }
        self.indexes.push(s.to_string());
    }

    /// The index sources to query when none is passed explicitly.
    pub fn effective_indexes(&self, explicit: Option<&str>) -> Vec<String> {
        if let Some(e) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return vec![e.to_string()];
        }
        if !self.indexes.is_empty() {
            return self.indexes.clone();
        }
        // No configured source: an empty list means "nothing to search".
        Vec::new()
    }

    /// Reconcile on-disk artifacts that predate the registry.
    ///
    /// Returns true when anything was added.
    pub fn scan_disk(&mut self, plugins_dir: &Path) -> bool {
        let mut changed = false;
        if let Ok(rd) = std::fs::read_dir(plugins_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.ends_with(".wasm") {
                    continue;
                }
                let (id, version) = crate::PluginManager::parse_filename(&name);
                let id = id.as_str().to_string();
                if self.installed.contains_key(&id) {
                    continue;
                }
                let bytes = std::fs::read(entry.path()).unwrap_or_default();
                let mut rec = InstalledRecord::new(&id, &name, &version, "wasm", "local");
                rec.blake3 = Some(blake3::hash(&bytes).to_hex().to_string());
                rec.signature_verified = plugins_dir.join(format!("{id}.sig")).is_file();
                self.installed.insert(id, rec);
                changed = true;
            }
        }
        for manifest in close_core::plugin_manifest::installed() {
            if self.installed.contains_key(&manifest.id) {
                continue;
            }
            let version = if manifest.version.trim().is_empty() {
                "0.0.0".to_string()
            } else {
                manifest.version.clone()
            };
            let name = if manifest.name.trim().is_empty() {
                manifest.id.clone()
            } else {
                manifest.name.clone()
            };
            let rec = InstalledRecord::new(&manifest.id, &name, &version, "manifest", "local");
            self.installed.insert(manifest.id.clone(), rec);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trips_and_manages_entries_and_indexes() {
        let dir = std::env::temp_dir().join(format!(
            "close-reg-{}-{}",
            std::process::id(),
            crate::provenance::blake3_hex(b"reg")
        ));
        let path = dir.join("registry.json");
        let mut reg = ExtensionRegistry::load_from(&path);
        reg.upsert(InstalledRecord::new("demo", "Demo", "1.2.3", "wasm", "local"));
        reg.add_index("https://market.example.com/index.json");
        reg.add_index("https://market.example.com/index.json");
        reg.save_to(&path).unwrap();
        let mut loaded = ExtensionRegistry::load_from(&path);
        assert_eq!(loaded.list().len(), 1);
        assert_eq!(loaded.get("demo").unwrap().version, "1.2.3");
        assert_eq!(loaded.indexes.len(), 1);
        loaded.set_enabled("demo", false).unwrap();
        assert!(!loaded.get("demo").unwrap().enabled);
        assert!(loaded.set_enabled("missing", true).is_err());
        assert_eq!(loaded.effective_indexes(None), vec!["https://market.example.com/index.json"]);
        assert_eq!(loaded.effective_indexes(Some("local.json")), vec!["local.json"]);
        assert!(loaded.remove("demo").is_some());
        assert!(loaded.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_disk_records_wasm_files_with_version() {
        let dir = std::env::temp_dir().join(format!(
            "close-reg-scan-{}-{}",
            std::process::id(),
            crate::provenance::blake3_hex(b"scan")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hello_2.0.0.wasm"), b"not-really-wasm").unwrap();
        let mut reg = ExtensionRegistry::default();
        assert!(reg.scan_disk(&dir));
        let rec = reg.get("hello").expect("recorded");
        assert_eq!(rec.version, "2.0.0");
        assert_eq!(rec.kind, "wasm");
        assert!(!reg.scan_disk(&dir), "second scan is a no-op");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
