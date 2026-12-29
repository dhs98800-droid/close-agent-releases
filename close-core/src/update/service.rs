use super::*;

pub fn is_setting_key(key: &str) -> bool {
    SETTING_KEYS.contains(&key)
}

/// Apply one update setting to `cfg` (and, for `update-pubkey`, to the trust
/// anchor file). Returns a sentence describing what was stored; `Err` is a
/// message for the caller, and nothing is changed when it is returned.
///
/// Deliberately absent: any key that weakens verification. An update that can
/// skip its signature is an update anybody on the path can write.
pub fn apply_setting(
    cfg: &mut UpdateConfig,
    key: &str,
    value: &str,
) -> std::result::Result<String, String> {
    let v = value.trim();
    match key {
        "auto-update" => {
            let on = match v.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "yes" => true,
                "off" | "false" | "0" | "no" => false,
                _ => return Err(format!("auto-update must be on | off (got `{v}`)")),
            };
            cfg.enabled = on;
            Ok(if on {
                "automatic updates on".to_string()
            } else {
                "automatic updates off".to_string()
            })
        }
        "update-check-hours" => {
            let hours = if v.is_empty() {
                0
            } else {
                v.parse::<u64>().map_err(|_| {
                    format!("update-check-hours needs whole hours (got `{v}`); 0 = the {DEFAULT_CHECK_HOURS} h default")
                })?
            };
            if hours > 168 {
                return Err(format!(
                    "update-check-hours is at most 168 (one week); got {hours}"
                ));
            }
            cfg.check_hours = hours;
            Ok(format!("check every {} h", cfg.interval_hours()))
        }
        "update-source" => {
            if matches!(v.to_ascii_lowercase().as_str(), "" | "none" | "off") {
                cfg.url.clear();
                cfg.repo.clear();
                return Ok("no release source configured".to_string());
            }
            if v.starts_with("https://") || v.starts_with("http://") {
                cfg.url = v.to_string();
                cfg.repo.clear();
                return Ok(format!("release manifest: {v}"));
            }
            let mut parts = v.split('/');
            let owner_name = matches!(
                (parts.next(), parts.next(), parts.next()),
                (Some(a), Some(b), None) if !a.is_empty() && !b.is_empty()
            );
            if owner_name && !v.contains(char::is_whitespace) {
                cfg.repo = v.to_string();
                cfg.url.clear();
                return Ok(format!("release source: GitHub {v}"));
            }
            Err(format!(
                "update-source must be the https:// URL of latest.json or a GitHub `owner/name` (got `{v}`)"
            ))
        }
        "update-pubkey" => {
            let path = trusted_keys_path();
            if matches!(v.to_ascii_lowercase().as_str(), "" | "none" | "clear" | "-") {
                return match std::fs::remove_file(&path) {
                    Ok(()) => Ok("trusted update key removed".to_string()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Ok("no trusted update key was configured".to_string())
                    }
                    Err(e) => Err(format!("could not remove {}: {e}", path.display())),
                };
            }
            if v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!(
                    "update-pubkey must be the ed25519 PUBLIC key as 64 hex characters (got {} characters)",
                    v.len()
                ));
            }
            let lower = v.to_ascii_lowercase();
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
            }
            let existing = std::fs::read_to_string(&path).unwrap_or_default();
            let already = existing.lines().any(|line| {
                line.split('#')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case(&lower)
            });
            let mut body = existing;
            if !already {
                if !body.is_empty() && !body.ends_with('\n') {
                    body.push('\n');
                }
                body.push_str(&lower);
                body.push('\n');
                std::fs::write(&path, body)
                    .map_err(|e| format!("could not write {}: {e}", path.display()))?;
            }
            let (count, prefix) = trusted_key_summary();
            Ok(format!(
                "trusted update key {prefix}… {} ({count} in force)",
                if already { "already present" } else { "added" }
            ))
        }
        _ => Err(format!(
            "`{key}` is not an update setting (known: {})",
            SETTING_KEYS.join(" ")
        )),
    }
}

impl Service {
    pub fn new(paths: UpdatePaths) -> Arc<Self> {
        Arc::new(Self {
            inner: parking_lot::Mutex::new(Status::default()),
            paths,
            install_root: parking_lot::Mutex::new(None),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            lock: parking_lot::Mutex::new(None),
            make_client: Box::new(|| {
                let cfg = crate::config::Config::load_user_config()
                    .map(|c| c.update)
                    .unwrap_or_default();
                UpdateClient::new(cfg, crate::CORE_VERSION)
            }),
        })
    }

