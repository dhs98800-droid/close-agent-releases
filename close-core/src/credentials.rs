//! Unified credentials seam (v3.2).
//!
//! Every provider adapter resolves its secret through THIS module instead of
//! reading api_key / ambient env variables ad hoc. A reference is one of:
//!
//! * env:NAME — an environment variable;
//! * keyring:<id> — the OS keychain (or the explicit file/memory store);
//! * file:<path> — the first non-empty line of a private token file;
//! * a bare POSIX identifier (OPENAI_API_KEY) — an environment variable.
//!
//! The seam is provider-neutral: no provider gets a dedicated credential kind
//! or an exclusive login flow. A secret value is never printed by Debug;
//! references may be logged.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::secrets::SecretStore;

/// What kind of credential a consumer is asking for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialKind {
    ApiKey,
}

impl CredentialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
        }
    }
}

/// One resolved secret plus where it came from. Debug never prints the value.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedCredential {
    pub kind: CredentialKind,
    value: String,
    source: String,
}

impl ResolvedCredential {
    pub fn new(kind: CredentialKind, value: impl Into<String>, source: impl Into<String>) -> Self {
        Self { kind, value: value.into(), source: source.into() }
    }

    /// The secret value, for placing into an auth header. Never log it.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// A non-secret description of where the value came from.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Non-reversible fingerprint for logs/diagnostics (first 8 hex of blake3).
    pub fn fingerprint(&self) -> String {
        let hash = blake3::hash(self.value.as_bytes());
        hash.to_hex().chars().take(8).collect()
    }
}

impl std::fmt::Debug for ResolvedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedCredential")
            .field("kind", &self.kind)
            .field("value", &"<redacted>")
            .field("source", &self.source)
            .finish()
    }
}

/// A parsed credential reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialRef {
    Env(String),
    Keyring(String),
    File(String),
}

impl CredentialRef {
    /// Parse the reference grammar above. A bare identifier is an env name.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("credential reference is empty".to_string());
        }
        if let Some(rest) = s.strip_prefix("env:") {
            let name = rest.trim();
            if name.is_empty() {
                return Err("credential reference env: needs a variable name".to_string());
            }
            return Ok(Self::Env(name.to_string()));
        }
        if let Some(rest) = s.strip_prefix("keyring:") {
            let id = rest.trim();
            if id.is_empty() {
                return Err("credential reference keyring: needs an entry id".to_string());
            }
            return Ok(Self::Keyring(id.to_string()));
        }
        if let Some(rest) = s.strip_prefix("file:") {
            let path = rest.trim();
            if path.is_empty() {
                return Err("credential reference file: needs a path".to_string());
            }
            return Ok(Self::File(path.to_string()));
        }
        if is_env_name(s) {
            return Ok(Self::Env(s.to_string()));
        }
        Err(format!(
            "unrecognised credential reference '{s}': use env:NAME, keyring:id, file:PATH or an environment variable name"
        ))
    }

    /// Canonical spelling of the reference (safe to log).
    pub fn canonical(&self) -> String {
        match self {
            Self::Env(n) => format!("env:{n}"),
            Self::Keyring(id) => format!("keyring:{id}"),
            Self::File(path) => format!("file:{path}"),
        }
    }
}

/// POSIX-ish env identifier: [A-Za-z_][A-Za-z0-9_]*
pub fn is_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Resolve credential references against an environment and a secret store.
///
/// The default system() resolver reads the real process environment and the
/// configured secret store. Tests build one with an explicit env map and an
/// in-memory store so they never touch the real keychain or process env.
pub struct CredentialResolver {
    store: Arc<dyn SecretStore>,
    env: Option<BTreeMap<String, String>>,
}

impl CredentialResolver {
    /// The production resolver: process env + configured secret store.
    pub fn system() -> Self {
        Self { store: crate::secrets::store(), env: None }
    }

    /// Explicit store; env still read from the process.
    pub fn with_store(store: Arc<dyn SecretStore>) -> Self {
        Self { store, env: None }
    }

    /// Fully deterministic resolver for tests.
    pub fn with_map(store: Arc<dyn SecretStore>, env: BTreeMap<String, String>) -> Self {
        Self { store, env: Some(env) }
    }

