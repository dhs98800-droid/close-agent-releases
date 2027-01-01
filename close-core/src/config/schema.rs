use super::*;

impl KeyState {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyState::Deferred => "reading",
            KeyState::Ready => "ready",
            KeyState::Unavailable => "unavailable",
        }
    }
}

impl KeyPrewarm {
    pub fn is_ready(&self) -> bool {
        self.state == KeyState::Ready
    }
}

impl ImageConfig {
    /// Configured enough to attempt a call.
    pub fn is_configured(&self) -> bool {
        !self.base_url.trim().is_empty() && !self.model.trim().is_empty()
    }

    /// The size to ask for, defaulting to a square.
    pub fn size_or_default(&self) -> &str {
        let s = self.size.trim();
        if s.is_empty() {
            "1024x1024"
        } else {
            s
        }
    }
}

impl KeySlotStatus {
    pub(super) fn new(id: &str, label: &str, state: &str, storage: &str, reason: &str) -> Self {
        Self {
            id: id.to_string(),
            label: label.to_string(),
            state: state.to_string(),
            storage: storage.to_string(),
            reason: reason.to_string(),
            plaintext_by_choice: false,
        }
    }
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_url: String::new(),
            path: default_gateway_path(),
            auth_header: default_gateway_auth_header(),
            auth_prefix: default_gateway_auth_prefix(),
            api_key_env: String::new(),
            headers: std::collections::BTreeMap::new(),
            models_path: default_gateway_models_path(),
        }
    }
}

impl Config {
    /// Find the gateway entry a profile refers to, if any.
    pub fn gateway_for(&self, profile: &ModelProfile) -> Option<&GatewayConfig> {
        self.gateways.iter().find(|g| {
            !g.name.is_empty()
                && (g.name.eq_ignore_ascii_case(profile.vendor.trim())
                    || g.name.eq_ignore_ascii_case(profile.name.trim())
                    || (!g.base_url.is_empty()
                        && g.base_url.trim_end_matches('/')
                            == profile.base_url.trim_end_matches('/')))
        })
    }
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            mode: default_net_mode(),
            allow: Vec::new(),
            allow_local: true,
        }
    }
}

impl NetConfig {
    /// The mode as the policy enum; an unknown string is "log".
    pub fn mode(&self) -> crate::net::NetMode {
        crate::net::NetMode::parse(&self.mode)
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            total_limit_mb: default_storage_limit_mb(),
            journal_keep_days: default_journal_keep_days(),
            attachments_keep_days: default_attachments_keep_days(),
            backups_keep: default_backups_keep(),
        }
    }
}

/// The two spellings a user types on a command line. Kept here next to the
/// enum so `close settings set reasoning …` and the terminal's settings sheet
/// cannot drift apart.
impl ReasoningMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReasoningMode::Off => "off",
            ReasoningMode::On => "on",
            ReasoningMode::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" | "no" => Some(ReasoningMode::Off),
            "on" | "true" | "1" | "yes" => Some(ReasoningMode::On),
            "auto" => Some(ReasoningMode::Auto),
            _ => None,
        }
    }
}