    /// Test/local hook: build a service whose client is fully injected.
    pub fn with_client(
        paths: UpdatePaths,
        make_client: Box<dyn Fn() -> UpdateClient + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: parking_lot::Mutex::new(Status::default()),
            paths,
            install_root: parking_lot::Mutex::new(None),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            lock: parking_lot::Mutex::new(None),
            make_client,
        })
    }

    /// Abort a running download. The partial file is deleted by the downloader.
    pub fn cancel_download(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Give the install lock back after a failed hand-over (a stranded lock
    /// would block the next attempt for [`INSTALL_LOCK_STALE_SECS`]).
    pub fn release_install_lock(&self) {
        *self.lock.lock() = None;
    }

    /// v3.1.2 (P2-14): the helper really was spawned; the process is about to
    /// exit and the helper is relaunching the new build.
    pub fn record_helper_started(&self) {
        self.advance(UpdateEvent::HelperStarted);
    }

    /// v3.1.2 (P2-14): an install could not be handed over (helper spawn or
    /// planning failed). Leave the busy state and record why, so auto-update
    /// checks and a user retry are not blocked for the rest of the process.
    pub fn abort_install(&self, error: &str) {
        self.advance(UpdateEvent::InstallFailed);
        self.set(|s| {
            s.error = Some(error.to_string());
        });
    }

    pub fn paths(&self) -> &UpdatePaths {
        &self.paths
    }

    /// Point the installer at a specific install root (tests / portable runs).
    pub fn set_install_root(&self, root: PathBuf) {
        *self.install_root.lock() = Some(root);
    }

    pub fn install_root(&self) -> Option<PathBuf> {
        self.install_root
            .lock()
            .clone()
            .or_else(current_install_root)
    }

    pub fn status(&self) -> Status {
        self.inner.lock().clone()
    }

    pub(super) fn set(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.inner.lock());
    }

    /// Applies one event; an illegal transition is recorded, not propagated.
    pub(super) fn advance(&self, ev: UpdateEvent) {
        let mut st = self.inner.lock();
        match transition(st.state, ev) {
            Ok(next) => st.state = next,
            Err(e) => tracing::warn!(error = %e, "update state machine refused a transition"),
        }
    }

    /// Check once. Network/parse failures land in `check_error` and keep the
    /// state at `idle` — a failed check is not an error the user must see.
    pub fn check_now(&self, force: bool) -> Status {
        let client = (self.make_client)();
        if !client.config().is_usable() {
            self.set(|s| {
                s.state = UpdateState::Idle;
                s.available = None;
                s.check_error = None;
            });
            return self.status();
        }
        if !force && self.inner.lock().state.is_busy() {
            return self.status();
        }
        self.set(|s| {
            s.state = UpdateState::Idle;
            s.error = None;
        });
        self.advance(UpdateEvent::StartCheck);
        let out = client.check(&self.paths);
        let now = now_secs();
        match out {
            Ok((CheckOutcome::Available, Some(a))) => {
                self.set(|s| {
                    s.available = Some(a);
                    s.checked_at = now;
                    s.check_error = None;
                });
                self.advance(UpdateEvent::Found);
            }
            Ok((CheckOutcome::UpToDate, _)) | Ok((CheckOutcome::NoManifest, _)) => {
                self.set(|s| {
                    s.available = None;
                    s.checked_at = now;
                    s.check_error = None;
                });
                self.advance(UpdateEvent::NoUpdate);
            }
            Ok((CheckOutcome::NotConfigured, _)) => {
                self.set(|s| {
                    s.available = None;
                    s.check_error = None;
                });
                self.advance(UpdateEvent::NoUpdate);
            }
            // `Available` without a payload cannot happen; treat it as nothing.
            Ok((CheckOutcome::Available, None)) => {
                self.set(|s| {
                    s.available = None;
                    s.checked_at = now;
                });
                self.advance(UpdateEvent::NoUpdate);
            }
            Err(e) => {
                tracing::info!(error = %e, "update check failed (silent)");
                self.set(|s| {
                    s.checked_at = now;
                    s.check_error = Some(e.to_string());
                });
                self.advance(UpdateEvent::NoUpdate);
            }
        }
        self.status()
    }

    /// v3.0.6: re-verify the cached release manifest immediately before the
    /// bytes are used, with the trust anchors that are in force RIGHT NOW.
    ///
    /// `check` already verified it once; this second look is what makes
    /// "the check passed an hour ago" insufficient. Between the two the keys
    /// can change (a user removes one, a profile switch), and the cached file
    /// itself is writable — a manifest that no longer verifies must stop the
    /// install, not be remembered as having passed.
    pub(super) fn reverify_offer(&self, client: &UpdateClient, version: &str) -> Result<()> {
        let bytes = std::fs::read(self.paths.manifest_cache()).map_err(|e| {
            UpdateError::Signature(format!(
                "the signed release manifest is missing from the update cache ({e}); check again"
            ))
        })?;
        let manifest = Manifest::parse(&bytes)?;
        manifest.verify(client.keys())?;
        if manifest.version != version {
            return Err(UpdateError::Signature(format!(
                "the cached manifest is for {} but {version} is being installed",
                manifest.version
            )));
        }
        Ok(())
    }

    /// Download + verify + unpack the asset for `key`, leaving a staged tree the
    /// installer can hand to the helper. Runs on the caller's thread.
    pub fn download(&self, key: &str) -> Result<PathBuf> {
        let version = {
            let st = self.inner.lock();
            let Some(av) = st.available.clone() else {
                return Err(UpdateError::Other("no update is available".into()));
            };
            if is_blacklisted(read_failure(&self.paths, &av.version).as_ref()) {
                return Err(UpdateError::Blacklisted(av.version.clone(), MAX_FAILURES));
            }
            av.version
        };
        let client = (self.make_client)();
        if let Err(e) = self.reverify_offer(&client, &version) {
            self.set(|s| s.error = Some(e.to_string()));
            return Err(e);
        }
        let asset = {
            let st = self.inner.lock();
            st.available
                .as_ref()
                .and_then(|a| a.asset(key).cloned())
                .ok_or_else(|| UpdateError::Unsupported(key.to_string()))?
        };
        self.set(|s| {
            s.progress = Progress {
                done: 0,
                total: asset.size,
            };
            s.error = None;
            s.staged = None;
            s.staged_version = None;
        });
        self.cancelled
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.advance(UpdateEvent::StartDownload);
        let install_root = self
            .install_root()
            .ok_or_else(|| UpdateError::Other("cannot resolve the install path".into()))?;
        let stage_root = ensure_staging(&install_root)?;
        let download_dir = stage_root.join(format!("{version}-{}", platform_key()));
        let _ = std::fs::remove_dir_all(&download_dir);
        std::fs::create_dir_all(&download_dir)?;
        let pkg = match client.download(key, &asset, &download_dir, &|done, total| {
            self.set(|s| s.progress = Progress { done, total });
            !self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
        }) {
            Ok(p) => p,
            Err(e) => {
                // A cancel is not a failure: the user asked for it, so the UI
                // goes back to "available" with no error text.
                if self.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    self.set(|s| s.error = None);
                } else {
                    self.set(|s| s.error = Some(e.to_string()));
                }
                self.advance(UpdateEvent::DownloadFailed);
                return Err(e);
            }
        };
        self.advance(UpdateEvent::DownloadOk);
        self.advance(UpdateEvent::VerifyOk);
        // Unpack (or, for an AppImage, keep the verified file as-is).
        let prepared = match PackageKind::parse(&asset.kind) {
            Some(PackageKind::AppImage) | Some(PackageKind::Executable) => pkg.clone(),
            Some(kind) => {
                let bytes = std::fs::read(&pkg)?;
                let unpack = download_dir.join("unpacked");
                let _ = std::fs::remove_dir_all(&unpack);
                let extracted = match extract_zip(&bytes, &unpack) {
                    Ok(e) => e,
                    Err(e) => {
                        self.set(|s| s.error = Some(e.to_string()));
                        self.advance(UpdateEvent::StageFailed);
                        return Err(e);
                    }
                };
                tracing::info!(
                    files = extracted.files.len(),
                    dirs = extracted.dirs.len(),
                    "staged update unpacked"
                );
                match locate_staged(&unpack, kind) {
                    Ok(p) => p,
                    Err(e) => {
                        self.set(|s| s.error = Some(e.to_string()));
                        self.advance(UpdateEvent::StageFailed);
                        return Err(e);
                    }
                }
            }
            None => {
                let e = UpdateError::Manifest(format!("kind {:?} is unknown", asset.kind));
                self.set(|s| s.error = Some(e.to_string()));
                self.advance(UpdateEvent::StageFailed);
                return Err(e);
            }
        };
        self.set(|s| {
            s.staged = Some(prepared.clone());
            s.staged_version = Some(version.clone());
        });
        self.advance(UpdateEvent::Staged);
        Ok(prepared)
    }

    /// Build the plan and the helper script for the staged package. Does not
    /// spawn anything: the HTTP layer spawns, then exits.
    pub fn prepare_install(&self) -> Result<(InstallPlan, String)> {
        let st = self.inner.lock().clone();
        let staged = st.staged.clone().ok_or(UpdateError::NotStaged)?;
        let version = st.staged_version.clone().ok_or(UpdateError::NotStaged)?;
        self.reverify_offer(&(self.make_client)(), &version)?;
        if is_blacklisted(read_failure(&self.paths, &version).as_ref()) {
            return Err(UpdateError::Blacklisted(version, MAX_FAILURES));
        }
        let install_root = self
            .install_root()
            .ok_or_else(|| UpdateError::Other("cannot resolve the install path".into()))?;
        // Shape check: a .app / portable install is a DIRECTORY, an AppImage is
        // a FILE. A GUI started from a plain build directory (`cargo tauri dev`,
        // a standalone `close-gui`) must refuse instead of swapping a binary
        // for a bundle.
        // v5.0.0: the package kind comes from the manifest asset that serves
        // this platform (falling back to the native kind), so an `executable`
        // asset installs as a file and a bundle/portable asset as a directory.
        let staged_kind = st
            .available
            .as_ref()
            .and_then(|a| a.asset_for_current())
            .and_then(|(_, asset)| PackageKind::parse(&asset.kind))
            .unwrap_or_else(native_kind);
        let root_is_dir = install_root.is_dir();
        match staged_kind {
            PackageKind::AppImage | PackageKind::Executable => {
                if root_is_dir {
                    return Err(UpdateError::NotAnInstallTree(format!(
                        "{} is a directory, not a single-file package",
                        install_root.display()
                    )));
                }
            }
            _ => {
                if !root_is_dir {
                    return Err(UpdateError::NotAnInstallTree(format!(
                        "{} is not an application directory; run the installed app to update it",
                        install_root.display()
                    )));
                }
            }
        }
        // Permission probe before ANY rename: on a read-only volume the helper
        // would otherwise move the old tree aside and then fail to place the
        // new one.
        let parent = install_root
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| install_root.clone());
        probe_writable(&parent)?;
        ensure_staging(&install_root)?;
        // One install at a time, across windows and the CLI. Taken LAST, so a
        // refusal above never leaves a lock behind.
        {
            let mut held = self.lock.lock();
            if held.is_none() {
                *held = Some(acquire_install_lock(&self.paths, now_secs())?);
            }
        }
        // The boot marker belongs to the NEW version: it is the handshake the
        // helper polls before it decides "healthy" or "roll back".
        let boot_marker = self.paths.boot_marker(&version);
        let failed_marker = self.paths.failure_marker(&version);
        let plan = InstallPlan {
            kind: staged_kind,
            install_root,
            staged,
            version: version.clone(),
            old_version: crate::CORE_VERSION.to_string(),
            pid: std::process::id(),
            log: self.paths.install_log(),
            boot_marker,
            failed_marker,
            boot_timeout: BOOT_MARKER_TIMEOUT_SECS,
        };
        self.advance(UpdateEvent::StartInstall);
        // v3.1.2 (P2-14): do NOT advance to Relaunching here. The helper has
        // not been spawned yet; the caller reports the successful spawn with
        // record_helper_started(), and a failed spawn calls abort_install()
        // so the service does not stay busy forever.
        let script = helper_script(&plan);
        Ok((plan, script))
    }

    /// First check 10 s after launch, then every `check_hours`.
    ///
    /// When something newer exists AND this version is allowed to update
    /// (`should_auto_install`: not blocked, cooldown over), the package is
    /// downloaded and staged in the background so the chip can offer a
    /// one-click "install now". The RESTART is never automatic — this is a
    /// coding agent that may be in the middle of a task.
    pub fn start_scheduler(self: &Arc<Self>) {
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("update-scheduler".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(FIRST_CHECK_DELAY_SECS));
                loop {
                    let hours = {
                        let c = (me.make_client)();
                        c.config().interval_hours()
                    };
                    let _ = me.check_now(false);
                    me.auto_stage();
                    std::thread::sleep(std::time::Duration::from_secs(hours * 3600));
                }
            })
            .ok();
    }

    /// Download + stage the offered version when policy allows it. Errors land
    /// in the log and in `status.error`; nothing is shown to the user for a
    /// background attempt that fails before an install is requested.
    pub(super) fn auto_stage(&self) {
        let st = self.status();
        if st.state != UpdateState::Available {
            return;
        }
        let Some(avail) = st.available.as_ref() else {
            return;
        };
        let record = read_failure(&self.paths, &avail.version);
        if !should_auto_install(record.as_ref(), now_secs()) {
            tracing::info!(
                version = %avail.version,
                "update is available but policy says not to prepare it (blocked or cooling down)"
            );
            return;
        }
        let Some((key, _)) = avail.asset_for_current() else {
            return;
        };
        let key = key.to_string();
        tracing::info!(version = %avail.version, "preparing the update in the background");
        if let Err(e) = self.download(&key) {
            tracing::info!(error = %e, "background update preparation failed (silent)");
        }
    }
}