    fn env_get(&self, name: &str) -> Option<String> {
        let raw = match &self.env {
            Some(map) => map.get(name).cloned(),
            None => std::env::var(name).ok(),
        };
        raw.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }

    /// Resolve one reference.
    pub fn resolve_ref(&self, raw_ref: &str) -> anyhow::Result<ResolvedCredential> {
        let parsed = CredentialRef::parse(raw_ref).map_err(|e| anyhow::anyhow!(e))?;
        match parsed {
            CredentialRef::Env(name) => {
                let value = self.env_get(&name).ok_or_else(|| {
                    anyhow::anyhow!(
                        "credential env:{name} is not set; export {name} or store it with close auth set"
                    )
                })?;
                Ok(ResolvedCredential::new(CredentialKind::ApiKey, value, format!("env:{name}")))
            }
            CredentialRef::Keyring(id) => {
                let value = self.store.get(&id).map_err(|e| {
                    anyhow::anyhow!("credential keyring:{id} could not be read: {}", redact_err(&e))
                })?;
                Ok(ResolvedCredential::new(
                    CredentialKind::ApiKey,
                    value.trim().to_string(),
                    format!("keyring:{id}"),
                ))
            }
            CredentialRef::File(path) => {
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    anyhow::anyhow!("credential file:{path} could not be read: {e}")
                })?;
                let line = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("credential file:{path} is empty"))?;
                Ok(ResolvedCredential::new(
                    CredentialKind::ApiKey,
                    line.to_string(),
                    format!("file:{path}"),
                ))
            }
        }
    }

    /// Resolve a credential from an optional literal, an optional reference and
    /// a list of fallback environment variable names (in priority order).
    ///
    /// A non-empty literal wins; then the explicit reference; then the first
    /// set fallback env variable.
    pub fn resolve_optional(
        &self,
        literal: Option<&str>,
        reference: Option<&str>,
        fallbacks: &[&str],
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        if let Some(v) = literal.map(str::trim).filter(|v| !v.is_empty()) {
            return Ok(Some(ResolvedCredential::new(CredentialKind::ApiKey, v, "config")));
        }
        if let Some(r) = reference.map(str::trim).filter(|r| !r.is_empty()) {
            return self.resolve_ref(r).map(Some);
        }
        for name in fallbacks {
            if let Some(v) = self.env_get(name) {
                return Ok(Some(ResolvedCredential::new(
                    CredentialKind::ApiKey,
                    v,
                    format!("env:{name}"),
                )));
            }
        }
        Ok(None)
    }

    /// Look up the first set environment variable among names.
    pub fn env_first(&self, names: &[&str]) -> Option<(String, String)> {
        for name in names {
            if let Some(v) = self.env_get(name) {
                return Some(((*name).to_string(), v));
            }
        }
        None
    }
}

fn redact_err(message: &str) -> String {
    message.chars().take(240).collect()
}

