use super::*;

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            repo: String::new(),
            url: String::new(),
            check_hours: 0,
        }
    }
}

impl UpdateConfig {
    pub fn interval_hours(&self) -> u64 {
        if self.check_hours == 0 {
            DEFAULT_CHECK_HOURS
        } else {
            self.check_hours.clamp(1, 168)
        }
    }

    pub fn repo_is_valid(&self) -> bool {
        let mut parts = self.repo.trim().split('/');
        let ok = matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None) if !a.is_empty() && !b.is_empty());
        ok && !self.repo.contains(char::is_whitespace)
    }

    /// A manifest can come from an explicit `url` or from `repo`'s latest release.
    pub fn source(&self) -> Option<ManifestSource> {
        let url = self.url.trim();
        if !url.is_empty() {
            if url.starts_with("https://") || url.starts_with("http://") {
                return Some(ManifestSource::Direct(url.to_string()));
            }
            return None;
        }
        if self.repo_is_valid() {
            return Some(ManifestSource::GitHub(format!(
                "https://api.github.com/repos/{}/releases/latest",
                self.repo.trim()
            )));
        }
        None
    }

    pub fn is_usable(&self) -> bool {
        self.enabled && self.source().is_some()
    }

    /// What the settings surfaces print for `update-source`: the URL, or the
    /// `owner/name` GitHub form, or nothing when no source is named.
    pub fn source_label(&self) -> String {
        if !self.url.trim().is_empty() {
            return self.url.trim().to_string();
        }
        if self.repo_is_valid() {
            return format!("github:{}", self.repo.trim());
        }
        String::new()
    }

    /// Where a user goes when the automatic path failed.
    pub fn manual_url(&self) -> String {
        if !self.url.trim().is_empty() {
            return self.url.trim().to_string();
        }
        if self.repo_is_valid() {
            return format!("https://github.com/{}/releases/latest", self.repo.trim());
        }
        String::new()
    }
}

// ---------------------------------------------------------------------------
// platform identity
// ---------------------------------------------------------------------------

/// This build's platform key, matching the manifest's keys.
pub fn platform_key() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x86_64"
    }
    #[cfg(all(
        target_os = "macos",
        not(any(target_arch = "aarch64", target_arch = "x86_64"))
    ))]
    {
        "macos-unknown"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(all(
        target_os = "windows",
        not(any(target_arch = "aarch64", target_arch = "x86_64"))
    ))]
    {
        "windows-unknown"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "aarch64", target_arch = "x86_64"))
    ))]
    {
        "linux-unknown"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "unsupported"
    }
}

/// OS-family key fallbacks and generic manifest keys, in lookup order, for
/// platforms that have no exact entry of their own.
pub const GENERIC_PLATFORM_KEYS: [&str; 4] = ["generic", "portable", "any", "all"];

/// v5.0.0: resolve which manifest entry serves `current` without hard-coding a
/// platform list. Order: the exact key → the running OS family (`linux`,
/// `windows`, `macos` — e.g. for an unknown architecture) → a generic key
/// (`generic`, `portable`, `any`, `all`). An unknown OS never borrows another
/// OS's family entry; it can only use a generic one.
pub fn resolve_platform_key<'a>(
    platforms: &'a BTreeMap<String, Asset>,
    current: &str,
) -> Option<&'a str> {
    if let Some((k, _)) = platforms.get_key_value(current) {
        return Some(k.as_str());
    }
    let family = current.split('-').next().unwrap_or("");
    if matches!(family, "macos" | "windows" | "linux") {
        if let Some((k, _)) = platforms.get_key_value(family) {
            return Some(k.as_str());
        }
    }
    for g in GENERIC_PLATFORM_KEYS {
        if let Some((k, _)) = platforms.get_key_value(g) {
            return Some(k.as_str());
        }
    }
    None
}

/// Human label for a platform key (the dialog lists every platform).
pub fn platform_label(key: &str) -> &'static str {
    match key {
        "macos-aarch64" => "macOS · Apple Silicon",
        "macos-x86_64" => "macOS · Intel",
        "windows-x86_64" => "Windows · x64",
        "windows-aarch64" => "Windows · ARM64",
        "linux-x86_64" => "Linux · x64",
        "linux-aarch64" => "Linux · ARM64",
        "macos" => "macOS · any architecture",
        "windows" => "Windows · any architecture",
        "linux" => "Linux · any architecture",
        "generic" | "portable" | "any" | "all" => "Generic / portable",
        _ => "unknown platform",
    }
}

