use super::*;

/// Endpoint comparison used by key inheritance.
///
/// A stored credential may only be reused for the SAME endpoint. Normalising
/// the trailing slash and case prevents a false match; it deliberately does
/// NOT rewrite scheme or path — different hosts/paths are different providers.
pub fn same_endpoint(a: &str, b: &str) -> bool {
    let a = a.trim().trim_end_matches('/');
    let b = b.trim().trim_end_matches('/');
    !a.is_empty() && !b.is_empty() && a.eq_ignore_ascii_case(b)
}

pub(super) fn variant_window_matches(n: &str, rule: &VariantWindowRule) -> bool {
    if !n.contains(rule.family) || !n.contains(rule.version) {
        return false;
    }
    // The version must be a separate token, not part of a longer word
    // ("v40", "env4").
    let Some(pos) = n.find(rule.version) else {
        return false;
    };
    let before_ok = n[..pos]
        .chars()
        .next_back()
        .map(|c| !c.is_ascii_alphanumeric())
        .unwrap_or(true);
    if !before_ok {
        return false;
    }
    let after = &n[pos + rule.version.len()..];
    let version_ok = after.is_empty()
        || after.starts_with('.')
        || after.starts_with('-')
        || after.starts_with('_')
        || after.starts_with('/');
    if !version_ok {
        return false;
    }
    rule.variants.iter().any(|v| after.contains(v))
}

/// Known model → context-window mapping (tokens).
///
/// v1.0.69: this table drives REAL behaviour, not just the UI meter.
/// `close-gui/src/runtime.rs` computes `usable = window - min(20k, max_output)`
/// and prunes the conversation to that budget before every turn. The old table
/// only knew a handful of cloud models and fell back to **8k** for everything
/// else — so every local model (and every unlisted cloud model) ended up with
/// a usable history of roughly `8000 - 4096 = 3.9k` tokens. The agent then
/// silently dropped the conversation after a turn or two and behaved nothing
/// like a cloud model, even though the tool set was identical.
///
/// Two rules guide the table:
///   * prefer an over-large budget over an under-large one. An over-large
///     budget is recoverable — the provider's "context overflow" error triggers
///     a tighter retry. An under-large one silently destroys history.
///   * match the most specific family first (e.g. `qwen3-coder` before `qwen3`).
pub fn known_context_window(model_name: &str) -> Option<u64> {
    if model_name.trim().is_empty() {
        // An empty id has no window — the historical contract for "".
        return None;
    }
    known_context_window_opt(model_name).or(Some(32_768))
}

/// The table's answer for a model it actually knows, or `None`.
///
/// v1.0.125 (P1-2): introduced so the discovery layer can distinguish "this is
/// a documented family" from "we assumed 32k". `known_context_window` keeps its
/// 1.0.124 contract (always `Some`) for every existing caller.
pub fn known_context_window_opt(model_name: &str) -> Option<u64> {
    table_context_window(model_name)
}