/// Expand ${VAR} references inside a header value using the resolver's env.
/// Unset variables make the value unusable and return an error naming VAR.
pub fn expand_env_template(resolver: &CredentialResolver, template: &str) -> anyhow::Result<String> {
    let mut out = String::with_capacity(template.len());
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
            let mut j = i + 2;
            let mut name = String::new();
            while j < chars.len() && chars[j] != '}' {
                name.push(chars[j]);
                j += 1;
            }
            if j >= chars.len() {
                anyhow::bail!("unterminated ${{...}} in gateway header template");
            }
            let value = resolver
                .env_get(&name)
                .ok_or_else(|| anyhow::anyhow!("gateway header references unset variable {name}"))?;
            out.push_str(&value);
            i = j + 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryStore;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn parses_every_reference_form_and_rejects_garbage() {
        assert_eq!(CredentialRef::parse("env:FOO").unwrap(), CredentialRef::Env("FOO".into()));
        assert_eq!(CredentialRef::parse("keyring:model").unwrap(), CredentialRef::Keyring("model".into()));
        assert_eq!(CredentialRef::parse("file:/tmp/tok").unwrap(), CredentialRef::File("/tmp/tok".into()));
        assert_eq!(CredentialRef::parse("OPENAI_API_KEY").unwrap(), CredentialRef::Env("OPENAI_API_KEY".into()));
        assert!(CredentialRef::parse("").is_err());
        assert!(CredentialRef::parse("env:").is_err());
        assert!(CredentialRef::parse("has space").is_err());
        assert!(CredentialRef::parse("weird:thing").is_err());
    }

    #[test]
    fn debug_never_prints_the_secret() {
        let c = ResolvedCredential::new(CredentialKind::ApiKey, "sk-super-secret", "env:FOO");
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("sk-super-secret"), "secret leaked into Debug: {dbg}");
        assert!(dbg.contains("<redacted>"));
        assert_eq!(c.value(), "sk-super-secret");
        assert!(!c.fingerprint().is_empty());
    }

    #[test]
    fn resolves_env_keyring_file_and_literal_in_order() {
        let store = Arc::new(MemoryStore::durable());
        store.set("model", "from-keyring").unwrap();
        let dir = std::env::temp_dir().join(format!("close-cred-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok = dir.join("token.txt");
        std::fs::write(&tok, "\n  file-secret  \nsecond\n").unwrap();
        let r = CredentialResolver::with_map(
            store,
            map(&[("OPENAI_API_KEY", "from-env"), ("OTHER", "other")]),
        );
        assert_eq!(r.resolve_ref("env:OPENAI_API_KEY").unwrap().value(), "from-env");
        assert_eq!(r.resolve_ref("OPENAI_API_KEY").unwrap().value(), "from-env");
        assert_eq!(r.resolve_ref("keyring:model").unwrap().value(), "from-keyring");
        assert_eq!(
            r.resolve_ref(&format!("file:{}", tok.display())).unwrap().value(),
            "file-secret"
        );
        assert_eq!(
            r.resolve_optional(Some("lit"), Some("keyring:model"), &["OTHER"]).unwrap().unwrap().value(),
            "lit"
        );
        assert_eq!(
            r.resolve_optional(None, Some("keyring:model"), &["OTHER"]).unwrap().unwrap().value(),
            "from-keyring"
        );
        assert_eq!(
            r.resolve_optional(None, None, &["MISSING", "OTHER"]).unwrap().unwrap().value(),
            "other"
        );
        assert!(r.resolve_optional(None, None, &["MISSING"]).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_reference_names_what_is_missing() {
        let r = CredentialResolver::with_map(Arc::new(MemoryStore::new()), BTreeMap::new());
        let e = r.resolve_ref("env:NOPE_KEY").unwrap_err().to_string();
        assert!(e.contains("NOPE_KEY"), "{e}");
        let e = r.resolve_ref("keyring:gone").unwrap_err().to_string();
        assert!(e.contains("gone"), "{e}");
    }

    #[test]
    fn env_templates_expand_and_fail_loudly() {
        let r = CredentialResolver::with_map(Arc::new(MemoryStore::new()), map(&[("TENANT", "acme")]));
        assert_eq!(expand_env_template(&r, "Bearer ${TENANT}-key").unwrap(), "Bearer acme-key");
        let e = expand_env_template(&r, "Bearer ${GONE}").unwrap_err().to_string();
        assert!(e.contains("GONE"), "{e}");
        assert!(expand_env_template(&r, "Bearer ${NOPE").is_err());
    }
}

// ---------------------------------------------------------------------------
// Durable credential records (reference packages/credentials parity, v3.1.2).
//
// Configuration carries references, never secret values. A reference is a
// POSIX environment-variable name; resolving it reads the durable credential
// file first (so a rotated stored key applies to the next request with no
// restart or config edit) and falls back to the launching process environment.
// A blank stored value counts as absent. Plugins may also store durable records
// addressed by <scope>/<id>; reads and writes never log or return a secret.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const FILE_VERSION: u32 = 2;

/// What can go wrong at the credential seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// The reference is not a POSIX shell identifier.
    InvalidRef { name: String },
    /// A key resolved to an empty/blank value.
    Blank { reference: String },
    /// A key contains characters no HTTP header can carry.
    IllegalChars { reference: String },
    /// The credential key is not `<scope>/<id>` in the record grammar.
    InvalidKey { key: String, reason: String },
    /// The backing file could not be read, parsed or written.
    Storage(String),
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CredentialError::InvalidRef { name } => {
                write!(f, "credential reference {name:?} is not a POSIX environment-variable name")
            }
            CredentialError::Blank { reference } => {
                write!(f, "credential {reference} is blank; set it to the raw key alone")
            }
            CredentialError::IllegalChars { reference } => write!(
                f,
                "credential {reference} contains characters no HTTP header can carry; set {reference} to the raw key alone"
            ),
            CredentialError::InvalidKey { key, reason } => {
                write!(f, "credential key {key:?} is invalid: {reason}")
            }
            CredentialError::Storage(message) => write!(f, "credential store: {message}"),
        }
    }
}