impl ReasoningEffort {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "max",
        }
    }

    pub fn all() -> [ReasoningEffort; 4] {
        [
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ]
    }

    /// Inverse of `as_str`, for the CLI and the settings sheet.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" | "min" => Some(ReasoningEffort::Low),
            "medium" | "mid" => Some(ReasoningEffort::Medium),
            "high" => Some(ReasoningEffort::High),
            "max" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }

    /// Map this effort onto the closest tier a dialect declares in
    /// `Capability::efforts`. Generic: pick the highest allowed tier that does
    /// not exceed the requested one, or the lowest allowed tier when the user
    /// asked for less than the dialect supports. `None` when the dialect
    /// exposes no adjustable ladder.
    ///
    /// Example: requested `Low` against `[High, Max]` → `"high"`; requested
    /// `Max` → `"max"`; requested `Medium` against `[Low, High]` → `"low"`.
    pub fn wire_for_tiers(&self, tiers: &[ReasoningEffort]) -> Option<&'static str> {
        fn rank(e: ReasoningEffort) -> u8 {
            match e {
                ReasoningEffort::Low => 0,
                ReasoningEffort::Medium => 1,
                ReasoningEffort::High => 2,
                ReasoningEffort::Max => 3,
            }
        }
        if tiers.is_empty() {
            return None;
        }
        let want = rank(*self);
        let mut best: Option<ReasoningEffort> = None;
        for &t in tiers {
            let r = rank(t);
            if r <= want && best.map(|b| r > rank(b)).unwrap_or(true) {
                best = Some(t);
            }
        }
        let chosen = best.unwrap_or_else(|| {
            // Tiers are never empty; pick the lowest declared tier.
            *tiers
                .iter()
                .min_by_key(|t| rank(**t))
                .expect("non-empty tiers")
        });
        Some(chosen.as_str())
    }
}

impl Default for ModelProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            vendor: String::new(),
            base_url: String::new(),
            api_key: String::new(),
            api_key_ref: None,
            model: String::new(),
            vision: false,
            video: false,
            audio: false,
            reasoning: ReasoningMode::Off,
            effort: ReasoningEffort::High,
            context_window: 0,
            thinking_wire: String::new(),
            wire_api: String::new(),
            api_key_env: None,
            headers: std::collections::BTreeMap::new(),
        }
    }
}

impl AutonomyLevel {
    /// Wire string used in settings API / system prompt.
    pub fn as_str(&self) -> &'static str {
        match self {
            AutonomyLevel::Cautious => "cautious",
            AutonomyLevel::Balanced => "balanced",
            AutonomyLevel::Full => "full",
        }
    }
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            // Neutral defaults: the app never binds a fresh user to a vendor.
            provider: String::new(),
            api_key: String::new(),
            api_key_ref: None,
            base_url: String::new(),
            model_name: String::new(),
            temperature: default_temp(),
            max_tokens: default_max_tokens(),
            vision_enabled: false,
            video_enabled: false,
            audio_enabled: false,
            // v3.1.1 (G04): safe default. A fresh config asks before risky
            // actions (balanced + the workspace sandbox -> smart approval);
            // `full` is only ever stored when the user explicitly chose it.
            autonomy_level: AutonomyLevel::Balanced,
            trust_mode: false,
            paranoid_mode: false,
            allowlist: Vec::new(),
            theme: default_theme(),
            cap_cloud: None,
            cap_local: None,
            python_path: None,
            confirm_timeout_secs: default_confirm_timeout(),
            max_steps: None,
            subagent_max_steps: None,
            active_profile: None,
            context_window: None,
            max_retries: default_max_retries(),
            retry_mode: default_retry_mode(),
            retry_initial_delay_ms: default_retry_initial_delay_ms(),
            retry_max_delay_ms: default_retry_max_delay_ms(),
            retry_jitter_ratio: default_retry_jitter_ratio(),
            wire_api: String::new(),
        }
    }
}

impl Config {
    /// The active profile, if it exists in [[profiles]].
    pub fn active_profile_ref(&self) -> Option<&ModelProfile> {
        let name = self
            .model
            .as_ref()
            .and_then(|m| m.active_profile.as_ref())?;
        self.profiles.iter().find(|p| &p.name == name)
    }