pub(super) fn table_context_window(model_name: &str) -> Option<u64> {
    let n = model_name.trim().to_lowercase();
    if n.is_empty() {
        return None;
    }
    // Table-driven structural rules first (e.g. a flash/pro generation row),
    // then the flat family table. Both are data; no vendor owns code here.
    for rule in VARIANT_WINDOW_RULES {
        if variant_window_matches(&n, rule) {
            return Some(rule.window);
        }
    }
    for (needle, window) in FAMILY_CONTEXT_WINDOWS {
        if n.contains(needle) {
            return Some(*window);
        }
    }
    // Gemini's real window is ~1M, not 200k. The old generic branch listed
    // gemini-1.5/2 next to GPT-4 and silently halved their usable history.
    if n.contains("gemini-1.5") || n.contains("gemini-2") {
        return Some(1_048_576);
    }
    // Big-window cloud models.
    if n.contains("gpt-4")
        || n.contains("gpt-4o")
        || n.contains("gpt-5")
        || n.contains("claude-3")
        || n.contains("claude-4")
    {
        return Some(200_000);
    }
    // v1.0.103: frontier releases. Over-large is recoverable (overflow retry);
    // under-large silently destroys history, so prefer the generous budget.
    if n.contains("gpt-6") || n.contains("gpt6") || n.contains("chatgpt-6") {
        return Some(400_000);
    }
    if n.contains("claude-5")
        || n.contains("claude-opus-5")
        || n.contains("claude-sonnet-5")
        || n.contains("claude-haiku-5")
    {
        return Some(200_000);
    }
    if n.contains("gemini-3") || n.contains("gemini-4") {
        return Some(1_048_576);
    }
    // v1.0.104: vendors that had NO entry at all, so they silently fell back to
    // the generic 32k assumption and threw away most of their real window.
    if n.contains("minimax") || n.contains("abab") {
        return Some(1_000_000);
    }
    if n.contains("seed") || n.contains("doubao") {
        return Some(262_144);
    }
    if n.contains("hunyuan") {
        return Some(262_144);
    }
    if n.contains("step-") || n.contains("stepfun") {
        return Some(262_144);
    }
    if n.contains("mimo") {
        return Some(262_144);
    }
    if n.contains("ernie") {
        return Some(131_072);
    }
    if n.contains("command") || n.contains("cohere") || n.contains("north-mini") {
        return Some(262_144);
    }
    if n.contains("jamba") {
        return Some(262_144);
    }
    if n.contains("palmyra") {
        return Some(262_144);
    }
    if n.contains("solar") {
        return Some(131_072);
    }
    if n.contains("nemotron") {
        return Some(131_072);
    }
    if n.contains("aya") || n.contains("aleph") || n.contains("pharia") {
        return Some(131_072);
    }
    if n.contains("exaone") || n.contains("hyperclova") {
        return Some(32_768);
    }
    if n.contains("gigachat") || n.contains("yandexgpt") {
        return Some(32_768);
    }
    if n.contains("spark") || n.contains("baichuan") || n.contains("internlm") {
        return Some(32_768);
    }
    if n.contains("olmo") {
        return Some(65_536);
    }
    // --- Local models (Ollama / LM Studio / llama.cpp). Most-specific first. ---
    // v1.1.22: the 2026 cloud Qwen line. These are NOT the 8B local build: a
    // qwen3.8 / qwen3-max / qwen-flash endpoint carries 256K, and the old
    // catch-all below sent them to 32K, silently cutting seven eighths of the
    // history. The Flash tier ships the same window as the flagship.
    if n.contains("qwen3.8")
        || n.contains("qwen3-max")
        || n.contains("qwen3.5")
        || n.contains("qwen-flash")
        || n.contains("qwen3-flash")
    {
        return Some(262_144);
    }
    // Qwen: the coder line has a much bigger window than the base line.
    if n.contains("qwen3-coder") || n.contains("qwen2.5-coder") || n.contains("qwen-coder") {
        return Some(262_144);
    }
    if n.contains("qwen3") || n.contains("qwen2") || n.contains("qwen") || n.contains("qwq") {
        return Some(32_768);
    }
    // Llama 3.1/3.2/3.3 and Llama 4 are 128k; the original Llama 3 was 8k.
    if n.contains("llama3.1")
        || n.contains("llama3.2")
        || n.contains("llama3.3")
        || n.contains("llama-3.1")
        || n.contains("llama-3.2")
        || n.contains("llama-3.3")
        || n.contains("llama4")
        || n.contains("llama-4")
    {
        return Some(128_000);
    }
    if n.contains("llama-3") || n.contains("llama3") {
        return Some(8_000);
    }
    // Mistral family: codestral is the big one.
    if n.contains("codestral") || n.contains("devstral") || n.contains("magistral") {
        return Some(131_072);
    }
    if n.contains("mistral") || n.contains("mixtral") {
        return Some(32_768);
    }
    // Phi-3 (mini/small) actually ships a 128k window; Phi-4 is 16k.
    if n.contains("phi-3") || n.contains("phi3") {
        return Some(128_000);
    }
    if n.contains("phi-4") || n.contains("phi4") {
        return Some(16_000);
    }
    // Gemma 3 has a 128k window; Gemma 2 was 8k.
    if n.contains("gemma3") || n.contains("gemma-3") {
        return Some(128_000);
    }
    if n.contains("gemma") || n.contains("codegemma") {
        return Some(8_000);
    }
    // Other current local families.
    if n.contains("gpt-oss") {
        return Some(131_072);
    }
    if n.contains("granite") || n.contains("command-r") || n.contains("commandr") {
        return Some(128_000);
    }
    if n.contains("codellama") || n.contains("code-llama") {
        return Some(16_000);
    }
    if n.contains("dbrx") {
        return Some(32_768);
    }
    if n.contains("starcoder2") {
        return Some(16_384);
    }
    if n.contains("starcoder") {
        return Some(8_192);
    }
    if n.contains("tinyllama") {
        return Some(2_048);
    }
    // Fallback for unknown models (local or cloud). A modern server default of
    // 32k is far more representative than the old 8k, and the over-large case
    // is recoverable via the context-overflow retry.
    //
    // v1.0.104: before assuming 32k, ask the vendor registry — an id we never
    // catalogued may still belong to a known vendor whose flagship window is
    // far larger (`deepinfra/meta-llama-…`, `nvidia/llama-…`).
    if let Some(vendor) = crate::vendors::by_model_id(&n) {
        return Some(vendor.window);
    }
    // v1.0.125 (P1-2): `None` means "the table does not know this model". The
    // public `known_context_window` keeps returning the historical 32k default,
    // but discovery needs to be able to say `window_source: "guessed"` instead
    // of pretending a guess is a catalog fact.
    None
}