impl std::error::Error for CredentialError {}

/// Whether a name is a valid POSIX shell identifier (the reference grammar).
pub fn is_credential_ref_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Validate a reference spelling.
pub fn credential_ref(name: &str) -> Result<String, CredentialError> {
    if is_credential_ref_name(name) {
        Ok(name.to_string())
    } else {
        Err(CredentialError::InvalidRef { name: name.to_string() })
    }
}

/// Normalize a resolved API key: trim, reject blank, reject characters no HTTP
/// header can carry (outside visible ASCII 0x21..=0x7e).
pub fn normalize_api_key(raw: &str, reference: &str) -> Result<String, CredentialError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CredentialError::Blank { reference: reference.to_string() });
    }
    if !trimmed.chars().all(|c| {
        let cp = c as u32;
        (0x21..=0x7e).contains(&cp)
    }) {
        return Err(CredentialError::IllegalChars { reference: reference.to_string() });
    }
    Ok(trimmed.to_string())
}

/// A credential key is `<scope>/<id>`: lowercase hyphenated segments.
pub fn credential_key(scope: &str, id: &str) -> Result<String, CredentialError> {
    let ok_segment = |s: &str| {
        !s.is_empty()
            && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !s.starts_with('-')
            && !s.ends_with('-')
    };
    if !ok_segment(scope) || !ok_segment(id) {
        return Err(CredentialError::InvalidKey {
            key: format!("{scope}/{id}"),
            reason: "segments must be lowercase hyphenated identifiers".into(),
        });
    }
    Ok(format!("{scope}/{id}"))
}

/// Validate a stored credential key (exactly one slash, both segments valid).
pub fn validate_credential_key(key: &str) -> Result<(), CredentialError> {
    let mut parts = key.split('/');
    let (Some(scope), Some(id), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(CredentialError::InvalidKey {
            key: key.to_string(),
            reason: "expected <scope>/<id>".into(),
        });
    };
    credential_key(scope, id).map(|_| ())
}

/// One durable credential record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CredentialRecord {
    /// A stored API key (and/or provider environment values).
    ApiKey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// An opaque grant payload owned by the plugin that stored it.
    Grant {
        payload: serde_json::Value,
    },
}

impl CredentialRecord {
    pub fn kind(&self) -> &'static str {
        match self {
            CredentialRecord::ApiKey { .. } => "api-key",
            CredentialRecord::Grant { .. } => "grant",
        }
    }
}

/// Summary of a stored record (never the secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecordInfo {
    pub key: String,
    pub kind: String,
}

/// Where a resolved reference came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialSource {
    Stored,
    Environment,
}

/// A resolved reference value (host-only; never render into UI or logs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCredential {
    pub value: String,
    pub source: CredentialSource,
}

/// Status of a reference without exposing its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialInfo {
    pub configured: bool,
    pub source: Option<CredentialSource>,
    pub writable: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CredentialFile {
    #[serde(default = "file_version")]
    version: u32,
    #[serde(default)]
    refs: BTreeMap<String, String>,
    #[serde(default)]
    records: BTreeMap<String, CredentialRecord>,
}

fn file_version() -> u32 {
    FILE_VERSION
}

/// Serialises in-process read-modify-write cycles on the credential file.
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// File-backed credential store with a single durable path per process.
#[derive(Debug, Clone)]
pub struct CredentialStore {
    path: PathBuf,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::global()
    }
}