    /// A snapshot with the model selection pinned to `provider_id`, so every
    /// effective helper (wire, window, thresholds, reasoning, media caps)
    /// resolves that selection instead of `[model].active_profile`.
    ///
    /// `provider_id` accepts a `[[profiles]]` name, `user-model` (the legacy
    /// `[model]` table) or a `[[providers]]` id. Unknown ids (the built-in mock
    /// fallback) return a plain clone.
    pub fn for_provider(&self, provider_id: &str) -> Config {
        let mut view = self.clone();
        if let Some(p) = self.profiles.iter().find(|p| p.name == provider_id) {
            let mut m = view.model.clone().unwrap_or_default();
            m.active_profile = Some(p.name.clone());
            m.base_url = p.base_url.clone();
            m.api_key = p.api_key.clone();
            m.model_name = p.model.clone();
            if p.context_window == 0 {
                // An unset profile window must fall through to its own model's
                // window, never to another profile's mirrored legacy value.
                m.context_window = None;
            }
            view.model = Some(m);
            return view;
        }
        if provider_id == "user-model" {
            if let Some(m) = view.model.as_mut() {
                m.active_profile = None;
            }
            return view;
        }
        if let Some(pc) = self.providers.iter().find(|p| p.id == provider_id) {
            // `[[providers]]` entries carry only transport fields. Present one
            // as a synthetic profile so the shared resolvers (wire, reasoning,
            // media, known-model window) apply the same rules as a real profile.
            let synth = ModelProfile {
                name: pc.id.clone(),
                vendor: "custom".to_string(),
                base_url: pc.base_url.clone(),
                api_key: pc.api_key.clone().unwrap_or_default(),
                api_key_ref: pc.api_key_ref.clone(),
                model: pc.model.clone(),
                wire_api: pc.wire_api.clone(),
                ..Default::default()
            };
            if let Some(slot) = view.profiles.iter_mut().find(|p| p.name == pc.id) {
                *slot = synth;
            } else {
                view.profiles.push(synth);
            }
            let mut m = view.model.clone().unwrap_or_default();
            m.active_profile = Some(pc.id.clone());
            m.base_url = pc.base_url.clone();
            m.api_key = pc.api_key.clone().unwrap_or_default();
            m.model_name = pc.model.clone();
            m.context_window = None;
            view.model = Some(m);
            return view;
        }
        view
    }

    /// Effective vision/video/audio input flags: active profile OR [model].
    pub fn effective_media_capabilities(&self) -> MediaCapabilities {
        let mut caps = MediaCapabilities::default();
        if let Some(m) = &self.model {
            caps.vision |= m.vision_enabled;
            caps.video |= m.video_enabled;
            caps.audio |= m.audio_enabled;
        }
        if let Some(p) = self.active_profile_ref() {
            caps.vision |= p.vision;
            caps.video |= p.video;
            caps.audio |= p.audio;
        }
        caps
    }

    /// v4.0.4: the API wire of the provider a turn will actually use.
    ///
    /// Same precedence as provider selection: active profile → `[model]` →
    /// first profile → first provider → empty (no configured endpoint).
    /// Before this helper every front end read `[model].wire_api` only, so a
    /// config whose active model lives in `[[profiles]]` (what Settings
    /// writes) could label an Anthropic provider as OpenAI and pick the wrong
    /// system-prompt contract.
    pub fn effective_wire_api(&self) -> String {
        if let Some(p) = self.active_profile_ref() {
            return crate::providers::ApiWire::from_profile(p)
                .as_str()
                .to_string();
        }
        if let Some(m) = &self.model {
            return crate::providers::ApiWire::from_parts(&m.wire_api, &m.base_url)
                .as_str()
                .to_string();
        }
        if let Some(p) = self.profiles.first() {
            return crate::providers::ApiWire::from_profile(p)
                .as_str()
                .to_string();
        }
        if let Some(pc) = self
            .providers
            .iter()
            .find(|p| !p.base_url.trim().is_empty() || !p.wire_api.trim().is_empty())
        {
            return crate::providers::ApiWire::from_parts(&pc.wire_api, &pc.base_url)
                .as_str()
                .to_string();
        }
        String::new()
    }

