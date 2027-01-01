use super::*;

impl Config {
    /// Load from a TOML file; returns Err if file doesn't exist or parse fails
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            anyhow::bail!("config file not found: {}", path.display());
        }
        let raw = std::fs::read_to_string(path)?;
        // Layered profile/bundle/patch composition applies to the user config
        // only when user layer files exist; every legacy single-file load stays
        // byte-for-byte identical without them.
        let effective = if path == Self::user_data_dir().join("config.toml")
            && crate::profile::user_layers_present()
        {
            crate::profile::compose_document_user(&raw)?
        } else {
            raw
        };
        Self::from_toml_str(&effective)
    }

    /// Parse one TOML document into a Config. Shared by the legacy loader and
    /// the layered profile composition path.
    pub(crate) fn from_toml_str(raw: &str) -> anyhow::Result<Self> {
        let mut cfg: Self = toml::from_str(raw)?;
        for preset in &mut cfg.vendors {
            *preset = preset
                .clone()
                .normalized()
                .map_err(|e| anyhow::anyhow!("invalid [[vendors]] entry '{}': {e}", preset.id))?;
        }
        crate::vendor_presets::validate_catalog(&cfg.vendors)
            .map_err(|e| anyhow::anyhow!("invalid [[vendors]] catalog: {e}"))?;
        cfg.runtime.cache_dir = expand_home(cfg.runtime.cache_dir);
        // P34 fix: a dangling active_profile (points to a profile that no longer
        // exists — e.g. it was deleted without cleanup) would make the runtime
        // and UI attribute the active model to the wrong vendor. Clear it.
        if let Some(m) = cfg.model.as_mut() {
            if let Some(active) = m.active_profile.clone() {
                if !cfg.profiles.iter().any(|p| p.name == active) {
                    m.active_profile = None;
                } else if let Some(prof) = cfg.profiles.iter_mut().find(|p| p.name == active) {
                    // Sync API key from [model] section to active profile if the
                    // profile's key is empty — but ONLY for the same endpoint.
                    // v1.0.113 P1: an unconditional copy sent provider A's key
                    // to provider B whenever a new profile was saved with a
                    // blank key (the "leave blank to keep current" flow).
                    // v4.2.1: a profile backed by its own api_key_ref keeps
                    // that slot even when its plaintext is still empty at parse
                    // time; copying the legacy [model] key here would make the
                    // plaintext win on resolve and resurrect a stale key.
                    if prof.api_key.is_empty()
                        && prof.api_key_ref.is_none()
                        && m.api_key_ref.is_none()
                        && !m.api_key.is_empty()
                        && same_endpoint(&prof.base_url, &m.base_url)
                    {
                        prof.api_key = m.api_key.clone();
                    }
                }
            }
        }
        // Expand environment variables in provider configs
        for provider in &mut cfg.providers {
            if let Some(key) = &mut provider.api_key {
                if let Some(expanded) = expand_env(key) {
                    provider.api_key = Some(expanded);
                }
            }
            if let Some(expanded) = expand_env(&provider.base_url) {
                provider.base_url = expanded;
            }
        }
        // v1.0.72 (audit P1-9): `[[profiles]]` and `[model]` never went through
        // `expand_env`, so `api_key = "${MY_KEY}"` was sent to the provider
        // literally. They get the same treatment as `[[providers]]` now.
        for prof in &mut cfg.profiles {
            if let Some(expanded) = expand_env(&prof.api_key) {
                prof.api_key = expanded;
            }
            if let Some(expanded) = expand_env(&prof.base_url) {
                prof.base_url = expanded;
            }
        }
        if let Some(m) = &mut cfg.model {
            if let Some(expanded) = expand_env(&m.api_key) {
                m.api_key = expanded;
            }
            if let Some(expanded) = expand_env(&m.base_url) {
                m.base_url = expanded;
            }
        }
        // v3.0.10 (core hunt III): [image] is the third provider-shaped section
        // (base_url + api_key) and was skipped by the same expansion pass that
        // covers [[providers]], [[profiles]] and [model]. A placeholder there
        // reached the image endpoint literally.
        if let Some(expanded) = expand_env(&cfg.image.api_key) {
            cfg.image.api_key = expanded;
        }
        if let Some(expanded) = expand_env(&cfg.image.base_url) {
            cfg.image.base_url = expanded;
        }
        // v3.0 R13-B: a key that is a reference is fetched here, once, so every
        // caller downstream still sees a plain `api_key` and no tool has to know
        // the keychain exists. An unresolvable reference is recorded (and
        // logged) instead of quietly becoming "no key".
        cfg.resolve_key_refs();
        // v3.0 R13-A: install the egress policy from this config. `load` is the
        // one funnel every entry point (GUI boot, CLI, app-server, tests) passes
        // through, so the policy cannot be missing in a process that read config.
        cfg.install_net_policy();
        Ok(cfg)
    }

    /// v3.0 R13-A: the hosts this config will actually dial.
    ///
    /// These are auto-allowed in strict mode. A user who adds a profile should
    /// not have to also hand-edit `[net] allow` for a host the app obviously
    /// needs — and if they did, the settings page would be the only way to use a
    /// new model, which is not a security property.
    pub fn provider_hosts(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |url: &str| {
            if let Some(h) = crate::net::host_of(url.trim()) {
                let h = h.trim().to_ascii_lowercase();
                if !h.is_empty() && !out.contains(&h) {
                    out.push(h);
                }
            }
        };
        if let Some(m) = &self.model {
            push(&m.base_url);
        }
        for p in &self.profiles {
            push(&p.base_url);
        }
        for p in &self.providers {
            push(&p.base_url);
        }
        push(&self.image.base_url);
        if let Some(ep) = &self.tools.search_endpoint {
            push(ep);
        }
        for ep in &self.tools.search_endpoints {
            push(ep);
        }
        push(&self.tools.search_url);
        // The update channel: what the user configured, plus the two hosts a
        // GitHub release manifest and its asset are served from.
        push(&self.update.url);
        if !self.update.repo.trim().is_empty() {
            for h in [
                "github.com",
                "api.github.com",
                "objects.githubusercontent.com",
            ] {
                if !out.contains(&h.to_string()) {
                    out.push(h.to_string());
                }
            }
        }
        out
    }

    /// v3.0 R13-A: hand the policy to `net`. Called at the end of every load.
    pub fn install_net_policy(&self) {
        crate::net::install(crate::net::NetPolicy {
            mode: self.net.mode(),
            allow: self.net.allow.clone(),
            providers: self.provider_hosts(),
            allow_local: self.net.allow_local,
        });
    }

    /// Load from the current working directory's `close.toml`
    pub fn load_from_current_dir() -> anyhow::Result<Self> {
        let cwd = std::env::current_dir()?;
        Self::load(&cwd.join("close.toml"))
    }

    /// Load config from the exe's own directory (works regardless of cwd)
    /// Searches the exe directory and up to 3 parent directories for close.toml
    pub fn load_from_exe_dir() -> anyhow::Result<Self> {
        let exe = std::env::current_exe()?;
        let mut dir = exe
            .parent()
            .ok_or_else(|| anyhow::anyhow!("exe has no parent dir"))?;
        for _ in 0..4 {
            let candidate = dir.join("close.toml");
            if candidate.exists() {
                return Self::load(&candidate);
            }
            match dir.parent() {
                Some(parent) => dir = parent,
                None => break,
            }
        }
        anyhow::bail!("close.toml not found in exe directory or its parents")
    }

    /// Load with fallback: user config (~/.close-code/config.toml, the file the
    /// settings wizard writes) → cwd close.toml → exe dir close.toml → defaults.
    /// P27: previously the runtime only looked at cwd/exe close.toml, so changes
    /// saved by the settings UI never took effect (e.g. switching to a local
    /// Ollama model kept hitting the cloud provider).
    pub fn load_auto() -> Self {
        // v3.0 R13-C-1: a config file that EXISTS but does not parse used to be a
        // `warn!` and then defaults — the app looked freshly installed, with the
        // user's providers simply gone, and nothing said why. The error is now
        // recorded (and readable via `last_load_error`), logged at error level,
        // and shown in Settings.
        let user_path = Self::user_data_dir().join("config.toml");
        // A fresh install has no file: that is normal, and it must stay quiet.
        // What must NOT stay quiet is a file that exists and cannot be used.
        if user_path.exists() {
            match Self::load_user_config() {
                Ok(cfg) => {
                    // v3.0 R14-K: a parse that succeeds says nothing about the
                    // keychain. Wiping the reason here turned "keychain locked"
                    // back into "no key configured" on the next read.
                    if key_state() != KeyState::Unavailable {
                        Self::set_last_load_error(None);
                    }
                    return cfg;
                }
                Err(e) => {
                    let reason = format!("{}: {e}", user_path.display());
                    // Keep the reason even if a lower-precedence file loads: the
                    // user's own config is the one they edited.
                    Self::record_load_error(&reason);
                    return Self::load_from_current_dir()
                        .or_else(|_| Self::load_from_exe_dir())
                        .unwrap_or_else(|_| Self::default());
                }
            }
        }
        // No user config file: if the user has any profile layer files
        // (profile dir, home patch, CLOSE_PATCH or CLOSE_PROFILE), compose from
        // built-in defaults + layers instead of the cwd/exe fallback.
        if crate::profile::user_layers_present() {
            match crate::profile::compose_global() {
                Ok(comp) => match comp.to_toml_string() {
                    Ok(raw) => match Self::from_toml_str(&raw) {
                        Ok(cfg) => {
                            Self::set_last_load_error(None);
                            return cfg;
                        }
                        Err(e) => {
                            Self::record_load_error(&format!("layered profile config: {e}"));
                        }
                    },
                    Err(e) => {
                        Self::record_load_error(&format!("layered profile config: {e}"));
                    }
                },
                Err(e) => {
                    Self::record_load_error(&format!("profile composition failed: {e}"));
                }
            }
            return Self::load_from_current_dir()
                .or_else(|_| Self::load_from_exe_dir())
                .unwrap_or_else(|_| Self::default());
        }
        Self::set_last_load_error(None);
        Self::load_from_current_dir()
            .or_else(|_| Self::load_from_exe_dir())
            .unwrap_or_else(|_| {
                // No config anywhere: normal on a first run, and still worth one
                // WARN on stderr — "why is my provider list empty" is answered by
                // this line, not by silence.
                tracing::warn!("no config file found; running on built-in defaults");
                Self::default()
            })
    }

    /// Load the same files as [`Self::load_auto`], WITHOUT resolving key
    /// references.
    ///
    /// v3.0.6 (P2): `ast_scan` only wants `model.python_path`, but `load_auto`
    /// resolves every `api_key_ref` -- it talks to the OS keychain (and can wait
    /// for the seal timeout) to answer a question about which Python executable
    /// exists. Callers that need preferences only use this: same precedence,
    /// same files, no secret access.
    pub fn load_auto_prefs() -> Self {
        let user_path = Self::user_data_dir().join("config.toml");
        if user_path.exists() {
            // Layered profile/bundle/patch composition applies to preference
            // reads too, without resolving any keychain reference.
            if crate::profile::user_layers_present() {
                if let Ok(comp) = crate::profile::compose_global() {
                    if let Ok(cfg) = comp.to_config_prefs() {
                        return cfg;
                    }
                }
            }
            if let Ok(cfg) = Self::load_without_secrets(&user_path) {
                return cfg;
            }
        }
        Self::load_from_current_dir()
            .or_else(|_| Self::load_from_exe_dir())
            .unwrap_or_else(|_| Self::default())
    }

    /// Parse a config file without resolving key references or installing a net
    /// policy. Only for preference-shaped reads.
    pub(super) fn load_without_secrets(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&raw)?;
        Ok(cfg)
    }

    pub(super) fn record_load_error(reason: &str) {
        tracing::error!(
            error = reason,
            "config.toml exists but could not be used; the app is running on defaults or a lower-precedence file, and the user must be told"
        );
        match LAST_LOAD_ERROR.lock() {
            Ok(mut g) => *g = Some(reason.to_string()),
            Err(p) => *p.into_inner() = Some(reason.to_string()),
        }
    }

    /// v3.0 R13-C-1: the last "the file exists but I could not use it" reason.
    pub fn last_load_error() -> Option<String> {
        match LAST_LOAD_ERROR.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    pub(super) fn set_last_load_error(reason: Option<String>) {
        match LAST_LOAD_ERROR.lock() {
            Ok(mut g) => *g = reason,
            Err(p) => *p.into_inner() = reason,
        }
    }

    /// Path to ~/.close-code/ (user config & data directory).
    /// P-fix: `CLOSE_CODE_HOME` overrides the home lookup so tests can isolate
    /// config writes into a temp dir and never touch the real user config.
    pub fn user_data_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("CLOSE_CODE_HOME") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir);
            }
        }
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".close-code")
    }

    /// v3.0.6: the `[tools]` numbers a READ-ONLY scan needs (the search
    /// ceilings), read from a config file WITHOUT resolving a single
    /// `api_key_ref`.
    ///
    /// Why not `load_auto()` here: that path resolves every key reference, so
    /// a `grep_files` call would queue behind the OS keychain — and on macOS
    /// behind an authorization prompt after the binary is re-signed. A search
    /// needs numbers, not secrets.
    ///
    /// Only the `[tools]` table is deserialized, so a hand-written config that
    /// carries nothing else still yields the user's numbers instead of falling
    /// back to defaults on a missing `[kernel]`.
    pub fn tool_limits_from(path: &Path) -> ToolConfig {
        #[derive(serde::Deserialize, Default)]
        struct ToolsOnly {
            #[serde(default)]
            tools: Option<ToolConfig>,
        }
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| toml::from_str::<ToolsOnly>(&raw).ok())
            .and_then(|t| t.tools)
            .unwrap_or_else(|| Config::default().tools)
    }

    /// [`Config::tool_limits_from`] for the user's own `config.toml`.
    pub fn tool_limits() -> ToolConfig {
        Self::tool_limits_from(&Self::user_data_dir().join("config.toml"))
    }

    /// P33: first-run setup — ensure ~/.close-code exists and create a neutral
    /// config if none is present. The model layer is provider-agnostic: NO
    /// vendor provider, base_url or model is pre-selected (the first-run wizard
    /// asks the user to choose). The API key is read from CLOSE_CODE_API_KEY /
    /// CLOSE_OPENAI_API_KEY env vars. H2: NO bundled key — the binary must not
    /// ship credentials; the user enters their key in the settings UI (or via
    /// env) on first run.
    pub fn first_run_setup() -> anyhow::Result<()> {
        let dir = Self::user_data_dir();
        std::fs::create_dir_all(&dir)?;
        let cfg_path = dir.join("config.toml");
        if cfg_path.exists() {
            return Ok(());
        }
        let key = std::env::var("CLOSE_CODE_API_KEY")
            .or_else(|_| std::env::var("CLOSE_OPENAI_API_KEY"))
            .unwrap_or_default();
        let cfg = Config {
            model: Some(ModelConfig {
                // Neutral, vendor-agnostic first run: empty provider/base_url/
                // model_name make the wizard ask the user to choose instead of
                // binding this install to one company's default endpoint.
                provider: String::new(),
                api_key: key,
                api_key_ref: None,
                base_url: String::new(),
                model_name: String::new(),
                temperature: 0.1,
                max_tokens: 8192,
                vision_enabled: true,
                video_enabled: false,
                audio_enabled: false,
                // v3.1.1 (G04): a first run that is written to disk must be
                // safe out of the box (workspace sandbox + smart approval).
                autonomy_level: AutonomyLevel::Balanced,
                trust_mode: false,
                paranoid_mode: false,
                allowlist: vec!["blacklist:path".to_string(), "exfiltration".to_string()],
                theme: "light".to_string(),
                cap_cloud: None,
                cap_local: None,
                python_path: None,
                confirm_timeout_secs: 30,
                // v1.0.61: unlimited by default (None), not a 10k ceiling.
                max_steps: None,
                subagent_max_steps: None,
                active_profile: None,
                max_retries: 3,
                // v1.0.58 (C): do NOT write a fake concrete value — leave it
                // unset (None = auto-detect) so a user's explicit value is always
                // distinguishable from the first-run default.
                context_window: None,
                retry_mode: default_retry_mode(),
                retry_initial_delay_ms: default_retry_initial_delay_ms(),
                retry_max_delay_ms: default_retry_max_delay_ms(),
                retry_jitter_ratio: default_retry_jitter_ratio(),
                wire_api: String::new(),
            }),
            ..Default::default()
        };
        cfg.save(&cfg_path)?;
        tracing::info!(path = %cfg_path.display(), "first-run: created default config");
        Ok(())
    }

    /// Load the user-level config at ~/.close-code/config.toml if present
    /// P30: cached per-process; re-parses only when the file mtime changes.
    pub fn load_user_config() -> anyhow::Result<Self> {
        let path = Self::user_data_dir().join("config.toml");
        // Cache key hashes config.toml AND every profile/bundle/patch layer
        // file, so an edit to any layer invalidates the parsed config while
        // untouched files cost one small content hash (no mtime granularity).
        let fingerprint = crate::profile::user_config_fingerprint(&path);
        // v1.0.72 (audit P1-10 / P2-7): a poisoned mutex used to abort the whole
        // process (`.unwrap()` on a `std::sync::Mutex`) just because another
        // thread panicked while holding the cache. A stale cache is harmless, so
        // poison is recovered instead of being fatal.
        {
            let cache = match USER_CONFIG_CACHE.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some((cached_fp, cached_path, cached)) = cache.as_ref() {
                if *cached_fp == fingerprint && *cached_path == path {
                    return Ok(cached.clone());
                }
            }
        }
        let cfg = match Self::load(&path) {
            Ok(cfg) => cfg,
            Err(e) => {
                // Hot-reload rollback: when layer files are active and a
                // previous good config was cached, keep running on it instead
                // of falling back to defaults. The layer error is surfaced by
                // the HMR status / `last_load_error` path.
                if crate::profile::user_layers_present() {
                    let cache = match USER_CONFIG_CACHE.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if let Some((_, cached_path, cached)) = cache.as_ref() {
                        if *cached_path == path {
                            return Ok(cached.clone());
                        }
                    }
                }
                return Err(e);
            }
        };
        match USER_CONFIG_CACHE.lock() {
            Ok(mut cache) => *cache = Some((fingerprint, path, cfg.clone())),
            Err(poisoned) => *poisoned.into_inner() = Some((fingerprint, path, cfg.clone())),
        }
        Ok(cfg)
    }

    /// Build the compaction engine for this configuration (see [compaction]).
    pub fn compaction_engine(&self) -> crate::compaction_engine::CompactionEngine {
        match self.compaction.as_ref() {
            Some(value) => match crate::compaction_engine::CompactionEngine::from_json(value) {
                Ok(engine) => engine,
                Err(e) => {
                    tracing::warn!(error = %e, "invalid [compaction] configuration; using defaults");
                    crate::compaction_engine::CompactionEngine::default_engine()
                }
            },
            None => crate::compaction_engine::CompactionEngine::default_engine(),
        }
    }

    /// True if a usable model provider is configured (file or env).
    ///
    /// v1.0.113 review N4: a cloud base URL with NO key is not usable. The old
    /// `|| !m.base_url.is_empty()` answered true for the first-run default
    /// (`deepseek` + empty key), so after deleting the last model the app sent
    /// a request to DeepSeek and surfaced a 401 instead of "add a model".
    pub fn has_usable_provider(&self) -> bool {
        fn local(base: &str) -> bool {
            let b = base.to_ascii_lowercase();
            b.contains("127.0.0.1")
                || b.contains("localhost")
                || b.contains("0.0.0.0")
                || b.contains("[::1]")
        }
        let resolver = crate::credentials::CredentialResolver::system();
        let entry_usable = |wire_api: &str,
                            vendor: &str,
                            name: &str,
                            base_url: &str,
                            api_key: &str,
                            api_key_ref: &Option<String>|
         -> bool {
            if !api_key.trim().is_empty() || local(base_url) {
                return true;
            }
            if let Some(reference) = api_key_ref {
                if resolver
                    .resolve_optional(None, Some(reference.as_str()), &[])
                    .ok()
                    .flatten()
                    .is_some()
                {
                    return true;
                }
            }
            let wire = crate::providers::ApiWire::from_parts(wire_api, base_url);
            match wire {
                crate::providers::ApiWire::OpenAi
                | crate::providers::ApiWire::Anthropic
                | crate::providers::ApiWire::Gemini => false,
                crate::providers::ApiWire::Gateway => {
                    let gw = self.gateways.iter().find(|g| {
                        !g.name.is_empty()
                            && (g.name.eq_ignore_ascii_case(vendor.trim())
                                || g.name.eq_ignore_ascii_case(name.trim())
                                || (!g.base_url.is_empty()
                                    && g.base_url.trim_end_matches('/')
                                        == base_url.trim_end_matches('/')))
                    });
                    let base = if !base_url.trim().is_empty() {
                        Some(base_url.to_string())
                    } else if let Some(g) = gw.filter(|g| !g.base_url.trim().is_empty()) {
                        Some(g.base_url.clone())
                    } else {
                        resolver
                            .env_first(&["CLOSE_GATEWAY_BASE_URL"])
                            .map(|(_, v)| v)
                    };
                    let Some(base) = base else {
                        return false;
                    };
                    if local(&base) {
                        return true;
                    }
                    if let Some(g) = gw {
                        let r = g.api_key_env.trim();
                        if !r.is_empty() {
                            if resolver.resolve_ref(r).is_ok() {
                                return true;
                            }
                            if !r.contains(':') && resolver.env_first(&[r]).is_some() {
                                return true;
                            }
                        }
                    }
                    if resolver.env_first(&["CLOSE_GATEWAY_KEY"]).is_some() {
                        return true;
                    }
                    if let Some(g) = gw {
                        if !g.name.trim().is_empty() {
                            let env = format!(
                                "{}_API_KEY",
                                g.name
                                    .trim()
                                    .to_ascii_uppercase()
                                    .replace('-', "_")
                                    .replace('.', "_")
                            );
                            if resolver.env_first(&[env.as_str()]).is_some() {
                                return true;
                            }
                        }
                    }
                    false
                }
            }
        };
        if let Some(m) = &self.model {
            if entry_usable(
                &m.wire_api,
                &m.provider,
                "user-model",
                &m.base_url,
                &m.api_key,
                &m.api_key_ref,
            ) {
                return true;
            }
        }
        if self.profiles.iter().any(|p| {
            entry_usable(
                &p.wire_api,
                &p.vendor,
                &p.name,
                &p.base_url,
                &p.api_key,
                &p.api_key_ref,
            )
        }) {
            return true;
        }
        for p in &self.providers {
            let key = p.api_key.clone().unwrap_or_default();
            if entry_usable(&p.wire_api, &p.id, &p.id, &p.base_url, &key, &p.api_key_ref) {
                return true;
            }
        }
        // env fallback
        std::env::var("CLOSE_CODE_API_KEY")
            .map(|k| !k.is_empty())
            .unwrap_or(false)
            || std::env::var("CLOSE_OPENAI_API_KEY")
                .map(|k| !k.is_empty())
                .unwrap_or(false)
    }

    /// Save to a TOML file.
    ///
    /// v1.0.113: every write invalidates the parsed-config cache immediately.
    /// Relying on mtime alone meant a same-tick write (settings save followed
    /// by a profile list GET) could serve the OLD `[[profiles]]` — the
    /// "I added a model but the list still shows the old one" bug.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        self.save_reporting(path).map(|_| ())
    }

    /// save(), returning the sentences the caller should put in front of the user.
    ///
    /// v3.0 R13-B: seal plaintext keys into the keychain BEFORE serialising, on a
    /// copy so the in-memory value the caller still holds is unchanged. Every
    /// write path in the product (settings POST, profile add/delete, image pane,
    /// CLI) goes through here, so "the file never holds a key" is one rule in one
    /// place rather than nine call sites that each remember.
    ///
    /// v3.0 R17-B: sealing is bounded (1.5 s). When the keychain does not answer,
    /// the save still SUCCEEDS and the key stays in the file as plaintext — the
    /// only honest outcome — but the user has to be told. Those warnings used to
    /// reach the log and nothing else, so a refused keychain looked exactly like a
    /// saved one. This variant returns them; `save` keeps the old signature for
    /// the call sites that have no pane to show them in.
    pub fn save_reporting(&self, path: &Path) -> anyhow::Result<Vec<String>> {
        let mut sealed = self.clone();
        let warnings = sealed.seal_key_refs();
        for w in &warnings {
            // v5.3.1: a keychain that refused a write is a warning, not a
            // process error; the save still succeeded.
            tracing::warn!(target: "secrets", "{}", w);
        }
        sealed.write_atomic(path)?;
        Ok(warnings)
    }

    /// v3.0 R20: save WITHOUT sealing the plaintext keys into the keychain.
    ///
    /// "Temporary local plaintext" writes a key into config.toml on purpose, and the
    /// ordinary save seals every plaintext key it finds — so it would move
    /// that key back into the keychain one save later and undo the user's
    /// choice without asking. This variant writes the file as it is.
    pub fn save_plaintext(&self, path: &Path) -> anyhow::Result<()> {
        self.write_atomic(path)?;
        Ok(())
    }

    /// The atomic write both save paths use.
    ///
    /// v1.0.121 (review P0-1): never truncate the live file in place.
    ///
    /// `fs::write` truncates first, so a crash, a full disk or a panic mid
    /// serialisation left the user with a half-written config — and because
    /// the NEXT read then fails to parse, every setting looked "reset".
    /// Write a sibling temp file, fsync it, keep one `.bak`, then rename over
    /// the original: rename is atomic on every platform we ship.
    pub(super) fn write_atomic(&self, path: &Path) -> anyhow::Result<()> {
        // v3.0.6 (P1): a save used to rewrite the WHOLE file from the struct, so
        // every key this build does not know about -- another tool's table, a
        // field from a newer build, a hand-added knob -- was deleted. The
        // serialized document is now merged with the unknown keys of the file on
        // disk; see merge_unknown_keys.
        let raw = self.serialized_with_unknown_keys(path)?;
        // v1.0.121 (review P0-1): never truncate the live file in place.
        //
        // `fs::write` truncates first, so a crash, a full disk or a panic mid
        // serialisation left the user with a half-written config — and because
        // the NEXT read then fails to parse, every setting looked "reset".
        // Write a sibling temp file, fsync it, keep one `.bak`, then rename over
        // the original: rename is atomic on every platform we ship.
        // v3.0.6 (P1): the temp name was the FIXED `<path>.toml.tmp`, so two
        // saves in flight at once wrote the same file: each truncated the other,
        // and the second rename published a mix of both documents. The name now
        // carries a counter and is claimed with create_new, so a collision
        // retries instead of sharing.
        let (tmp, mut f) = Self::claim_tmp(path)?;
        {
            use std::io::Write;
            f.write_all(raw.as_bytes())?;
            // A rename without a flush can land an empty file after a crash.
            f.sync_all()?;
        }
        if path.exists() {
            let bak = path.with_extension("toml.bak");
            // Best-effort: a failed backup must not block the save.
            let _ = std::fs::copy(path, bak);
        }
        std::fs::rename(&tmp, path)?;
        Self::invalidate_cache();
        Ok(())
    }

    /// Claim a uniquely named temp file next to `path`.
    ///
    /// v3.0.6 (P1). Two processes (or two settings saves) publishing at once
    /// must never share a temp path: with a fixed name, the second writer's
    /// `create` truncates the first one's bytes and whichever rename runs second
    /// publishes a document that is neither.
    pub(super) fn claim_tmp(path: &Path) -> anyhow::Result<(std::path::PathBuf, std::fs::File)> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        for _ in 0..1_000u32 {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let tmp = path.with_extension(format!("toml.{}.{stamp}.{n}.tmp", std::process::id()));
            // v3.1.2 (P2-17): the temp file holds the config including any
            // plaintext key. It used to be created with default permissions
            // (0644 under the usual umask) and then renamed over the 0600
            // original, silently widening its mode. Create it 0600 on unix.
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&tmp) {
                Ok(file) => return Ok((tmp, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("no free temporary name next to {}", path.display())
    }

    /// Serialize this configuration, keeping every UNKNOWN key the file on disk
    /// already carries.
    ///
    /// v3.0.6 (P1). serde ignores unknown fields on read, and a save rewrites the
    /// whole document, so a key this build never heard of (another tool's
    /// section, a field from a newer build, an operator's own knob) was deleted
    /// by the next settings save. `merge_unknown_keys` puts them back.
    pub(super) fn serialized_with_unknown_keys(&self, path: &Path) -> anyhow::Result<String> {
        let mut doc = match toml::Value::try_from(self)? {
            toml::Value::Table(table) => table,
            _ => anyhow::bail!("the configuration did not serialize to a TOML table"),
        };
        if let Ok(previous_raw) = std::fs::read_to_string(path) {
            if let Ok(toml::Value::Table(previous)) = toml::from_str::<toml::Value>(&previous_raw) {
                merge_unknown_keys(&mut doc, &previous, true);
            }
        }
        // TOML has no null, so any Option field that is None is omitted from
        // the serialized table and merge_unknown_keys copies the OLD value back
        // from disk. v3.0.11 fixed only `active_profile`; v4.2.0 extends the
        // same rule to every clearable field. Otherwise `settings set
        // python-path auto`, `max-steps 0` (unlimited), `cap-cloud auto`,
        // `search-endpoint none`, `context` reset and clearing a keyring
        // reference silently kept the old value — the CLI, the GUI and
        // `models edit` all wrote `None` that never reached the file.
        if let Some(model) = self.model.as_ref() {
            if let Some(toml::Value::Table(table)) = doc.get_mut("model") {
                for (key, is_none) in [
                    ("active_profile", model.active_profile.is_none()),
                    ("python_path", model.python_path.is_none()),
                    ("max_steps", model.max_steps.is_none()),
                    ("subagent_max_steps", model.subagent_max_steps.is_none()),
                    ("context_window", model.context_window.is_none()),
                    ("cap_cloud", model.cap_cloud.is_none()),
                    ("cap_local", model.cap_local.is_none()),
                    ("api_key_ref", model.api_key_ref.is_none()),
                ] {
                    if is_none {
                        table.remove(key);
                    }
                }
            }
        }
        if let Some(tools) = doc.get_mut("tools").and_then(|value| value.as_table_mut()) {
            if self.tools.search_endpoint.is_none() {
                tools.remove("search_endpoint");
            }
            if self.tools.default_preset.is_none() {
                tools.remove("default_preset");
            }
        }
        if self.image.api_key_ref.is_none() {
            if let Some(image) = doc.get_mut("image").and_then(|value| value.as_table_mut()) {
                image.remove("api_key_ref");
            }
        }
        Ok(toml::to_string_pretty(&toml::Value::Table(doc))?)
    }

    /// Load the user config **for a write path**.
    ///
    /// v1.0.121 (review P0-1): the write handlers used
    /// `load_user_config().unwrap_or_default()`, so a single parse error (a
    /// duplicated `[model]` table, a stray quote) produced a DEFAULT config that
    /// was then saved over the real file — api_key, profiles, workspace and the
    /// allowlist silently gone, with no backup.
    ///
    /// A read may fall back to defaults; a write must never do that. This returns
    /// the parse error instead, and the caller refuses to save.
    pub fn load_for_write() -> anyhow::Result<Self> {
        let path = Self::user_data_dir().join("config.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)?;
        match toml::from_str::<Self>(&raw) {
            // v3.0 R13-B: the write path needs the RESOLVED keys too.
            //
            // Without this, a settings save saw every profile's key as empty
            // (the file only holds `api_key_ref`), so "leave the key field blank
            // to keep it" silently produced a keyless profile — the very
            // regression `blank_key_is_only_inherited_for_the_same_endpoint`
            // exists to catch.
            Ok(mut cfg) => {
                cfg.resolve_key_refs();
                Ok(cfg)
            }
            Err(e) => {
                // Point at the usual culprit so the message is actionable.
                let mut hint = String::new();
                if let Some(dup) = duplicate_table_header(&raw) {
                    hint = format!(
                        " (the table [{dup}] is defined more than once; TOML allows it only once)"
                    );
                }
                anyhow::bail!("{} could not be parsed: {e}{hint}", path.display())
            }
        }
    }

    /// Drop the per-process parsed-config cache. Called by `save()` and by the
    /// GUI after a settings mutation so the next read is guaranteed fresh.
    pub fn invalidate_cache() {
        match USER_CONFIG_CACHE.lock() {
            Ok(mut cache) => *cache = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }
}