impl CredentialStore {
    /// The process-wide store at `<config_root>/credentials.json`
    /// (overridable through `CLOSE_CODE_CREDENTIALS_FILE` for tests/tools).
    pub fn global() -> Self {
        let path = std::env::var("CLOSE_CODE_CREDENTIALS_FILE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::paths::config_root().join("credentials.json"));
        Self { path }
    }

    /// Open a store at an explicit path.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> Result<CredentialFile, CredentialError> {
        match std::fs::read(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CredentialFile::default()),
            Err(e) => Err(CredentialError::Storage(format!("cannot read {}: {e}", self.path.display()))),
            Ok(bytes) if bytes.iter().all(|b| b.is_ascii_whitespace()) => Ok(CredentialFile::default()),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| CredentialError::Storage(format!("{} is not valid credential JSON: {e}", self.path.display()))),
        }
    }

    fn save(&self, file: &CredentialFile) -> Result<(), CredentialError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CredentialError::Storage(format!("cannot create {}: {e}", parent.display())))?;
        }
        let bytes = serde_json::to_vec_pretty(file)
            .map_err(|e| CredentialError::Storage(format!("cannot encode credential file: {e}")))?;
        let tmp = self.path.with_extension(format!("json.tmp-{}", uuid::Uuid::new_v4()));
        {
            use std::io::Write as _;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            let mut f = opts
                .open(&tmp)
                .map_err(|e| CredentialError::Storage(format!("cannot create temp credential file: {e}")))?;
            f.write_all(&bytes)
                .and_then(|_| f.sync_all())
                .map_err(|e| CredentialError::Storage(format!("cannot write credential file: {e}")))?;
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            CredentialError::Storage(format!("cannot replace {}: {e}", self.path.display()))
        })
    }

    fn mutate<T>(&self, apply: impl FnOnce(&mut CredentialFile) -> Result<(T, bool), CredentialError>) -> Result<T, CredentialError> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        let (out, dirty) = apply(&mut file)?;
        if dirty {
            file.version = FILE_VERSION;
            self.save(&file)?;
        }
        Ok(out)
    }

    /// Resolve a reference: stored value first, then the launching environment.
    /// A blank stored value or blank environment value counts as absent.
    pub fn resolve_ref(&self, name: &str) -> Result<Option<StoredCredential>, CredentialError> {
        let name = credential_ref(name)?;
        let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.load()?;
        if let Some(value) = file.refs.get(&name) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Ok(Some(StoredCredential {
                    value: trimmed.to_string(),
                    source: CredentialSource::Stored,
                }));
            }
        }
        match std::env::var(&name) {
            Ok(v) if !v.trim().is_empty() => Ok(Some(StoredCredential {
                value: v.trim().to_string(),
                source: CredentialSource::Environment,
            })),
            _ => Ok(None),
        }
    }

    /// Status of one reference without exposing its value.
    pub fn describe_ref(&self, name: &str) -> Result<CredentialInfo, CredentialError> {
        let hit = self.resolve_ref(name)?;
        Ok(CredentialInfo {
            configured: hit.is_some(),
            source: hit.as_ref().map(|h| h.source),
            writable: true,
        })
    }

    /// Store a reference value (refuses blank). Returns the normalized value's
    /// source marker; the value is never echoed.
    pub fn set_ref(&self, name: &str, value: &str) -> Result<(), CredentialError> {
        let name = credential_ref(name)?;
        let normalized = normalize_api_key(value, &name)?;
        self.mutate(|file| {
            file.refs.insert(name.clone(), normalized);
            Ok(((), true))
        })
    }

    /// Remove a stored reference so an environment fallback applies again.
    pub fn unset_ref(&self, name: &str) -> Result<bool, CredentialError> {
        let name = credential_ref(name)?;
        self.mutate(|file| {
            let removed = file.refs.remove(&name).is_some();
            Ok((removed, removed))
        })
    }

    /// Names of stored references (never values).
    pub fn list_refs(&self) -> Result<Vec<String>, CredentialError> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.load()?.refs.keys().cloned().collect())
    }

    /// Read one durable record.
    pub fn read_record(&self, key: &str) -> Result<Option<CredentialRecord>, CredentialError> {
        validate_credential_key(key)?;
        let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.load()?.records.get(key).cloned())
    }

    /// Exclusive read-modify-write of one record; returning a record writes it,
    /// returning `None` from the mutation removes it.
    pub fn modify_record<T>(
        &self,
        key: &str,
        mutate: impl FnOnce(Option<CredentialRecord>) -> Result<(T, Option<CredentialRecord>), CredentialError>,
    ) -> Result<T, CredentialError> {
        validate_credential_key(key)?;
        let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        let current = file.records.get(key).cloned();
        let (out, next) = mutate(current)?;
        match next {
            Some(record) => {
                file.records.insert(key.to_string(), record);
            }
            None => {
                file.records.remove(key);
            }
        }
        file.version = FILE_VERSION;
        self.save(&file)?;
        Ok(out)
    }

    /// Delete one record; `Ok(false)` means it was absent.
    pub fn delete_record(&self, key: &str) -> Result<bool, CredentialError> {
        validate_credential_key(key)?;
        self.mutate(|file| {
            let removed = file.records.remove(key).is_some();
            Ok((removed, removed))
        })
    }

    /// Metadata for every stored record (never payloads).
    pub fn list_records(&self) -> Result<Vec<CredentialRecordInfo>, CredentialError> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self
            .load()?
            .records
            .into_iter()
            .map(|(key, record)| CredentialRecordInfo { key, kind: record.kind().to_string() })
            .collect())
    }
}

