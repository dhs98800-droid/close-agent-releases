use super::*;

pub(super) fn default_true() -> bool {
    true
}

impl SemVer {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('v').trim_start_matches('V');
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let core = core.split('+').next().unwrap_or(core);
        let mut it = core.split('.');
        let major = numeric(it.next()?)?;
        let minor = numeric(it.next()?)?;
        let patch = numeric(it.next()?)?;
        if it.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(p) => {
                let p = p.split('+').next().unwrap_or(p);
                if p.is_empty() {
                    return None;
                }
                p.split('.').map(|x| x.to_string()).collect()
            }
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

pub(super) fn numeric(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => {}
            o => return o,
        }
        // A release outranks any pre-release of the same core.
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            (false, false) => {}
        }
        for (a, b) in self.pre.iter().zip(other.pre.iter()) {
            let order = match (numeric(a), numeric(b)) {
                (Some(x), Some(y)) => x.cmp(&y),
                // Numeric identifiers rank below alphanumeric ones.
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => a.cmp(b),
            };
            if order != Ordering::Equal {
                return order;
            }
        }
        self.pre.len().cmp(&other.pre.len())
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// `remote` is strictly newer than `current`. A version that does not parse is
/// never "newer" — a malformed manifest must not trigger an install.
pub fn is_newer(remote: &str, current: &str) -> bool {
    match (SemVer::parse(remote), SemVer::parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

impl Asset {
    /// The first 12 hex chars — what the UI shows (a full hash is unreadable).
    pub fn sha256_prefix(&self) -> String {
        self.sha256.trim().chars().take(12).collect()
    }
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let m: Manifest = serde_json::from_slice(bytes)
            .map_err(|e| UpdateError::Manifest(format!("not valid JSON: {e}")))?;
        m.validate()?;
        Ok(m)
    }

    /// Structural rules. Anything a runtime would later have to guess about is
    /// rejected here, while the error still names the manifest.
    pub fn validate(&self) -> Result<()> {
        if SemVer::parse(&self.version).is_none() {
            return Err(UpdateError::Manifest(format!(
                "version {:?} is not semver",
                self.version
            )));
        }
        if self.platforms.is_empty() {
            return Err(UpdateError::Manifest("no platforms listed".into()));
        }
        for (key, asset) in &self.platforms {
            if !(asset.url.starts_with("https://") || asset.url.starts_with("http://")) {
                return Err(UpdateError::Manifest(format!(
                    "{key}: url must be absolute http(s)"
                )));
            }
            let sha = asset.sha256.trim();
            if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(UpdateError::Manifest(format!(
                    "{key}: sha256 is required (64 hex chars), got {:?}",
                    asset.sha256
                )));
            }
            if !KINDS.contains(&asset.kind.as_str()) {
                return Err(UpdateError::Manifest(format!(
                    "{key}: kind {:?} is not one of {KINDS:?}",
                    asset.kind
                )));
            }
        }
        Ok(())
    }

    /// Whether this document carries a signature at all. Since v3.0.6 an
    /// unsigned document never passes `verify`; the predicate stays public
    /// because it is the readable way for a caller to describe a manifest.
    pub fn is_signed(&self) -> bool {
        self.signature
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// The exact bytes a signature covers: this document, serialized with the
    /// `signature` field removed. Deterministic because the struct has a fixed
    /// field order, the map is a `BTreeMap` and there are no floats.
    pub fn canonical(&self) -> Vec<u8> {
        let mut copy = self.clone();
        copy.signature = None;
        serde_json::to_vec(&copy).unwrap_or_default()
    }

    /// Verify against the configured trust anchors. **A signature is
    /// required**: v3.0.6 removed the unsigned path, because the manifest is
    /// what names the sha256 of every package — an attacker who can rewrite
    /// `latest.json` can rewrite the hashes too, so a hash-only check
    /// authenticates nothing.
    ///
    /// The two refusals are worded differently on purpose: "not signed" is a
    /// publishing mistake, "no trusted key" is a local setup step.
    pub fn verify(&self, keys: &[String]) -> Result<()> {
        let sig = self.signature.as_deref().unwrap_or("").trim();
        if sig.is_empty() {
            return Err(UpdateError::Signature(
                "the release manifest is not signed (latest.json must carry a `signature`)".into(),
            ));
        }
        if keys.is_empty() {
            return Err(UpdateError::Signature(
                "the manifest is signed but no trusted update key is configured (`close settings set update-pubkey <64-hex>`)".into(),
            ));
        }
        verify_ed25519(&self.canonical(), sig, keys)
    }
}

pub(super) fn from_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let b = s.as_bytes();
    for i in (0..b.len()).step_by(2) {
        let hi = (b[i] as char).to_digit(16)? as u8;
        let lo = (b[i + 1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// ed25519 over blake3(canonical manifest) — the same scheme the plugin signer
/// uses, so one keypair policy covers both.
pub fn verify_ed25519(message: &[u8], sig_hex: &str, keys: &[String]) -> Result<()> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let sig_bytes =
        from_hex(sig_hex).ok_or_else(|| UpdateError::Signature("signature is not hex".into()))?;
    let sig = Signature::from_slice(&sig_bytes)
        .map_err(|e| UpdateError::Signature(format!("malformed signature: {e}")))?;
    let digest = blake3::hash(message);
    for key in keys {
        let raw = match from_hex(key) {
            Some(k) if k.len() == 32 => k,
            _ => continue,
        };
        let Ok(arr) = <[u8; 32]>::try_from(raw.as_slice()) else {
            continue;
        };
        let Ok(vk) = VerifyingKey::from_bytes(&arr) else {
            continue;
        };
        if vk.verify(digest.as_bytes(), &sig).is_ok() {
            return Ok(());
        }
    }
    Err(UpdateError::Signature(
        "signature does not match any trusted update key".into(),
    ))
}

/// Trust anchors: `CLOSE_UPDATE_PUBKEYS` (comma separated hex) plus one key per
/// line in `<config>/update/trusted-keys.txt`.
pub fn trusted_keys() -> Vec<String> {
    let mut keys: Vec<String> = std::env::var("CLOSE_UPDATE_PUBKEYS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let path = crate::paths::config_root()
        .join("update")
        .join("trusted-keys.txt");
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if !line.is_empty() {
                keys.push(line.to_string());
            }
        }
    }
    keys
}

/// Where a user puts the public key that signs their updates. One hex key per
/// line; `#` starts a comment. This is the file `close settings set
/// update-pubkey <hex>` writes, and the only trust anchor besides the
/// `CLOSE_UPDATE_PUBKEYS` environment variable.
pub fn trusted_keys_path() -> std::path::PathBuf {
    crate::paths::config_root()
        .join("update")
        .join("trusted-keys.txt")
}

/// `(how many keys are in force, first 12 hex chars of the first one)` — what
/// the settings pane and `close settings show` display instead of the key.
pub fn trusted_key_summary() -> (usize, String) {
    let keys = trusted_keys();
    let prefix = keys
        .first()
        .map(|k| k.chars().take(12).collect::<String>())
        .unwrap_or_default();
    (keys.len(), prefix)
}

impl PackageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            PackageKind::AppBundleZip => "app-bundle-zip",
            PackageKind::PortableZip => "portable-zip",
            PackageKind::AppImage => "appimage",
            PackageKind::Executable => "executable",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "app-bundle-zip" => Some(PackageKind::AppBundleZip),
            "portable-zip" => Some(PackageKind::PortableZip),
            "appimage" => Some(PackageKind::AppImage),
            "executable" => Some(PackageKind::Executable),
            _ => None,
        }
    }
}

/// The kind this build installs. The only platform-divergent decision in the
/// whole state machine — the state machine itself is shared.
pub fn native_kind() -> PackageKind {
    #[cfg(target_os = "macos")]
    {
        PackageKind::AppBundleZip
    }
    #[cfg(target_os = "windows")]
    {
        PackageKind::PortableZip
    }
    #[cfg(target_os = "linux")]
    {
        PackageKind::AppImage
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        // Blocks at `platform_key() == "unsupported"` long before this matters.
        PackageKind::PortableZip
    }
}