/// The `.app` bundle that contains `exe`, if any (macOS layout).
pub fn app_bundle_ancestor(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".app"))
                .unwrap_or(false)
        })
        .map(|p| p.to_path_buf())
}

/// The install ROOT for an executable path: the bundle on macOS, the portable
/// directory on Windows, the AppImage file on Linux.
pub fn install_root_for(exe: &Path) -> PathBuf {
    // v5.0.0: the standalone CLI executables (`close`, `close-mcp`) are their
    // own install root, so an `executable` update swaps exactly that file.
    if let Some(name) = exe.file_name().and_then(|n| n.to_str()) {
        let low = name.to_ascii_lowercase();
        if matches!(low.as_str(), "close" | "close.exe" | "close-mcp" | "close-mcp.exe") {
            return exe.to_path_buf();
        }
    }
    #[cfg(target_os = "macos")]
    {
        app_bundle_ancestor(exe).unwrap_or_else(|| exe.to_path_buf())
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(appimage) = std::env::var_os("APPIMAGE") {
            let p = PathBuf::from(appimage);
            if !p.as_os_str().is_empty() {
                return p;
            }
        }
        exe.parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| exe.to_path_buf())
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "linux")))]
    {
        exe.parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| exe.to_path_buf())
    }
}

/// The running install root, or `None` when the executable path is unknown.
pub fn current_install_root() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .map(|exe| install_root_for(&exe))
}

impl UpdatePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The real location: `<data root>/update`. Sessions, config and keys are
    /// NOT below this path, which is why an update cannot touch them.
    pub fn global() -> Self {
        Self::new(crate::paths::data_root().join("update"))
    }

    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        Ok(())
    }

    pub fn boot_marker(&self, version: &str) -> PathBuf {
        self.root.join(format!("boot-ok-{version}"))
    }

    pub fn failure_marker(&self, version: &str) -> PathBuf {
        self.root.join(format!("failed-{version}"))
    }

    pub fn etag_file(&self) -> PathBuf {
        self.root.join("etag.json")
    }

    pub fn manifest_cache(&self) -> PathBuf {
        self.root.join("manifest-cache.json")
    }

    pub fn install_log(&self) -> PathBuf {
        self.root.join("install.log")
    }

    pub fn install_lock(&self) -> PathBuf {
        self.root.join("install.lock")
    }

    pub fn helper_script_path(&self, cmd: bool) -> PathBuf {
        self.root.join(if cmd {
            "apply-update.cmd"
        } else {
            "apply-update.sh"
        })
    }

    pub fn download_dir(&self, key: &str) -> PathBuf {
        self.root.join("download").join(key)
    }
}

impl FailureRecord {
    pub fn now_after(&self, now: u64) -> u64 {
        if self.at == 0 || now < self.at {
            0
        } else {
            now - self.at
        }
    }
}

/// Parse a `failed-<version>` marker: one `<unix_secs> <reason>` line per
/// failure. Line-oriented so a shell/cmd helper can append without a JSON
/// writer, and so the file stays readable in a bug report.
pub fn parse_failure_log(version: &str, text: &str) -> Option<FailureRecord> {
    let mut count = 0u32;
    let mut at = 0u64;
    let mut reason = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        count += 1;
        let mut parts = line.splitn(2, ' ');
        let ts = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let why = parts.next().unwrap_or("").trim().to_string();
        // The LAST line is the freshest failure.
        at = ts;
        if !why.is_empty() {
            reason = why;
        }
    }
    if count == 0 {
        None
    } else {
        Some(FailureRecord {
            version: version.to_string(),
            count,
            at,
            reason,
        })
    }
}

pub fn read_failure(paths: &UpdatePaths, version: &str) -> Option<FailureRecord> {
    let text = std::fs::read_to_string(paths.failure_marker(version)).ok()?;
    parse_failure_log(version, &text)
}