/// Resolve a reference against the global store (or the environment when the
/// store holds no value).
pub fn resolve_credential_ref(name: &str) -> Option<StoredCredential> {
    CredentialStore::global().resolve_ref(name).ok().flatten()
}

/// Resolve and validate an API key reference, reporting the reference name on
/// failure and never the value.
pub fn resolve_api_key_ref(name: &str) -> Result<Option<ValidatedCredential>, CredentialError> {
    let Some(hit) = CredentialStore::global().resolve_ref(name)? else {
        return Ok(None);
    };
    let value = normalize_api_key(&hit.value, name)?;
    Ok(Some(ValidatedCredential { value, source: hit.source, reference: name.to_string() }))
}

/// A validated credential value bound to the reference it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedCredential {
    pub value: String,
    pub source: CredentialSource,
    pub reference: String,
}

#[cfg(test)]
mod store_tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        old: Option<std::ffi::OsString>,
    }
    impl EnvGuard {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let old = std::env::var_os(key);
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, old }
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn tmp_store(tag: &str) -> (tempfile::TempDir, CredentialStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{tag}.json"));
        (dir, CredentialStore::at(path))
    }

    #[test]
    fn normalizes_keys_and_rejects_blanks_and_header_illegal_chars() {
        assert_eq!(normalize_api_key("  sk-abc123  ", "K").unwrap(), "sk-abc123");
        assert!(matches!(normalize_api_key("   ", "K"), Err(CredentialError::Blank { .. })));
        assert!(matches!(normalize_api_key("sk\r\nX", "K"), Err(CredentialError::IllegalChars { .. })));
        assert!(matches!(normalize_api_key("sk abc", "K"), Err(CredentialError::IllegalChars { .. })));
        assert!(matches!(normalize_api_key("sk-\u{4e2d}", "K"), Err(CredentialError::IllegalChars { .. })));
    }

    #[test]
    fn references_validate_posix_names_and_record_keys() {
        assert!(is_credential_ref_name("DEEPSEEK_API_KEY"));
        assert!(is_credential_ref_name("_x1"));
        assert!(!is_credential_ref_name("1BAD"));
        assert!(!is_credential_ref_name("BAD-NAME"));
        assert!(credential_key("llm-pi-ai", "openai-app-server").is_ok());
        assert!(credential_key("Bad", "id").is_err());
        assert!(validate_credential_key("a/b").is_ok());
        assert!(validate_credential_key("a/b/c").is_err());
        assert!(validate_credential_key("ab").is_err());
    }

    #[test]
    fn stored_key_outranks_environment_and_unset_restores_fallback() {
        let (_dir, store) = tmp_store("refs");
        let g = EnvGuard::set("CLOSE_TEST_SECRET_REF_1", Some("env-key-123"));
        assert_eq!(store.resolve_ref("CLOSE_TEST_SECRET_REF_1").unwrap().unwrap().source, CredentialSource::Environment);
        store.set_ref("CLOSE_TEST_SECRET_REF_1", "stored-key-456").unwrap();
        let hit = store.resolve_ref("CLOSE_TEST_SECRET_REF_1").unwrap().unwrap();
        assert_eq!(hit.value, "stored-key-456");
        assert_eq!(hit.source, CredentialSource::Stored);
        let info = store.describe_ref("CLOSE_TEST_SECRET_REF_1").unwrap();
        assert!(info.configured && info.writable);
        assert_eq!(info.source, Some(CredentialSource::Stored));
        assert_eq!(store.list_refs().unwrap(), vec!["CLOSE_TEST_SECRET_REF_1".to_string()]);
        assert!(store.unset_ref("CLOSE_TEST_SECRET_REF_1").unwrap());
        let hit2 = store.resolve_ref("CLOSE_TEST_SECRET_REF_1").unwrap().unwrap();
        assert_eq!(hit2.value, "env-key-123");
        assert_eq!(hit2.source, CredentialSource::Environment);
        drop(g);
        assert!(store.resolve_ref("CLOSE_TEST_SECRET_REF_1").unwrap().is_none());
        assert!(store.set_ref("CLOSE_TEST_SECRET_REF_1", "  ").is_err());
        assert!(store.resolve_ref("not-valid").is_err());
    }

    #[test]
    fn stored_file_is_not_world_readable_on_unix_and_values_never_leak_in_errors() {
        let (_dir, store) = tmp_store("perms");
        store.set_ref("CLOSE_TEST_PERM_KEY", "sk-secret-value-xyz").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "credential file must be owner-only");
        }
        let err = store.set_ref("CLOSE_TEST_PERM_KEY", "bad value").unwrap_err().to_string();
        assert!(err.contains("CLOSE_TEST_PERM_KEY"));
        assert!(!err.contains("sk-secret"));
        let raw = std::fs::read_to_string(store.path()).unwrap();
        assert!(raw.contains("sk-secret-value-xyz"), "value is stored for the host");
    }

    #[test]
    fn records_support_api_key_and_grant_payloads_with_exclusive_modify() {
        let (_dir, store) = tmp_store("records");
        let key = credential_key("llm-pi-ai", "openai-app-server").unwrap();
        assert!(store.read_record(&key).unwrap().is_none());
        let out: String = store
            .modify_record(&key, |current| {
                assert!(current.is_none());
                Ok((
                    "written".to_string(),
                    Some(CredentialRecord::Grant { payload: serde_json::json!({"token": "abc", "refresh": "r1"}) }),
                ))
            })
            .unwrap();
        assert_eq!(out, "written");
        let hit = store.read_record(&key).unwrap().unwrap();
        assert_eq!(hit.kind(), "grant");
        assert_eq!(store.list_records().unwrap(), vec![CredentialRecordInfo { key: key.clone(), kind: "grant".into() }]);
        // Rotate the grant in place.
        store
            .modify_record(&key, |current| {
                let mut rec = current.expect("existing");
                if let CredentialRecord::Grant { payload } = &mut rec {
                    payload["refresh"] = serde_json::json!("r2");
                }
                Ok(((), Some(rec)))
            })
            .unwrap();
        match store.read_record(&key).unwrap().unwrap() {
            CredentialRecord::Grant { payload } => assert_eq!(payload["refresh"], "r2"),
            other => panic!("unexpected {other:?}"),
        }
        // An api-key record keeps its optional fields.
        let api_key = credential_key("llm-generic", "default").unwrap();
        store
            .modify_record(&api_key, |_| {
                Ok(((), Some(CredentialRecord::ApiKey { key: Some("sk-1".into()), env: BTreeMap::new() })))
            })
            .unwrap();
        let rec = store.read_record(&api_key).unwrap().unwrap();
        match rec {
            CredentialRecord::ApiKey { key, env } => {
                assert_eq!(key.as_deref(), Some("sk-1"));
                assert!(env.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(store.delete_record(&key).unwrap());
        assert!(!store.delete_record(&key).unwrap());
        assert!(store.read_record("bad key").is_err());
    }

    #[test]
    fn blank_stored_value_is_absent_and_corrupt_file_is_reported() {
        let (dir, store) = tmp_store("corrupt");
        std::fs::write(store.path(), "{\"version\":2,\"refs\":{\"CLOSE_BLANK_REF\":\"  \"}}").unwrap();
        assert!(store.resolve_ref("CLOSE_BLANK_REF").unwrap().is_none());
        std::fs::write(store.path(), "not json").unwrap();
        assert!(matches!(store.load(), Err(CredentialError::Storage(_))));
        let _ = dir;
    }
}
