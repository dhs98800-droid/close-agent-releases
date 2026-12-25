use super::*;

impl ConfigHmr {
    pub fn new() -> Self {
        Self::new_inner(None)
    }

    pub fn new_at(root: PathBuf) -> Self {
        Self::new_inner(Some(root))
    }

    pub(super) fn new_inner(root: Option<PathBuf>) -> Self {
        Self {
            root,
            inner: Mutex::new(HmrInner {
                running: false,
                generation: 0,
                reloads: 0,
                failures: 0,
                last_reload_ms: 0,
                last_error: None,
                watched: Vec::new(),
                interval_ms: DEFAULT_HMR_INTERVAL_MS,
                fingerprint: String::new(),
                last_ok: None,
                listeners: HashMap::new(),
                next_listener: 1,
            }),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        }
    }

    pub(super) fn compose(&self) -> Result<Composition, ProfileError> {
        let root = self.root.clone().unwrap_or_else(crate::paths::config_root);
        if self.root.is_some() {
            compose_active_at(&root)
        } else {
            compose_global()
        }
    }

    /// Started watcher? True while the polling thread is alive.
    pub fn is_running(&self) -> bool {
        self.inner.lock().running
    }

    pub fn status(&self) -> HmrStatus {
        let inner = self.inner.lock();
        let profile = inner
            .last_ok
            .as_ref()
            .map(|c| c.report.profile.clone())
            .unwrap_or_else(active_profile_name);
        let bundles = inner
            .last_ok
            .as_ref()
            .map(|c| c.report.bundles.clone())
            .unwrap_or_default();
        HmrStatus {
            running: inner.running,
            generation: inner.generation,
            reloads: inner.reloads,
            failures: inner.failures,
            last_reload_ms: inner.last_reload_ms,
            last_error: inner.last_error.clone(),
            watched_paths: inner
                .watched
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            interval_ms: inner.interval_ms,
            profile,
            bundles,
        }
    }

    /// Last successfully composed snapshot (None before the first success).
    pub fn last_good(&self) -> Option<Composition> {
        self.inner.lock().last_ok.clone()
    }

    /// Register a listener called after every reload attempt (outside the
    /// internal lock). Returns an id for `remove_listener`.
    pub fn add_listener(&self, listener: impl Fn(&ReloadEvent) + Send + Sync + 'static) -> u64 {
        let mut inner = self.inner.lock();
        let id = inner.next_listener;
        inner.next_listener += 1;
        inner.listeners.insert(id, Arc::new(listener));
        id
    }

    pub fn remove_listener(&self, id: u64) -> bool {
        self.inner.lock().listeners.remove(&id).is_some()
    }

    pub(super) fn emit_reload_event(&self, ev: &ReloadEvent) {
        let listeners: Vec<ReloadListener> = {
            let inner = self.inner.lock();
            inner.listeners.values().cloned().collect()
        };
        for l in listeners {
            l(ev);
        }
        let key = if ev.ok {
            CONFIG_RELOADED_EVENT
        } else {
            CONFIG_RELOAD_FAILED_EVENT
        };
        let _ = event_bus().emit(key, ev);
    }

    pub(super) fn record_attempt(&self, result: Result<Composition, ProfileError>) -> ReloadEvent {
        match result {
            Ok(comp) => {
                let report = comp.report.clone();
                let watched = comp.watched_paths.clone();
                let fingerprint = comp.fingerprint.clone();
                let ev = {
                    let mut inner = self.inner.lock();
                    inner.generation += 1;
                    inner.reloads += 1;
                    inner.last_reload_ms = now_ms();
                    inner.last_error = None;
                    inner.watched = watched;
                    inner.fingerprint = fingerprint;
                    let plugin_rows = report.rows.iter().filter(|r| r.kind == "plugin").count();
                    inner.last_ok = Some(comp);
                    ReloadEvent {
                        ok: true,
                        generation: inner.generation,
                        reloads: inner.reloads,
                        failures: inner.failures,
                        at_ms: inner.last_reload_ms,
                        profile: report.profile.clone(),
                        bundles: report.bundles.clone(),
                        layer_count: report.layers.len(),
                        plugin_rows,
                        skipped_bundles: report.skipped_bundles.clone(),
                        error: None,
                    }
                };
                crate::config::Config::invalidate_cache();
                // Reconcile service plugins with profile rows on a best-effort
                // basis; the global service runtime may not be booted yet.
                crate::services::apply_profile_composition(&report);
                self.emit_reload_event(&ev);
                ev
            }
            Err(e) => {
                let err = e.to_string();
                // Keep the last good composition and generation: a malformed
                // edit must not take the running app down.
                let ev = {
                    let mut inner = self.inner.lock();
                    inner.failures += 1;
                    inner.last_reload_ms = now_ms();
                    inner.last_error = Some(err.clone());
                    let (profile, bundles) = match &inner.last_ok {
                        Some(c) => (c.report.profile.clone(), c.report.bundles.clone()),
                        None => (active_profile_name(), Vec::new()),
                    };
                    ReloadEvent {
                        ok: false,
                        generation: inner.generation,
                        reloads: inner.reloads,
                        failures: inner.failures,
                        at_ms: inner.last_reload_ms,
                        profile,
                        bundles,
                        layer_count: inner
                            .last_ok
                            .as_ref()
                            .map(|c| c.report.layers.len())
                            .unwrap_or(0),
                        plugin_rows: inner
                            .last_ok
                            .as_ref()
                            .map(|c| c.report.rows.iter().filter(|r| r.kind == "plugin").count())
                            .unwrap_or(0),
                        skipped_bundles: Vec::new(),
                        error: Some(err.clone()),
                    }
                };
                self.emit_reload_event(&ev);
                ev
            }
        }
    }