    /// v4.0.4: the `(reasoning, effort)` pair the active config asks for.
    ///
    /// The TUI had its own copy (`effective_reasoning`) and the CLI/automation
    /// entry points simply ignored it. One resolver now serves every front
    /// end: active profile's `reasoning`/`effort` (Auto asks the capability
    /// engine with the profile's dialect), else `[model]` native detection
    /// with the documented High default. A user-operated endpoint (loopback /
    /// LAN / .local) never claims thinking — the provider strips those knobs
    /// there, so claiming it would only change what we report.
    pub fn effective_reasoning(&self) -> (bool, Option<ReasoningEffort>) {
        use ReasoningMode::{Auto, Off, On};
        if let Some(p) = self.active_profile_ref() {
            if crate::endpoint::is_user_operated(&p.base_url) {
                return (false, Some(p.effort));
            }
            let wire = self.thinking_wire_for_profile(p);
            let on = match p.reasoning {
                On => true,
                Off => false,
                Auto => {
                    crate::thinking::is_native_thinking_capable_with(&p.model, &p.base_url, &wire)
                }
            };
            return (on, Some(p.effort));
        }
        let (model, base) = match &self.model {
            Some(m) => (m.model_name.clone(), m.base_url.clone()),
            None => (String::new(), String::new()),
        };
        if crate::endpoint::is_user_operated(&base) {
            return (false, Some(ReasoningEffort::High));
        }
        (
            crate::openai_provider::native_thinking_capable(&model, &base),
            Some(ReasoningEffort::High),
        )
    }
}

impl ModelConfig {
    /// v4.0.4: the per-request output-token cap this model config asks for.
    ///
    /// `0` is the "unset" sentinel the settings pane also uses (an empty field
    /// saves nothing and the GUI treats <= 0 as unset), so it maps to `None` —
    /// the provider's own default — instead of sending `max_tokens: 0` (which
    /// endpoints reject or read as "no output"). Any positive value is returned
    /// verbatim; the shipped default is 16384.
    pub fn request_max_tokens(&self) -> Option<u32> {
        if self.max_tokens == 0 {
            None
        } else {
            Some(self.max_tokens)
        }
    }

    /// v3.2: build the provider retry policy described by this model config.
    /// `retry_mode = "always"` selects unlimited retries; any other value is
    /// normal mode with `max_retries` (0 disables retries).
    pub fn retry_policy(&self) -> crate::llm_retry::RetryPolicy {
        let mut policy = if self.retry_mode.trim().eq_ignore_ascii_case("always") {
            crate::llm_retry::RetryPolicy::always()
        } else {
            crate::llm_retry::RetryPolicy::normal(self.max_retries)
        };
        policy = policy.with_delays(
            self.retry_initial_delay_ms,
            self.retry_max_delay_ms,
            self.retry_jitter_ratio,
        );
        policy
    }
}

impl ToolConfig {
    /// v3.2: the deployment approval policy (unknown → ask, fail closed).
    pub fn approval_policy_value(&self) -> crate::permissions::ApprovalPolicy {
        crate::permissions::ApprovalPolicy::parse(&self.approval_policy)
            .unwrap_or(crate::permissions::ApprovalPolicy::Ask)
    }

    /// v3.2: the validated permission preset table in force.
    pub fn preset_table(&self) -> Result<Vec<crate::permissions::PresetEntry>, String> {
        crate::permissions::validate_preset_table(&self.permission_presets)
    }

    /// v3.2: push the sandbox-related runtime cells (mode, extra writable
    /// roots, default approval policy) from this config. Called by every entry
    /// point that already called sandbox::set_mode.
    pub fn apply_sandbox_runtime(&self) {
        crate::sandbox::set_mode(&self.sandbox);
        crate::sandbox::set_writable_roots(self.sandbox_writable_roots.clone());
        crate::permissions::set_default_approval_policy(self.approval_policy_value());
        // v4.3.0: the GUI-only tool gate follows the config override first.
        crate::tool_surface::set_config_override(&self.cli_gui_tools);
    }