impl Config {
    /// P14 task 2 / v1.0.58 (C): effective context window (tokens).
    ///
    /// Priority: explicit active-profile value → explicit `[model].context_window`
    /// → known-model auto-detect → 8000 default.
    ///
    /// v1.0.58: the user's explicit value ALWAYS wins — including values < 32k.
    /// The known-model table is a FALLBACK for "auto" (unset) only; it never
    /// overrides a value the user set. (The old code let the table overwrite any
    /// user value below 32k, so a user could not choose a small window.)
    pub fn context_window(&self) -> u64 {
        self.context_window_with_source().0
    }

    /// v4.0.4: effective thinking dialect for a legacy `[model]` entry (or a
    /// `[[providers]]` entry synthesised as a profile). An active profile whose
    /// model id matches wins (its explicit override / preset is the user's
    /// declared dialect); otherwise the synthetic profile resolves through the
    /// vendor-preset rules like any profile.
    pub fn thinking_wire_for_legacy(
        &self,
        vendor: &str,
        base_url: &str,
        model_name: &str,
    ) -> String {
        if let Some(pr) = self.active_profile_ref() {
            if pr.model == model_name {
                return self.thinking_wire_for_profile(pr);
            }
        }
        let synthetic = ModelProfile {
            name: "user-model".to_string(),
            vendor: vendor.to_string(),
            base_url: base_url.to_string(),
            model: model_name.to_string(),
            ..Default::default()
        };
        self.thinking_wire_for_profile(&synthetic)
    }

    /// v3.0.6: the pressure ladder for the window this config resolves to.
    ///
    /// The ladder is a percentage of the window, and a small window needs an
    /// earlier one (see capability::thresholds_for_window: at 85% of 32k there
    /// are ~5k tokens left, at 85% of 200k there are ~30k). Resolving both
    /// together here means no caller can pair a 32k window with a 1M ladder.
    pub fn context_thresholds(&self) -> crate::context_budget::Thresholds {
        let (window, _) = self.context_window_with_source();
        crate::capability::thresholds_for_window(window, self.tools.context_thresholds())
    }