/// Append one failure. Returns the updated record.
pub fn record_failure(
    paths: &UpdatePaths,
    version: &str,
    reason: &str,
    now: u64,
) -> Result<FailureRecord> {
    use std::io::Write;
    paths.ensure()?;
    let path = paths.failure_marker(version);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(f, "{now} {reason}")?;
    Ok(read_failure(paths, version).unwrap_or(FailureRecord {
        version: version.to_string(),
        count: 1,
        at: now,
        reason: reason.to_string(),
    }))
}

pub fn clear_failure(paths: &UpdatePaths, version: &str) {
    let _ = std::fs::remove_file(paths.failure_marker(version));
}

/// A version that failed [`MAX_FAILURES`] times is never auto-installed again;
/// the UI keeps a manual entry.
pub fn is_blacklisted(record: Option<&FailureRecord>) -> bool {
    record.map(|r| r.count >= MAX_FAILURES).unwrap_or(false)
}

/// The anti-loop rule: after a rollback, the SAME version waits out the cooldown
/// (and a version that failed twice never comes back on its own).
pub fn should_auto_install(record: Option<&FailureRecord>, now: u64) -> bool {
    match record {
        None => true,
        Some(r) if r.count >= MAX_FAILURES => false,
        Some(r) => r.now_after(now) >= RETRY_COOLDOWN_SECS,
    }
}

impl UpdateState {
    pub fn as_str(&self) -> &'static str {
        match self {
            UpdateState::Idle => "idle",
            UpdateState::Checking => "checking",
            UpdateState::Available => "available",
            UpdateState::Downloading => "downloading",
            UpdateState::Verifying => "verifying",
            UpdateState::Staging => "staging",
            UpdateState::Installing => "installing",
            UpdateState::Relaunching => "relaunching",
            UpdateState::Healthy => "healthy",
            UpdateState::RolledBack => "rolled-back",
        }
    }

    /// The user is mid-install: nothing may start a second attempt.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            UpdateState::Checking
                | UpdateState::Downloading
                | UpdateState::Verifying
                | UpdateState::Staging
                | UpdateState::Installing
                | UpdateState::Relaunching
        )
    }
}

/// Illegal transitions are an error, not a silent clamp: a state machine that
/// "just continues" is how a half-installed app gets relaunched.
pub fn transition(from: UpdateState, ev: UpdateEvent) -> Result<UpdateState> {
    use UpdateEvent as E;
    use UpdateState as S;
    let next = match (from, ev) {
        (S::Idle, E::StartCheck) => S::Checking,
        (S::Checking, E::NoUpdate) => S::Idle,
        (S::Checking, E::Found) => S::Available,
        (S::Available, E::StartDownload) => S::Downloading,
        (S::Downloading, E::DownloadOk) => S::Verifying,
        (S::Downloading, E::DownloadFailed) => S::Available,
        (S::Verifying, E::VerifyOk) => S::Staging,
        (S::Verifying, E::VerifyFailed) => S::Available,
        (S::Staging, E::Staged) => S::Installing,
        (S::Staging, E::StageFailed) => S::Available,
        (S::Installing, E::HelperStarted) => S::Relaunching,
        (S::Installing, E::InstallFailed) => S::RolledBack,
        // v3.1.2 (P2-14): a hand-over failure recorded after HelperStarted.
        (S::Relaunching, E::InstallFailed) => S::RolledBack,
        (S::Relaunching, E::BootOk) => S::Healthy,
        (S::Relaunching, E::BootTimeout) => S::RolledBack,
        (S::Available, E::Dismiss) | (S::RolledBack, E::Dismiss) | (S::Healthy, E::Dismiss) => {
            S::Idle
        }
        (S::Checking, E::StartCheck) => S::Checking,
        _ => {
            return Err(UpdateError::Other(format!(
                "illegal update transition: {} + {:?}",
                from.as_str(),
                ev
            )))
        }
    };
    Ok(next)
}