    /// v4.0.4: push every process-wide runtime limit from `[tools]` into the
    /// modules that enforce it. The GUI boot path did this, while the CLI only
    /// applied the sandbox tier — so `[tools]` `tool_concurrency`,
    /// `tool_queue_limit`, `tool_queue_wait_secs`,
    /// `default_tool_timeout_secs` and `max_tool_timeout_secs` were silently
    /// ignored in the terminal and in headless turns. First call wins by
    /// design: a later profile switch must not move a ceiling under a running
    /// call.
    pub fn apply_process_runtime(&self) {
        self.apply_sandbox_runtime();
        let gate = crate::tool_gate::GateLimits::new(
            self.tool_concurrency,
            self.tool_queue_limit,
            std::time::Duration::from_secs(self.tool_queue_wait_secs),
        );
        let _ = crate::tool_gate::configure_global(gate);
        let timeouts = crate::tool_timeout::Limits {
            default_secs: self.default_tool_timeout_secs,
            ceiling_secs: self.max_tool_timeout_secs,
        };
        let _ = crate::tool_timeout::configure_global(timeouts);
        // v5.3.1: the MCP disclosure budget follows the config too. The
        // context window is NOT taken from here: it belongs to the running
        // model and is installed by the agent, so a profile switch moves the
        // threshold with the window.
        crate::tools::mcp_disclosure::install_from_config(self);
        // v5.3.1: the local archive of oversized tool outputs. The master
        // switch and the size threshold always follow the config; the
        // sensitive-tool list is installed ONLY while the switch is on -
        // with the archive off nothing is written, so the list would be a
        // promise nobody keeps.
        crate::tool_output_archive::set_archive_enabled(self.tool_output_archive);
        crate::tool_output_archive::set_min_bytes(self.tool_output_archive_min_bytes);
        if self.tool_output_archive {
            crate::tool_output_archive::set_sensitive_tools(&self.tool_output_sensitive_tools);
        } else {
            crate::tool_output_archive::set_sensitive_tools(&[]);
        }
    }
}

impl ToolConfig {
    /// v5.3.1: the Cruise Mode guardrails this config asks for.
    pub fn cruise_limits(&self) -> crate::cruise::CruiseLimits {
        crate::cruise::CruiseLimits {
            max_rounds: self.cruise_max_rounds,
            max_stalls: self.cruise_max_stalls,
            token_budget: self.cruise_token_budget,
        }
    }

    /// v3.0.6: the context ladder this config asks for, or the default when the
    /// three values do not form a valid set. Never clamped — a bad set is
    /// ignored, which is the same answer `Thresholds::or_default` gives.
    pub fn context_thresholds(&self) -> crate::context_budget::Thresholds {
        crate::context_budget::Thresholds {
            warn: self.context_warn_pct,
            compact: self.context_compact_pct,
            reset: self.context_reset_pct,
        }
        .or_default()
    }
}