    /// v1.0.58 (C): the effective context window AND its source, so the settings
    /// UI can show the user both the value and where it came from.
    pub fn context_window_with_source(&self) -> (u64, ContextWindowSource) {
        let active = self
            .model
            .as_ref()
            .and_then(|m| m.active_profile.clone())
            .and_then(|name| self.profiles.iter().find(|p| p.name == name));
        let active_name = self.model.as_ref().and_then(|m| m.active_profile.clone());
        // v3.1.2 (P2-18): an endpoint window/ceiling was discovered for ONE
        // model. If the profile now names a different model, the old record is
        // stale and must not be applied (it clamped the new model's value too).
        let discovered_for_current_model = |name: &str| -> bool {
            match self.endpoint_window_models.get(name) {
                Some(recorded) => active
                    .map(|p| p.model.trim().eq_ignore_ascii_case(recorded.trim()))
                    .unwrap_or(false),
                None => true,
            }
        };
        // v1.3.0: the endpoint's declared ceiling clamps EVERY path below. A
        // user value above it used to reach the provider and 400.
        let ceiling = active_name
            .as_ref()
            .filter(|n| discovered_for_current_model(n))
            .and_then(|n| self.endpoint_window_caps.get(n))
            .copied()
            .unwrap_or(0);
        let clamp = |v: u64| if ceiling > 0 { v.min(ceiling) } else { v };

        // 1. An explicit active-profile window is the strongest user intent.
        if let Some(p) = active {
            if p.context_window > 0 {
                return (clamp(p.context_window), ContextWindowSource::Profile);
            }
        }
        // 2. An explicit [model].context_window — ANY value the user set wins.
        //    (Some(0) is treated as "unset/auto".)
        if let Some(cw) = self
            .model
            .as_ref()
            .and_then(|m| m.context_window)
            .filter(|&v| v > 0)
        {
            return (clamp(cw), ContextWindowSource::User);
        }
        // 2.5 v3.0.6: what the CAPABILITY probe measured on this exact
        //     (host, model). It outranks the discovery cache because it is the
        //     model-scoped answer paid for once, and because the probe exists
        //     precisely to stop us trusting a table.
        if let Some(p) = active {
            if let Some(caps) = crate::capability::cached(&p.base_url, &p.model) {
                if let Some(w) = caps.window.filter(|w| *w > 0) {
                    return (clamp(w), ContextWindowSource::Probed);
                }
            }
        }
        // 3. What the ENDPOINT said about this model. Discovery writes it; a
        //    local model's window is not a substring guess.
        if let Some(reported) = active_name
            .as_ref()
            .filter(|n| discovered_for_current_model(n))
            .and_then(|n| self.endpoint_windows.get(n))
            .copied()
            .filter(|&v| v > 0)
        {
            return (clamp(reported), ContextWindowSource::Endpoint);
        }
        // 4. Auto-detect from the model name. v1.3.0: the ACTIVE PROFILE's model
        //    id is the one that is really sent; `[model].model_name` is only the
        //    legacy fallback.
        let model_name = active
            .map(|p| p.model.clone())
            .filter(|m| !m.trim().is_empty())
            .or_else(|| self.model.as_ref().map(|m| m.model_name.clone()))
            .unwrap_or_default();
        match known_context_window(&model_name) {
            Some(k) => (clamp(k), ContextWindowSource::Auto),
            None => (32_768, ContextWindowSource::Default),
        }
    }