/// Pure rollback decision, shared by the helper (which acts on it) and the app
/// (which records it). `failures` already includes the attempt that just failed.
pub fn recovery_after_health(health_ok: bool, failures: u32) -> Recovery {
    if health_ok {
        Recovery::Keep
    } else if failures >= MAX_FAILURES {
        Recovery::RestoreBackupAndBlock
    } else {
        Recovery::RestoreBackup
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl HttpTransport {
    pub fn new(timeout: std::time::Duration) -> Self {
        Self { timeout }
    }

    pub(super) fn client(&self, url: &str) -> Result<reqwest::blocking::Client> {
        // v3.0 R13-A: an update is egress. The manifest host and the two GitHub
        // asset hosts are auto-allowed from [update]; a download served from a
        // third-party CDN is refused in strict mode with the config line to add.
        crate::net::check("update", url).map_err(|e| UpdateError::Network(e.to_string()))?;
        crate::net::blocking_builder_for("update", url)
            .timeout(self.timeout)
            .user_agent(format!("CloseAgent/{}", crate::CORE_VERSION))
            .build()
            .map_err(|e| UpdateError::Network(e.to_string()))
    }
}

impl Transport for HttpTransport {
    fn fetch(&self, url: &str, etag: Option<&str>) -> Result<Fetched> {
        let client = self.client(url)?;
        let mut req = client
            .get(url)
            .header("Accept", "application/vnd.github+json");
        if let Some(tag) = etag {
            req = req.header("If-None-Match", tag);
        }
        let resp = req
            .send()
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let body = if status == 304 {
            Vec::new()
        } else {
            let r = resp
                .error_for_status()
                .map_err(|e| UpdateError::Network(e.to_string()))?;
            r.bytes()
                .map_err(|e| UpdateError::Network(e.to_string()))?
                .to_vec()
        };
        Ok(Fetched { status, etag, body })
    }

    fn stream(&self, url: &str, sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<()> {
        use std::io::Read;
        let client = self.client(url)?;
        let mut resp = client
            .get(url)
            .send()
            .map_err(|e| UpdateError::Network(e.to_string()))?
            .error_for_status()
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        // 64 KiB: one read per chunk, and the progress callback fires often
        // enough for a visible bar on a 60 MB bundle.
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = resp
                .read(&mut buf)
                .map_err(|e| UpdateError::Network(e.to_string()))?;
            if n == 0 {
                break;
            }
            if !sink(&buf[..n]) {
                return Err(UpdateError::Other("download aborted".into()));
            }
        }
        Ok(())
    }
}

impl Available {
    pub fn asset(&self, key: &str) -> Option<&Asset> {
        self.manifests.get(key)
    }

    /// v5.0.0: the asset that serves this machine (exact platform, then OS
    /// family, then a generic entry), with the manifest key it came from.
    pub fn asset_for_current(&self) -> Option<(&str, &Asset)> {
        let k = resolve_platform_key(&self.manifests, platform_key())?;
        self.manifests.get_key_value(k).map(|(k, v)| (k.as_str(), v))
    }
}

impl UpdateClient {
    pub fn new(cfg: UpdateConfig, current: impl Into<String>) -> Self {
        // Production reads the trust anchors once, here.
        let keys = trusted_keys();
        Self::with_transport(
            cfg,
            current,
            Arc::new(HttpTransport::new(std::time::Duration::from_secs(30))),
        )
        .with_keys(keys)
    }

    /// An injected transport starts with NO trust anchors: a test must name
    /// the keys it trusts instead of inheriting whatever is in this machine's
    /// `<config>/update/trusted-keys.txt`.
    pub fn with_transport(
        cfg: UpdateConfig,
        current: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            cfg,
            current: current.into(),
            transport,
            keys: Vec::new(),
        }
    }

    /// Override the trust anchors (tests, and a caller that already read them).
    pub fn with_keys(mut self, keys: Vec<String>) -> Self {
        self.keys = keys;
        self
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    /// The trust anchors this client verifies against (empty = none).
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    pub fn config(&self) -> &UpdateConfig {
        &self.cfg
    }

    /// Fetch the manifest body, using a cached copy when the server says 304.
    pub(super) fn manifest_bytes(&self, paths: &UpdatePaths, url: &str) -> Result<Option<Vec<u8>>> {
        paths.ensure()?;
        let cached_etag = std::fs::read_to_string(paths.etag_file()).ok();
        let cached_body = std::fs::read(paths.manifest_cache()).ok();
        let (stored_url, etag) = match cached_etag
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        {
            Some(v) => (
                v.get("url")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                v.get("etag")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string()),
            ),
            None => (String::new(), None),
        };
        let etag_to_send = if stored_url == url {
            etag.as_deref()
        } else {
            None
        };
        let fetched = self.transport.fetch(url, etag_to_send)?;
        match fetched.status {
            304 => cached_body
                .map(Some)
                .ok_or_else(|| UpdateError::Network("304 without a cached manifest".into())),
            200..=299 => {
                if let Some(tag) = fetched.etag.clone() {
                    let meta = serde_json::json!({ "url": url, "etag": tag });
                    let _ = std::fs::write(paths.etag_file(), meta.to_string());
                }
                let _ = std::fs::write(paths.manifest_cache(), &fetched.body);
                Ok(Some(fetched.body))
            }
            other => Err(UpdateError::Network(format!("{url}: HTTP {other}"))),
        }
    }

    /// Ask the release source whether something newer exists for this platform.
    pub fn check(&self, paths: &UpdatePaths) -> Result<(CheckOutcome, Option<Available>)> {
        let Some(source) = self.cfg.source() else {
            return Ok((CheckOutcome::NotConfigured, None));
        };
        let manifest_url = match source {
            ManifestSource::Direct(url) => url,
            ManifestSource::GitHub(api) => {
                let fetched = self.transport.fetch(&api, None)?;
                if !(200..=299).contains(&fetched.status) {
                    return Err(UpdateError::Network(format!(
                        "{api}: HTTP {}",
                        fetched.status
                    )));
                }
                let body: serde_json::Value = serde_json::from_slice(&fetched.body)
                    .map_err(|e| UpdateError::Network(format!("release JSON: {e}")))?;
                let assets = body
                    .get("assets")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let url = assets.iter().find_map(|a| {
                    if a.get("name").and_then(|v| v.as_str()) == Some(MANIFEST_ASSET) {
                        a.get("browser_download_url")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                    } else {
                        None
                    }
                });
                match url {
                    // No manifest asset -> this release cannot update anyone.
                    None => return Ok((CheckOutcome::NoManifest, None)),
                    Some(u) => u,
                }
            }
        };
        let Some(bytes) = self.manifest_bytes(paths, &manifest_url)? else {
            return Ok((CheckOutcome::NoManifest, None));
        };
        let manifest = Manifest::parse(&bytes)?;
        manifest.verify(&self.keys)?;
        if !is_newer(&manifest.version, &self.current) {
            return Ok((CheckOutcome::UpToDate, None));
        }
        // v5.0.0: exact platform → OS family → generic manifest key.
        let key = platform_key();
        if resolve_platform_key(&manifest.platforms, key).is_none() {
            return Ok((CheckOutcome::NoManifest, None));
        }
        let blocked = is_blacklisted(read_failure(paths, &manifest.version).as_ref());
        let available = Available {
            version: manifest.version.clone(),
            current: self.current.clone(),
            notes_url: manifest.notes_url.clone(),
            manifests: manifest.platforms.clone(),
            blocked,
        };
        Ok((CheckOutcome::Available, Some(available)))
    }

    /// Stream one asset into `dest_dir`, hashing as it goes. The file only
    /// exists on disk after the hash matches — a bad package is never kept.
    /// `progress(done, total)` returns `false` to abort (the user cancelled).
    pub fn download(
        &self,
        key: &str,
        asset: &Asset,
        dest_dir: &Path,
        progress: &dyn Fn(u64, u64) -> bool,
    ) -> Result<PathBuf> {
        use sha2::{Digest, Sha256};
        let expected = asset.sha256.trim();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(UpdateError::Manifest(format!(
                "{key}: sha256 is missing or malformed"
            )));
        }
        std::fs::create_dir_all(dest_dir)?;
        let name = asset
            .url
            .rsplit('/')
            .next()
            .unwrap_or("package.bin")
            .split(['?', '#'])
            .next()
            .unwrap_or("package.bin")
            .to_string();
        let name = if name.is_empty() || name.contains('/') || name.contains('\\') {
            "package.bin".to_string()
        } else {
            name
        };
        let part = dest_dir.join(format!(".{name}.part"));
        let final_path = dest_dir.join(&name);
        let mut file = std::fs::File::create(&part)?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut sink_err: Option<UpdateError> = None;
        {
            use std::io::Write;
            let mut sink = |chunk: &[u8]| -> bool {
                if asset.size > 0 && written + chunk.len() as u64 > asset.size {
                    sink_err = Some(UpdateError::Size {
                        expected: asset.size,
                        got: written + chunk.len() as u64,
                    });
                    return false;
                }
                hasher.update(chunk);
                if let Err(e) = file.write_all(chunk) {
                    sink_err = Some(UpdateError::Io(e));
                    return false;
                }
                written += chunk.len() as u64;
                if !progress(written, asset.size) {
                    sink_err = Some(UpdateError::Other("download cancelled".into()));
                    return false;
                }
                true
            };
            let streamed = self.transport.stream(&asset.url, &mut sink);
            drop(sink);
            if let Some(e) = sink_err.take() {
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
            streamed?;
        }
        if let Err(e) = file.sync_all() {
            let _ = std::fs::remove_file(&part);
            return Err(UpdateError::Io(e));
        }
        drop(file);
        if asset.size > 0 && written != asset.size {
            let _ = std::fs::remove_file(&part);
            return Err(UpdateError::Size {
                expected: asset.size,
                got: written,
            });
        }
        let got = to_hex(&hasher.finalize());
        if !got.eq_ignore_ascii_case(expected) {
            let _ = std::fs::remove_file(&part);
            return Err(UpdateError::Sha256 {
                expected: expected.to_string(),
                got,
            });
        }
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&part, &final_path)?;
        Ok(final_path)
    }
}

