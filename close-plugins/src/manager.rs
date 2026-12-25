//! Plugin manager - load/unload/reload plugins with wasmtime
//!
//! # Trust gate (KRN-001)
//!
//! Loading a plugin is loading foreign code with the host filesystem reach.
//! The install path (close plugin add) has demanded a detached ed25519
//! signature over blake3(wasm) for a while, and the auto-updater refuses
//! unsigned release packages - but this module used to read any .wasm it found
//! and run it. That was the asymmetry: update packages were not trusted without
//! a signature while plugin code ran bare.
//!
//! So the gate lives here too, at the only place that can be bypassed: the
//! loader. load() verifies the module against the trusted key list before
//! Module::new ever sees it, and an unsigned or badly signed module is refused
//! with a reason - never loaded because it was already on disk. Copying a file
//! into ~/.close-code/plugins/ is no longer enough.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use parking_lot::RwLock;
use wasmtime::{Engine, Module, Store};

use ed25519_dalek::VerifyingKey;

/// Plugin identifier
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PluginId(String);

impl PluginId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The id as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PluginId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Plugin manifest metadata
#[derive(Debug, Clone)]
pub struct PluginManifest {
    pub id: PluginId,
    pub name: String,
    pub version: String,
    pub description: String,
}

/// Loaded plugin state
pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    pub path: PathBuf,
    pub module: Module,
    /// Byte size of the compiled module
    pub size_bytes: usize,
}

/// What a directory scan did: which plugins loaded, and which were refused.
///
/// A refusal is data, not a log line nobody reads: load_all used to drop a
/// failing plugin on the floor, so "the plugin I installed does nothing" had no
/// answer anywhere (KRN-007).
#[derive(Debug, Default)]
pub struct LoadReport {
    /// Plugins that verified and loaded.
    pub loaded: Vec<PluginId>,
    /// (path, reason) for every .wasm that was refused.
    pub rejected: Vec<(PathBuf, String)>,
}

impl LoadReport {
    /// True when at least one file was refused.
    pub fn has_rejections(&self) -> bool {
        !self.rejected.is_empty()
    }
}

/// Plugin manager
pub struct PluginManager {
    engine: Engine,
    plugins: RwLock<HashMap<PluginId, LoadedPlugin>>,
    load_dir: PathBuf,
    /// Public keys a plugin signature may verify against. Empty means nothing
    /// can load - the same stance close plugin add takes.
    trusted: Vec<VerifyingKey>,
}

impl PluginManager {
    /// Create a plugin manager rooted at load_dir, trusting the keys in
    /// ~/.close-code/plugins/trusted_keys/ (plus any embedded anchor).
    pub fn new(load_dir: PathBuf) -> anyhow::Result<Self> {
        Ok(Self::with_trusted_keys(load_dir, crate::sign::load_trusted_keys()))
    }

    /// Create a manager with an explicit trust list.
    ///
    /// Tests use this so they never read the user real key directory; a caller
    /// that already resolved the keys can pass the same list instead of
    /// re-reading the disk.
    pub fn with_trusted_keys(load_dir: PathBuf, trusted: Vec<VerifyingKey>) -> Self {
        Self {
            engine: Engine::default(),
            plugins: RwLock::new(HashMap::new()),
            load_dir,
            trusted,
        }
    }

    /// Number of keys a signature may verify against.
    pub fn trusted_key_count(&self) -> usize {
        self.trusted.len()
    }

    /// The directory this manager loads from.
    pub fn load_dir(&self) -> &Path {
        &self.load_dir
    }

    /// Parse a plugin id + version from a .wasm filename: {id}_{version}.wasm
    ///
    /// Only a semver-shaped tail (1.0.0, 2.1) is a version. Splitting on the
    /// last underscore unconditionally turned my_tool.wasm into id "my" plus
    /// version "tool" (KRN-008), which then also decided which files
    /// plugin remove considered that plugin's.
    pub fn parse_filename(name: &str) -> (PluginId, String) {
        let stem = name.trim_end_matches(".wasm");
        if let Some((id, version)) = stem.rsplit_once('_') {
            if looks_like_version(version) && !id.is_empty() {
                return (PluginId::new(id), version.to_string());
            }
        }
        (PluginId::new(stem), "0.0.0".to_string())
    }