    /// v1.3.0: fold what an endpoint reported into the config.
    ///
    /// Only profiles that point at `base_url` are touched, and only for the
    /// model id they actually use. `window_source == "endpoint"` is required:
    /// a number from our own table must never be written back as if the
    /// endpoint had said it.
    pub fn apply_discovered_windows(
        &mut self,
        base_url: &str,
        entries: &[crate::providers::discovery::ModelEntry],
    ) -> usize {
        let want = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
        let mut updated = 0;
        for p in &self.profiles {
            if p.base_url.trim().trim_end_matches('/').to_ascii_lowercase() != want {
                continue;
            }
            let Some(e) = entries.iter().find(|e| {
                e.id.eq_ignore_ascii_case(p.model.trim()) && e.window_source == "endpoint"
            }) else {
                continue;
            };
            if e.context_window == 0 {
                continue;
            }
            self.endpoint_windows
                .insert(p.name.clone(), e.context_window);
            // The endpoint's own number is also the ceiling for that model.
            self.endpoint_window_caps
                .insert(p.name.clone(), e.context_window);
            self.endpoint_window_models
                .insert(p.name.clone(), p.model.trim().to_string());
            updated += 1;
        }
        updated
    }

    /// Find a user preset by stable id.
    pub fn vendor_preset(&self, id: &str) -> Option<&crate::vendor_presets::VendorPreset> {
        self.vendors.iter().find(|preset| preset.matches_id(id))
    }

    /// Resolve a user preset from a URL, longest needle first. Explicit profile
    /// vendor ids take precedence; host matching is only a fallback for generic
    /// profiles, so it cannot override a built-in vendor assignment.
    pub fn vendor_preset_for_url(
        &self,
        base_url: &str,
    ) -> Option<&crate::vendor_presets::VendorPreset> {
        self.vendors
            .iter()
            .filter_map(|preset| preset.longest_host_match(base_url).map(|len| (preset, len)))
            .max_by_key(|(_, len)| *len)
            .map(|(preset, _)| preset)
    }

    pub fn vendor_preset_for_profile(
        &self,
        profile: &ModelProfile,
    ) -> Option<&crate::vendor_presets::VendorPreset> {
        if let Some(preset) = self.vendor_preset(&profile.vendor) {
            return Some(preset);
        }
        if profile.vendor.trim().is_empty() || profile.vendor.eq_ignore_ascii_case("custom") {
            return self.vendor_preset_for_url(&profile.base_url);
        }
        None
    }

    /// Effective thinking dialect: an explicit per-profile override wins, then
    /// the user preset, then the existing URL/model auto-detection path.
    pub fn thinking_wire_for_profile(&self, profile: &ModelProfile) -> String {
        let explicit = profile.thinking_wire.trim();
        if !explicit.is_empty() && !explicit.eq_ignore_ascii_case("auto") {
            return explicit.to_string();
        }
        self.vendor_preset_for_profile(profile)
            .map(|preset| preset.wire.clone())
            .unwrap_or_default()
    }

    /// Effective tiers for the UI. A preset may narrow its dialect's tiers but
    /// can never add values the selected request serializer does not support.
    pub fn supported_efforts_for_profile(&self, profile: &ModelProfile) -> Vec<String> {
        let wire = self.thinking_wire_for_profile(profile);
        let mut efforts =
            crate::thinking::supported_efforts_with(&profile.model, &profile.base_url, &wire);
        let uses_preset_wire = profile.thinking_wire.trim().is_empty()
            || profile.thinking_wire.trim().eq_ignore_ascii_case("auto");
        if uses_preset_wire {
            if let Some(preset) = self.vendor_preset_for_profile(profile) {
                let allowed = preset.effective_efforts();
                efforts.retain(|effort| allowed.contains(effort));
            }
        }
        efforts
    }
}

/// First table header that appears twice in `raw`, if any.
///
/// TOML forbids redefining a table, and a duplicated `[model]` (an easy
/// hand-edit mistake) breaks the WHOLE file. Naming it in the error turns
/// "settings keep resetting" into a one-line fix.
pub(super) fn duplicate_table_header(raw: &str) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if !t.starts_with('[') || !t.ends_with(']') {
            continue;
        }
        // Array-of-tables (`[[profiles]]`) may legitimately repeat.
        if t.starts_with("[[") {
            continue;
        }
        let name = t.trim_matches(|c| c == '[' || c == ']').to_string();
        if seen.iter().any(|s| s == &name) {
            return Some(name);
        }
        seen.push(name);
    }
    None
}