    /// Recompose now (synchronously). On failure returns the error and keeps
    /// the previous good snapshot.
    pub fn reload_now(&self) -> Result<ReloadEvent, ProfileError> {
        let result = self.compose();
        match result {
            Ok(comp) => {
                // Validate by deserializing into Config (without keychain reads)
                if let Err(e) = comp.to_config_prefs() {
                    let ev = self.record_attempt(Err(e.clone()));
                    return Err(e);
                }
                Ok(self.record_attempt(Ok(comp)))
            }
            Err(e) => {
                let _ = self.record_attempt(Err(e.clone()));
                Err(e)
            }
        }
    }
}

impl ConfigHmr {
    /// Stop the polling thread and wait for it to exit.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let handle = self.thread.lock().take();
        if let Some(h) = handle {
            let _ = h.join();
        }
        self.inner.lock().running = false;
    }
}

impl ConfigHmr {
    /// Start the polling thread from a shared handle (the supported entry).
    pub fn start_shared(self: &Arc<Self>, interval_ms: u64) {
        let interval = interval_ms.clamp(10, 60_000);
        {
            let mut inner = self.inner.lock();
            if inner.running {
                return;
            }
            inner.running = true;
            inner.interval_ms = interval;
        }
        self.stop.store(false, Ordering::SeqCst);
        match self.compose() {
            Ok(comp) => {
                let mut inner = self.inner.lock();
                inner.watched = comp.watched_paths.clone();
                inner.fingerprint = comp.fingerprint.clone();
                inner.last_ok = Some(comp);
            }
            Err(e) => {
                let root = self.root.clone().unwrap_or_else(crate::paths::config_root);
                let watched = default_watch_paths_for(&root);
                let fingerprint = fingerprint_paths(&watched);
                let mut inner = self.inner.lock();
                inner.last_error = Some(e.to_string());
                inner.failures += 1;
                inner.watched = watched;
                inner.fingerprint = fingerprint;
            }
        }
        let stop = Arc::clone(&self.stop);
        let shared = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("close-config-hmr".into())
            .spawn(move || {
                let mut elapsed = 0u64;
                loop {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    elapsed += 20;
                    if elapsed < interval {
                        continue;
                    }
                    elapsed = 0;
                    let watched = { shared.inner.lock().watched.clone() };
                    if watched.is_empty() {
                        continue;
                    }
                    let current = fingerprint_paths(&watched);
                    let changed = {
                        let inner = shared.inner.lock();
                        current != inner.fingerprint
                    };
                    if !changed {
                        continue;
                    }
                    // If the change fails to compose, remember the failing
                    // fingerprint so the same broken content is not retried in
                    // a loop; the next real edit triggers another attempt.
                    match shared.reload_now() {
                        Ok(_) => {}
                        Err(_) => {
                            let mut inner = shared.inner.lock();
                            inner.fingerprint = current;
                        }
                    }
                }
            })
            .ok();
        *self.thread.lock() = handle;
    }
}

/// Process-wide event bus for configuration reload events.
pub fn event_bus() -> &'static Arc<close_microkernel::events::EventBus> {
    static BUS: OnceLock<Arc<close_microkernel::events::EventBus>> = OnceLock::new();
    BUS.get_or_init(|| Arc::new(close_microkernel::events::EventBus::new()))
}

/// Global HMR coordinator used by the GUI and CLI.
pub fn global_hmr() -> &'static Arc<ConfigHmr> {
    static HMR: OnceLock<Arc<ConfigHmr>> = OnceLock::new();
    HMR.get_or_init(|| Arc::new(ConfigHmr::new()))
}

/// Start the global watcher with the configured interval (env override or
/// default). Idempotent.
pub fn start_global_hmr() {
    let interval = std::env::var(ENV_HMR_INTERVAL_MS)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_HMR_INTERVAL_MS);
    global_hmr().start_shared(interval);
}