impl InstallPlan {
    /// Where the old tree goes. The backup is NEVER overwritten and never
    /// auto-deleted: if the plain name is already taken (a previous attempt
    /// died mid-swap), a timestamped sibling is used instead, so the only good
    /// copy of the app can never be destroyed by the next attempt.
    pub fn backup(&self) -> PathBuf {
        let mut s = self.install_root.clone().into_os_string();
        s.push(format!(".backup-{}", self.old_version));
        let plain = PathBuf::from(s);
        if !plain.exists() {
            return plain;
        }
        let mut s = self.install_root.clone().into_os_string();
        s.push(format!(".backup-{}-{}", self.old_version, now_secs()));
        PathBuf::from(s)
    }

    pub fn parent(&self) -> PathBuf {
        self.install_root
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn staging_root(&self) -> PathBuf {
        staging_root(&self.install_root)
    }
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: UpdateState::Idle,
            current: crate::CORE_VERSION.to_string(),
            available: None,
            progress: Progress::default(),
            error: None,
            checked_at: 0,
            check_error: None,
            staged: None,
            staged_version: None,
        }
    }
}

impl Status {
    pub fn to_json(&self) -> serde_json::Value {
        let platforms: Vec<serde_json::Value> = self
            .available
            .as_ref()
            .map(|a| {
                a.manifests
                    .iter()
                    .map(|(key, asset)| {
                        serde_json::json!({
                            "key": key,
                            "label": platform_label(key),
                            "current": key == platform_key(),
                            "url": asset.url,
                            "sha256": asset.sha256,
                            "sha256_prefix": asset.sha256_prefix(),
                            "size": asset.size,
                            "kind": asset.kind,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        serde_json::json!({
            "state": self.state.as_str(),
            "current": self.current,
            "platform": platform_key(),
            "platform_label": platform_label(platform_key()),
            "version": self.available.as_ref().map(|a| a.version.clone()),
            "notes_url": self.available.as_ref().map(|a| a.notes_url.clone()).unwrap_or_default(),
            "blocked": self.available.as_ref().map(|a| a.blocked).unwrap_or(false),
            "platforms": platforms,
            "progress": { "done": self.progress.done, "total": self.progress.total },
            "error": self.error,
            "check_error": self.check_error,
            "checked_at": self.checked_at,
            "staged": self.staged.is_some(),
        })
    }
}