impl Default for ToolConfig {
    fn default() -> Self {
        Self {
            timeout_secs: default_timeout(),
            search_engine: default_search_engine(),
            search_endpoint: None,
            search_endpoints: Vec::new(),
            search_provider: String::new(),
            search_key: String::new(),
            search_url: String::new(),
            sounds_enabled: true,
            todo_fab_enabled: true,
            allowed_dirs: Vec::new(),
            sandbox: default_sandbox_mode(),
            intercept: String::new(),
            judge_enabled: true,
            approval_timeout_secs: default_approval_timeout(),
            judge_timeout_ms: default_judge_timeout_ms(),
            context_warn_pct: default_context_warn_pct(),
            context_compact_pct: default_context_compact_pct(),
            context_reset_pct: default_context_reset_pct(),
            tool_concurrency: default_tool_concurrency(),
            max_parallel_tool_calls: default_max_parallel_tool_calls(),
            tool_queue_limit: default_tool_queue_limit(),
            tool_queue_wait_secs: default_tool_queue_wait(),
            max_turn_secs: default_max_turn_secs(),
            cruise_max_rounds: default_cruise_max_rounds(),
            cruise_max_stalls: default_cruise_max_stalls(),
            cruise_token_budget: default_cruise_token_budget(),
            default_tool_timeout_secs: default_tool_timeout_secs(),
            max_tool_timeout_secs: default_max_tool_timeout_secs(),
            grep_max_results: default_grep_max_results(),
            grep_max_matches: default_grep_max_matches(),
            grep_timeout_secs: default_grep_timeout_secs(),
            repo_map_max_files: default_repo_map_max_files(),
            allow_tools: Vec::new(),
            deny_tools: Vec::new(),
            ask_tools: Vec::new(),
            approval_policy: default_approval_policy_str(),
            permission_presets: Vec::new(),
            default_preset: None,
            sandbox_writable_roots: Vec::new(),
            cli_gui_tools: "auto".to_string(),
            mcp_disclosure: String::new(),
            mcp_disclosure_budget_tokens: None,
            mcp_disclosure_threshold_pct: None,
            mcp_disclosure_inline: Vec::new(),
            tool_output_archive: true,
            tool_output_archive_min_bytes: default_tool_output_archive_min_bytes(),
            tool_output_sensitive_tools: Vec::new(),
        }
    }
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            // Neutral default provider: no vendor host/model is pre-filled.
            id: "default".to_string(),
            kind: ProviderKind::OpenaiCompatible,
            base_url: String::new(),
            api_key: None,
            api_key_ref: None,
            model: String::new(),
            model_auto_select: false,
            max_retries: default_max_retries(),
            wire_api: String::new(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            kernel: KernelConfig {
                max_tasks: 10_000,
                mem_limit_mb: 64,
            },
            image: ImageConfig::default(),
            runtime: RuntimeConfig {
                log_level: "info".to_string(),
                cache_dir: default_cache_dir(),
                workers: num_cpus(),
            },
            plugins: PluginConfig {
                builtin_paths: Vec::new(),
                user_paths: Vec::new(),
                auto_load: true,
            },
            providers: vec![ProviderConfig::default()],
            model: None,
            tools: ToolConfig::default(),
            storage: StorageConfig::default(),
            profiles: Vec::new(),
            vendors: Vec::new(),
            update: crate::update::UpdateConfig::default(),
            endpoint_windows: std::collections::BTreeMap::new(),
            endpoint_window_caps: std::collections::BTreeMap::new(),
            endpoint_window_models: std::collections::BTreeMap::new(),
            advisor: crate::advisor::AdvisorConfig::default(),
            net: NetConfig::default(),
            key_errors: Vec::new(),
            key_slots: Vec::new(),
            keyring: KeyringPrefs::default(),
            gateways: Vec::new(),
            skills: crate::skill_route::SkillRouteConfig::default(),
            compaction: None,
        }
    }
}

impl ContextWindowSource {
    /// Stable wire string for the settings API / UI.
    pub fn as_str(&self) -> &'static str {
        match self {
            ContextWindowSource::Profile => "profile",
            ContextWindowSource::User => "user",
            ContextWindowSource::Endpoint => "endpoint",
            ContextWindowSource::Probed => "probed",
            ContextWindowSource::Auto => "auto",
            ContextWindowSource::Default => "default",
        }
    }
}

impl ConfigSource for EnvSource {
    fn load(&self) -> anyhow::Result<Config> {
        let mut cfg = Config::default();
        if let Ok(v) = std::env::var("CLOSE_CODE_MAX_TASKS") {
            cfg.kernel.max_tasks = v.parse()?;
        }
        if let Ok(v) = std::env::var("CLOSE_CODE_LOG_LEVEL") {
            cfg.runtime.log_level = v;
        }
        if let Ok(v) = std::env::var("CLOSE_CODE_WORKERS") {
            cfg.runtime.workers = v.parse()?;
        }
        Ok(cfg)
    }
}