    /// The plugin a file in the plugins dir belongs to, or None when the file
    /// is not part of any plugin.
    ///
    /// This is what makes removal exact: it maps every installed artifact
    /// ({id}_{ver}.wasm, {id}.hash, {id}.sig, {id}.json, {name}.wasm.sig) back
    /// to a plugin id, so plugin remove foo never has to guess from a prefix.
    pub fn plugin_id_of_file(name: &str) -> Option<PluginId> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        if let Some(stem) = name.strip_suffix(".wasm.sig") {
            return Some(Self::parse_filename(stem).0);
        }
        if name.ends_with(".wasm") {
            return Some(Self::parse_filename(name).0);
        }
        for ext in [".hash", ".sig", ".json"] {
            if let Some(stem) = name.strip_suffix(ext) {
                if !stem.is_empty() {
                    return Some(PluginId::new(stem));
                }
            }
        }
        None
    }

    /// Delete every installed artifact of plugin id from dir.
    ///
    /// Returns how many files were actually removed. An unknown id and a failed
    /// remove_file are both errors: the caller must never print "removed N" for
    /// a removal that did not happen (CLI-001). A file that belongs to a
    /// different plugin - including one whose id merely starts with id - is
    /// left alone.
    pub fn remove_installed_files(dir: &Path, id: &str) -> anyhow::Result<usize> {
        if id.trim().is_empty() {
            anyhow::bail!("refusing to remove plugins for an empty id");
        }
        let rd = std::fs::read_dir(dir)
            .map_err(|e| anyhow::anyhow!("cannot read plugin dir {}: {e}", dir.display()))?;
        let mut targets: Vec<PathBuf> = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if Self::plugin_id_of_file(&name).as_ref().map(PluginId::as_str) == Some(id) {
                targets.push(entry.path());
            }
        }
        if targets.is_empty() {
            anyhow::bail!("plugin '{id}' is not installed in {}", dir.display());
        }
        let mut removed = 0usize;
        for path in &targets {
            std::fs::remove_file(path)
                .map_err(|e| anyhow::anyhow!("cannot remove {}: {e}", path.display()))?;
            removed += 1;
        }
        Ok(removed)
    }

    /// Every place a detached signature for path may live, in priority order.
    ///
    /// * <path>.sig - what close plugin sign writes next to the module.
    /// * <dir>/<id>.sig - the layout close plugin add installs.
    fn signature_candidates(path: &Path, id: &PluginId) -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(2);
        out.push(PathBuf::from(format!("{}.sig", path.display())));
        if let Some(dir) = path.parent() {
            out.push(dir.join(format!("{id}.sig")));
        }
        out
    }

    /// Prove bytes came from a trusted key before any of them are compiled.
    fn verify_signed(&self, path: &Path, id: &PluginId, bytes: &[u8]) -> anyhow::Result<()> {
        let candidates = Self::signature_candidates(path, id);
        let found = candidates
            .iter()
            .find_map(|c| std::fs::read_to_string(c).ok().map(|text| (c, text)));
        let Some((sig_path, sig_hex)) = found else {
            anyhow::bail!(
                "plugin '{id}' is not signed: no detached signature at {} - refusing to run unsigned plugin code; sign it with: close plugin sign {}",
                candidates[0].display(),
                path.display()
            );
        };
        crate::sign::verify_wasm(bytes, sig_hex.trim(), &self.trusted).map_err(|e| {
            anyhow::anyhow!("plugin '{id}': signature {} rejected: {e}", sig_path.display())
        })
    }

    /// Load a plugin from a .wasm file.
    ///
    /// The signature is checked first, on the raw bytes: an unsigned module is
    /// refused even if it would have compiled.
    pub fn load(&self, path: &Path) -> anyhow::Result<PluginId> {
        let bytes = std::fs::read(path)?;

        let fname = path.file_name()
            .and_then(|f| f.to_str())
            .ok_or_else(|| anyhow::anyhow!("Invalid plugin filename"))?;
        let (id, version) = Self::parse_filename(fname);

        self.verify_signed(path, &id, &bytes)?;

        let module = Module::new(&self.engine, &bytes)?;

        let manifest = PluginManifest {
            id: id.clone(),
            name: fname.to_string(),
            version,
            description: format!("Loaded from {}", path.display()),
        };

        let loaded = LoadedPlugin {
            manifest,
            path: path.to_path_buf(),
            module,
            size_bytes: bytes.len(),
        };

        self.plugins.write().insert(id.clone(), loaded);
        tracing::info!(plugin = %id, "Plugin loaded (signature verified)");
        Ok(id)
    }

    /// Load every .wasm file in the load directory, reporting refusals.
    pub fn load_all_detailed(&self) -> anyhow::Result<LoadReport> {
        let mut report = LoadReport::default();
        if !self.load_dir.exists() {
            return Ok(report);
        }
        for entry in std::fs::read_dir(&self.load_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("wasm") {
                match self.load(&path) {
                    Ok(id) => report.loaded.push(id),
                    Err(e) => {
                        tracing::warn!(plugin = %path.display(), "Plugin refused: {e:#}");
                        report.rejected.push((path, format!("{e:#}")));
                    }
                }
            }
        }
        Ok(report)
    }

    /// Load all .wasm files in the load directory.
    ///
    /// Unlike the old behaviour, a refused plugin is not silent: it is logged
    /// with its reason and returned by load_all_detailed.
    pub fn load_all(&self) -> anyhow::Result<Vec<PluginId>> {
        Ok(self.load_all_detailed()?.loaded)
    }

    /// Check whether a plugin is loaded
    pub fn is_loaded(&self, id: &PluginId) -> bool {
        self.plugins.read().contains_key(id)
    }

    /// Unload a plugin
    pub fn unload(&self, id: &PluginId) -> anyhow::Result<()> {
        self.plugins.write().remove(id)
            .ok_or_else(|| anyhow::anyhow!("Plugin not loaded: {}", id))?;
        tracing::info!(plugin = %id, "Plugin unloaded");
        Ok(())
    }

    /// Number of loaded plugins
    pub fn count(&self) -> usize {
        self.plugins.read().len()
    }

    /// List loaded plugin ids
    pub fn list(&self) -> Vec<PluginId> {
        self.plugins.read().keys().cloned().collect()
    }

    /// Validate that a wasm module compiles under this engine (without loading)
    pub fn validate_wasm(&self, bytes: &[u8]) -> anyhow::Result<()> {
        Module::new(&self.engine, bytes)?;
        Ok(())
    }

    /// W3: a manager rooted at the unified user plugins dir (~/.close-code/plugins/).
    pub fn user() -> anyhow::Result<Self> {
        Self::new(crate::plugins_dir())
    }

    /// W3: instantiate id and invoke its run export with tool + JSON args_json,
    /// under the given capability context. Returns the guest JSON.
    pub fn call_tool(
        &self,
        id: &PluginId,
        tool: &str,
        args_json: &str,
        ctx: crate::host::CallContext,
    ) -> anyhow::Result<String> {
        let module = {
            let g = self.plugins.read();
            g.get(id)
                .ok_or_else(|| anyhow::anyhow!("plugin not loaded: {id}"))?
                .module
                .clone()
        };
        crate::host::call_run(&self.engine, &module, &id.to_string(), ctx, tool, args_json)
    }

    /// W3: load every .wasm in the unified user plugins dir.
    pub fn load_user_plugins(&self) -> anyhow::Result<Vec<PluginId>> {
        self.load_all()
    }

    /// Create a store (kept for API compatibility; the real path is call_tool).
    pub fn create_store(&self) -> Store<()> {
        Store::new(&self.engine, ())
    }
}

impl Default for PluginManager {
    fn default() -> Self {
        // v1.0.81: construct directly instead of user().expect(..).
        // The plugin host is an optional extension point; an unwritable data
        // home must degrade to "no plugins loaded", never abort the agent.
        // Engine::default() and an empty map cannot fail, so this is total.
        Self {
            engine: Engine::default(),
            plugins: RwLock::new(std::collections::HashMap::new()),
            load_dir: crate::plugins_dir(),
            trusted: crate::sign::load_trusted_keys(),
        }
    }
}

/// A version tail is dot-separated decimal components: 1.0, 1.0.0, 2.1.3 -
/// but at least two components, so a bare trailing number stays part of the id.
fn looks_like_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Helper: arc-wrapped plugin manager
pub type SharedPluginManager = Arc<PluginManager>;

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// The smallest valid wasm module: magic + version, no sections.
    const EMPTY_WASM: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

    fn test_key() -> SigningKey {
        // Deterministic on purpose: no RNG, and the same key across runs.
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn sig_for(sk: &SigningKey, data: &[u8]) -> String {
        let sig = sk.sign(blake3::hash(data).as_bytes());
        sig.to_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn sandbox(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close_plugins_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).expect("write fixture");
    }

    #[test]
    fn parse_filename_extracts_id_and_version() {
        let (id, version) = PluginManager::parse_filename("model_openai_1.0.0.wasm");
        assert_eq!(id, PluginId::new("model_openai"));
        assert_eq!(version, "1.0.0");
    }

    #[test]
    fn parse_filename_no_version() {
        let (id, version) = PluginManager::parse_filename("basic.wasm");
        assert_eq!(id, PluginId::new("basic"));
        assert_eq!(version, "0.0.0");
    }

    /// KRN-008: an id with underscores and no version is one id, not id + tool.
    #[test]
    fn parse_filename_keeps_underscored_id_without_version() {
        let (id, version) = PluginManager::parse_filename("my_tool.wasm");
        assert_eq!(id, PluginId::new("my_tool"), "the id must survive rsplit");
        assert_eq!(version, "0.0.0");
    }

    #[test]
    fn load_and_unload() {
        let dir = sandbox("load_unload");
        let mgr = PluginManager::with_trusted_keys(dir.clone(), Vec::new());
        assert_eq!(mgr.count(), 0);
        assert!(!mgr.is_loaded(&PluginId::new("none")));

        // No .wasm files present -> load_all is a no-op
        let loaded = mgr.load_all().unwrap();
        assert!(loaded.is_empty());

        drop(mgr);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn validate_bad_wasm_rejected() {
        let dir = sandbox("bad_wasm");
        let mgr = PluginManager::with_trusted_keys(dir.clone(), Vec::new());
        assert!(mgr.validate_wasm(b"not a wasm module").is_err());
        drop(mgr);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// KRN-001: the loader refuses code that was never signed.
    #[test]
    fn unsigned_plugin_is_refused() {
        let dir = sandbox("unsigned");
        let wasm = dir.join("sneaky_1.0.0.wasm");
        write(&wasm, EMPTY_WASM);
        let mgr = PluginManager::with_trusted_keys(dir.clone(), vec![test_key().verifying_key()]);

        let err = mgr.load(&wasm).expect_err("an unsigned plugin must not load").to_string();
        assert!(err.contains("not signed"), "{err}");
        assert!(err.contains("sneaky"), "the plugin must be named: {err}");
        assert!(!mgr.is_loaded(&PluginId::new("sneaky")));

        // ...and a directory scan must report it instead of looking empty.
        let report = mgr.load_all_detailed().unwrap();
        assert!(report.loaded.is_empty(), "nothing may load: {}", report.loaded.len());
        assert_eq!(report.rejected.len(), 1, "the refusal must be visible");
        assert!(report.rejected[0].1.contains("not signed"), "{:?}", report.rejected[0]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// KRN-001: byte-for-byte the install layout that close plugin add writes
    /// (<id>.sig beside <id>_<ver>.wasm) is the one the loader accepts.
    #[test]
    fn signed_plugin_loads_and_tampering_is_refused() {
        let dir = sandbox("signed");
        let sk = test_key();
        let wasm = dir.join("demo_1.0.0.wasm");
        write(&wasm, EMPTY_WASM);
        write(&dir.join("demo.sig"), sig_for(&sk, EMPTY_WASM).as_bytes());
        let mgr = PluginManager::with_trusted_keys(dir.clone(), vec![sk.verifying_key()]);

        let id = mgr.load(&wasm).expect("a signed plugin must load");
        assert_eq!(id, PluginId::new("demo"));
        assert!(mgr.is_loaded(&PluginId::new("demo")));
        assert_eq!(mgr.count(), 1);

        // One flipped byte no longer matches the signature.
        let mut evil = EMPTY_WASM.to_vec();
        evil[4] = 0xff;
        write(&wasm, &evil);
        let msg = mgr.load(&wasm).expect_err("tampered bytes must not load").to_string();
        assert!(msg.contains("rejected") || msg.contains("does not match"), "{msg}");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The <path>.sig written by close plugin sign is found too.
    #[test]
    fn sidecar_wasm_sig_is_found() {
        let dir = sandbox("sidecar_sig");
        let sk = test_key();
        let wasm = dir.join("demo_2.0.0.wasm");
        write(&wasm, EMPTY_WASM);
        write(&PathBuf::from(format!("{}.sig", wasm.display())), sig_for(&sk, EMPTY_WASM).as_bytes());
        let mgr = PluginManager::with_trusted_keys(dir.clone(), vec![sk.verifying_key()]);
        assert!(mgr.load(&wasm).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn no_trusted_keys_refuses_everything() {
        let dir = sandbox("no_keys");
        let sk = test_key();
        let wasm = dir.join("demo_1.0.0.wasm");
        write(&wasm, EMPTY_WASM);
        write(&dir.join("demo.sig"), sig_for(&sk, EMPTY_WASM).as_bytes());
        let mgr = PluginManager::with_trusted_keys(dir.clone(), Vec::new());
        let err = mgr.load(&wasm).expect_err("no trust anchor means no plugin").to_string();
        assert!(err.contains("no trusted plugin keys"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn untrusted_key_is_refused() {
        let dir = sandbox("untrusted_key");
        let signer = test_key();
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let wasm = dir.join("demo_1.0.0.wasm");
        write(&wasm, EMPTY_WASM);
        write(&dir.join("demo.sig"), sig_for(&signer, EMPTY_WASM).as_bytes());
        let mgr = PluginManager::with_trusted_keys(dir.clone(), vec![other.verifying_key()]);
        let err = mgr.load(&wasm).expect_err("a foreign key must not load").to_string();
        assert!(err.contains("does not match any trusted plugin key"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// CLI-001: removal is exact - a plugin whose id merely starts with the
    /// requested one survives, and every artifact of the named one goes.
    #[test]
    fn removal_is_by_exact_id_not_prefix() {
        let dir = sandbox("remove_exact");
        for f in ["foo_1.0.0.wasm", "foo.hash", "foo.sig", "foo.json", "foobar_1.0.0.wasm", "foo_extra.wasm"] {
            write(&dir.join(f), b"x");
        }
        let removed = PluginManager::remove_installed_files(&dir, "foo").expect("remove foo");
        assert_eq!(removed, 4, "foo's four artifacts are the ones that go");
        assert!(!dir.join("foo_1.0.0.wasm").exists());
        assert!(!dir.join("foo.hash").exists());
        assert!(!dir.join("foo.sig").exists());
        assert!(!dir.join("foo.json").exists());
        assert!(dir.join("foobar_1.0.0.wasm").exists(), "foobar is a different plugin");
        assert!(dir.join("foo_extra.wasm").exists(), "foo_extra is a different plugin");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// CLI-001: an unknown id is an error, not "removed 0".
    #[test]
    fn removing_an_unknown_plugin_is_an_error() {
        let dir = sandbox("remove_unknown");
        write(&dir.join("foobar_1.0.0.wasm"), b"x");
        let err = PluginManager::remove_installed_files(&dir, "foo")
            .expect_err("nothing named foo exists")
            .to_string();
        assert!(err.contains("not installed"), "{err}");
        assert!(dir.join("foobar_1.0.0.wasm").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// CLI-001: a failed delete is an error, so the CLI cannot claim success.
    #[test]
    fn removal_failure_is_reported() {
        let dir = sandbox("remove_failure");
        // A directory named like a plugin module cannot be removed by remove_file.
        std::fs::create_dir_all(dir.join("bad_1.0.0.wasm")).expect("dir fixture");
        let err = PluginManager::remove_installed_files(&dir, "bad")
            .expect_err("an undeletable target must fail")
            .to_string();
        assert!(err.contains("cannot remove"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn empty_id_is_refused() {
        let dir = sandbox("remove_empty");
        write(&dir.join("foo.hash"), b"x");
        assert!(PluginManager::remove_installed_files(&dir, "  ").is_err());
        assert!(dir.join("foo.hash").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
