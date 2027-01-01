use super::*;

impl Capability {
    pub(super) fn unknown() -> Self {
        Self {
            wire: ThinkingWire::PromptInject,
            efforts: &[],
            thinks_by_default: false,
            can_disable: false,
        }
    }

    pub(super) fn new(
        wire: ThinkingWire,
        efforts: &'static [ReasoningEffort],
        thinks_by_default: bool,
        can_disable: bool,
    ) -> Self {
        Self {
            wire,
            efforts,
            thinks_by_default,
            can_disable,
        }
    }
}

/// Static registry: exact per-dialect knowledge (information source b/c).
pub(super) fn registry(wire: ThinkingWire) -> Capability {
    match wire {
        ThinkingWire::ThinkingTypeEffort => Capability::new(wire, HIGH_MAX, false, true),
        // v1.0.85 — `apply()` maps a tier onto `thinking_budget`
        // (qwen_budget: 1024/4096/8192), so the intensity picker is real and
        // must be shown. Reporting `&[]` hid a capability the code already had.
        ThinkingWire::QwenDashscope => Capability::new(wire, LOW_MED_HIGH, false, true),
        ThinkingWire::Ollama => Capability::new(wire, &[], false, true),
        // MiniMax separates reasoning from content but offers no off switch.
        ThinkingWire::MiniMax => Capability::new(wire, &[], false, false),
        ThinkingWire::Glm => Capability::new(wire, &[], false, true),
        ThinkingWire::Moonshot => Capability::new(wire, &[], false, true),
        ThinkingWire::OpenAIReasoning => Capability::new(wire, LOW_MED_HIGH, true, false),
        // Claude exposes a token budget, not tiers; we surface four buckets.
        ThinkingWire::Anthropic => Capability::new(wire, ALL_TIERS, false, true),
        ThinkingWire::Gemini => Capability::new(wire, LOW_MED_HIGH, false, true),
        ThinkingWire::Xai => Capability::new(wire, LOW_HIGH, false, true),
        ThinkingWire::OpenRouter => Capability::new(wire, ALL_TIERS, false, true),
        // `enable_thinking` is a plain on/off flag: no intensity tiers.
        ThinkingWire::EnableThinking => Capability::new(wire, &[], false, true),
        ThinkingWire::PromptInject => Capability::unknown(),
        // v1.0.101: thinks unconditionally; no field is accepted.
        ThinkingWire::AlwaysOn => Capability::new(wire, &[], true, false),
        // v1.0.101: Gemini 3 accepts exactly low|high and cannot fully stop.
        ThinkingWire::GeminiLevel => Capability::new(wire, LOW_HIGH, true, false),
        // v1.0.101: gpt-5.1+ — tiers plus a genuine "none" OFF form.
        ThinkingWire::OpenAIFlexible => Capability::new(wire, LOW_MED_HIGH, false, true),
        // v1.0.102: Qwen4 hybrids expose the full ladder incl. Max, and a
        // real OFF (enable_thinking:false + thinking_budget:0).
        ThinkingWire::QwenHybrid => Capability::new(wire, ALL_TIERS, true, true),
        ThinkingWire::Doubao => Capability::new(wire, &[], false, true),
        // v1.0.103: K3+ / GLM 5+ expose a real effort ladder on top of the
        // thinking.type switch, plus a genuine OFF form.
        // v1.1.6 (measured): that OFF form is a lie for glm-5.3 on bigmodel —
        // `thinking:{"type":"disabled"}` answers 400 code 1210 "this model always thinks
        // and cannot disable thinking". The ladder is low|high|max ("medium" ALSO answers
        // 1210, verified by curl 2026-12-02). So: cannot disable, and medium
        // must never be sent.
        ThinkingWire::MoonshotEffort => Capability::new(wire, LOW_MED_HIGH, false, true),
        ThinkingWire::GlmEffort => Capability::new(wire, &GLM_EFFORT_TIERS, true, false),
        // v1.0.104: gpt-oss exposes low|medium|high and always reasons — there
        // is no OFF form on any server that hosts it.
        ThinkingWire::GptOss => Capability::new(wire, LOW_MED_HIGH, true, false),
        // v4.4.0: codex-max adds the xhigh tier; always reasons, no OFF form.
        ThinkingWire::OpenAIXHigh => Capability::new(wire, ALL_TIERS, true, false),
    }
}

/// True when the endpoint is a generic OpenAI-compatible relay/proxy: the URL
/// carries no vendor identity, so we must lean on the model name.
pub(super) fn is_relay(url: &str) -> bool {
    RELAY_HOSTS.iter().any(|n| url.contains(n))
}

/// v1.0.101: version-aware family refinements. A vendor's NEW release often
/// changes the wire dialect (Gemini 3 dropped budgets for levels; Grok 4
/// dropped `reasoning_effort`; GPT-5.1 gained a "none" tier), so the family
/// match alone is no longer enough — the version decides the dialect.
pub(super) fn gemini_major(m: &str) -> Option<u32> {
    let at = m.find("gemini-")? + 7;
    let digits: String = m[at..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

pub(super) fn grok_major(m: &str) -> Option<u32> {
    let at = m.find("grok-")? + 5;
    let digits: String = m[at..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// v4.4.0: models that publish the extended `xhigh` reasoning tier.
/// Matched only by an explicit id token so existing gpt-5.1/5.2 behaviour
/// (flexible dialect: none|low|medium|high) does not change.
pub(super) fn gpt5_xhigh(m: &str) -> bool {
    let m = m.to_lowercase();
    m.contains("codex-max") || m.contains("codex_max")
}

pub(super) fn gpt5_flexible(m: &str) -> bool {
    // gpt-5.1 / 5.2 / 5.3 … and any gpt-6+ accept reasoning_effort "none".
    if m.contains("gpt-6") || m.contains("gpt6") {
        return true;
    }
    if let Some(at) = m.find("gpt-5.").map(|p| p + 6) {
        let minor: String = m[at..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(v) = minor.parse::<u32>() {
            return v >= 1;
        }
    }
    false
}

/// v1.0.103: OpenAI's reasoning family, version-open. The old checks stopped
/// at `gpt-5`, so `gpt-6.2` / `chatgpt-6.2` fell through to prompt injection
/// on relays and to "unknown" on api.openai.com — no intensity picker at all.
pub(super) fn gpt_reasoning_family(m: &str) -> bool {
    m.contains("o1")
        || m.contains("o3")
        || m.contains("o4")
        || m.contains("gpt-5")
        || m.contains("gpt5")
        || m.contains("gpt-6")
        || m.contains("gpt6")
}

/// v1.0.103: Kimi major version from `kimi-k3`, `kimi-k3.1pro`, `kimi-k4`.
/// The `k` prefix is optional (`kimi-3` also occurs on relays).
pub(super) fn kimi_major(m: &str) -> Option<u32> {
    let at = m.rfind("kimi")? + 4;
    let rest = m[at..].trim_start_matches('-').trim_start_matches('k');
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// v1.0.103: GLM major version from `glm-5.3flash`, `glm-5.4`, `glm-6`.
pub(super) fn glm_major(m: &str) -> Option<u32> {
    let at = m.rfind("glm")? + 3;
    let rest = m[at..].trim_start_matches('-');
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// v1.0.102: Qwen major version from ids like `qwen4-max`, `qwen-4.5-plus`,
/// `qwen3-max`. None when the id carries no digit right after the family.
pub(super) fn qwen_major(m: &str) -> Option<u32> {
    // rfind: aggregator ids are namespaced (`qwen/qwen4-max`) — the version
    // sits on the LAST family token, not the vendor prefix.
    let at = m.rfind("qwen")? + 4;
    let rest = m[at..].trim_start_matches('-');
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// v4.4.0: Qwen minor version ("qwen3.5-max" -> Some(5)). Used so the 3.5+
/// hybrids get the same budget-zero OFF form as Qwen4, while qwen3-max keeps
/// the original DashScope dialect.
pub(super) fn qwen_minor(m: &str) -> Option<u32> {
    let at = m.rfind("qwen")? + 4;
    let rest = m[at..].trim_start_matches('-');
    let after_major: String = rest.chars().skip_while(|c| c.is_ascii_digit()).collect();
    let after_dot = after_major.strip_prefix('.')?;
    let digits: String = after_dot.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn qwen_hybrid_family(m: &str) -> bool {
    match qwen_major(m) {
        Some(v) if v >= 4 => true,
        Some(3) => qwen_minor(m).is_some_and(|minor| minor >= 5),
        _ => false,
    }
}

/// Refine a host-derived capability with what the model id additionally tells
/// us (v1.0.101). Keeps the host authoritative for the FAMILY while letting a
/// newer version switch to its real dialect.
pub(super) fn refine_by_model(cap: Capability, m: &str) -> Capability {
    // v1.0.104: model-level truth beats the host. gpt-oss speaks exactly one
    // control (`reasoning_effort: low|medium|high`) on EVERY server that hosts
    // it — Ollama, vLLM, llama.cpp, LM Studio, Groq, Together, OpenRouter — so
    // the host's dialect must not override it. Before this rule an Ollama-hosted
    // gpt-oss was given `thinking: true`, which it ignores, and a vLLM-hosted
    // one fell through to "unknown" (no intensity control at all).
    if m.contains("gpt-oss") || m.contains("gptoss") {
        return registry(ThinkingWire::GptOss);
    }
    if gpt5_xhigh(m) {
        return registry(ThinkingWire::OpenAIXHigh);
    }
    match cap.wire {
        // v1.0.104: reasoning-only distillations cannot be silenced. Sending an
        // OFF flag to llama.cpp / LM Studio / Ollama for them is a wasted 400.
        ThinkingWire::Ollama
            if m.contains("-r1")
                || m.contains("qwq")
                || m.contains("reasoner")
                || m.contains("thinking") =>
        {
            registry(ThinkingWire::AlwaysOn)
        }
        ThinkingWire::Gemini => {
            if gemini_major(m).is_some_and(|v| v >= 3) {
                return registry(ThinkingWire::GeminiLevel);
            }
            // Gemini 2.5 Pro cannot stop thinking: budget 0 is a 400.
            if m.contains("2.5-pro") || m.contains("2-5-pro") {
                let mut c = cap;
                c.can_disable = false;
                c.thinks_by_default = true;
                return c;
            }
            cap
        }
        ThinkingWire::OpenAIReasoning if gpt5_flexible(m) => registry(ThinkingWire::OpenAIFlexible),
        ThinkingWire::Xai if grok_major(m).is_some_and(|v| v >= 4) => {
            registry(ThinkingWire::AlwaysOn)
        }
        // v1.0.102: Qwen4+ on DashScope is a hybrid thinker — OFF needs the
        // budget-zero form as well as enable_thinking:false.
        ThinkingWire::QwenDashscope if qwen_hybrid_family(m) => {
            registry(ThinkingWire::QwenHybrid)
        }
        ThinkingWire::MiniMax => {
            let mut c = cap;
            c.thinks_by_default = true;
            c
        }
        // v1.0.103: Kimi K3+ gained an effort ladder; K2 stays on/off only.
        ThinkingWire::Moonshot if kimi_major(m).is_some_and(|v| v >= 3) => {
            registry(ThinkingWire::MoonshotEffort)
        }
        // v1.0.103: GLM 5+ (incl. 5.3 flash) gained an effort ladder.
        ThinkingWire::Glm if glm_major(m).is_some_and(|v| v >= 5) => {
            registry(ThinkingWire::GlmEffort)
        }
        _ => cap,
    }
}

/// Best-guess dialect from a model id alone. Used for relays, and only there —
/// on a first-party host the URL already decided.
pub(super) fn wire_from_model(model: &str) -> Option<ThinkingWire> {
    let m = model.to_lowercase();
    // v1.0.104: gpt-oss is served by vLLM, Ollama, Groq, Together, Fireworks
    // and OpenRouter with exactly one control (`reasoning_effort`). It must be
    // matched BEFORE the generic OpenAI family rule, which would otherwise give
    // it `max_completion_tokens` + a bogus "none" OFF form.
    if m.contains("gpt-oss") || m.contains("gptoss") {
        return Some(ThinkingWire::GptOss);
    }
    if gpt5_xhigh(&m) {
        return Some(ThinkingWire::OpenAIXHigh);
    }
    // Aggregator ids are namespaced (`anthropic/claude-3.7-sonnet`), so a bare
    // `contains` is the right check.
    if m.contains("claude") {
        return Some(ThinkingWire::Anthropic);
    }
    if m.contains("gemini") {
        if gemini_major(&m).is_some_and(|v| v >= 3) {
            return Some(ThinkingWire::GeminiLevel);
        }
        return Some(ThinkingWire::Gemini);
    }
    if m.contains("grok") {
        if grok_major(&m).is_some_and(|v| v >= 4) {
            return Some(ThinkingWire::AlwaysOn);
        }
        return Some(ThinkingWire::Xai);
    }
    // v1.0.101: Mistral's reasoner family thinks unconditionally.
    if m.contains("magistral") {
        return Some(ThinkingWire::AlwaysOn);
    }
    if m.contains("glm") || m.contains("chatglm") {
        if glm_major(&m).is_some_and(|v| v >= 5) {
            return Some(ThinkingWire::GlmEffort);
        }
        return Some(ThinkingWire::Glm);
    }
    if m.contains("kimi") || m.contains("moonshot") {
        if kimi_major(&m).is_some_and(|v| v >= 3) {
            return Some(ThinkingWire::MoonshotEffort);
        }
        return Some(ThinkingWire::Moonshot);
    }
    if m.contains("minimax") || m.contains("abab") {
        return Some(ThinkingWire::MiniMax);
    }
    if m.contains("qwen") || m.contains("qwq") || m.contains("tongyi") {
        if qwen_hybrid_family(&m) {
            return Some(ThinkingWire::QwenHybrid);
        }
        return Some(ThinkingWire::QwenDashscope);
    }
    // v1.0.102: Ark's Doubao/Seed family speaks thinking.type, not the
    // generic enable_thinking flag.
    if m.contains("doubao") || m.contains("seed-") {
        return Some(ThinkingWire::Doubao);
    }
    if gpt_reasoning_family(&m) {
        if gpt5_flexible(&m) {
            return Some(ThinkingWire::OpenAIFlexible);
        }
        return Some(ThinkingWire::OpenAIReasoning);
    }
    // v1.0.72 (audit G3): families that DO expose `enable_thinking` but had no
    // model rule, so a relay call for them silently fell back to prompt
    // injection.
    for needle in [
        "ernie", "hunyuan", "step-", "stepfun", "mimo", "baichuan", "yi-", "nemotron", "olmo",
    ] {
        if m.contains(needle) {
            return Some(ThinkingWire::EnableThinking);
        }
    }
    // Generic fallback: the vendor registry's model-id table (the same data
    // that drives the UI catalog and the context-window table). Every vendor
    // is an equal row there — no vendor-specific branch belongs in this file.
    if let Some(v) = crate::vendors::by_model_id(&m) {
        return Some(v.wire);
    }
    None
}

impl ThinkingWire {
    /// The canonical name used by `wire_names()`, the profile override and the
    /// GUI's i18n keys (`wire.<name>`).
    ///
    /// v1.0.71: the server used to report `format!("{:?}", wire).to_lowercase()`,
    /// which produced values like `openaireasoning` / `promptinject` — not in
    /// the vocabulary the UI translates or accepts, so the "Detected:" line fell
    /// back to the raw debug string and could not be fed back into the override
    /// field. One name table now drives all three.
    pub fn as_name(&self) -> &'static str {
        match self {
            ThinkingWire::ThinkingTypeEffort => "thinking-type-effort",
            ThinkingWire::QwenDashscope => "qwen",
            ThinkingWire::Ollama => "ollama",
            ThinkingWire::MiniMax => "minimax",
            ThinkingWire::Glm => "glm",
            ThinkingWire::Moonshot => "moonshot",
            ThinkingWire::OpenAIReasoning => "openai",
            ThinkingWire::Anthropic => "anthropic",
            ThinkingWire::Gemini => "gemini",
            ThinkingWire::Xai => "xai",
            ThinkingWire::OpenRouter => "openrouter",
            ThinkingWire::EnableThinking => "enable-thinking",
            ThinkingWire::PromptInject => "none",
            ThinkingWire::AlwaysOn => "always-on",
            ThinkingWire::GeminiLevel => "gemini-level",
            ThinkingWire::OpenAIFlexible => "openai-flex",
            ThinkingWire::QwenHybrid => "qwen-hybrid",
            ThinkingWire::Doubao => "doubao",
            ThinkingWire::MoonshotEffort => "moonshot-effort",
            ThinkingWire::GlmEffort => "glm-effort",
            ThinkingWire::GptOss => "gpt-oss",
            ThinkingWire::OpenAIXHigh => "openai-xhigh",
        }
    }
}

/// Parse a user-supplied dialect name (profile override) into a wire.
///
/// Accepts the same spellings the UI offers. `auto`/empty means "detect".
pub fn wire_from_name(name: &str) -> Option<ThinkingWire> {
    match name.trim().to_lowercase().as_str() {
        "" | "auto" | "detect" => None,
        // Legacy spelling kept so profiles saved before the generic dialect
        // existed keep working; the canonical name is the generic one.
        "deepseek" | "thinking-type-effort" | "thinking-type" | "thinking-effort" => {
            Some(ThinkingWire::ThinkingTypeEffort)
        }
        "qwen" | "dashscope" | "qwen-dashscope" | "aliyun" => Some(ThinkingWire::QwenDashscope),
        "ollama" => Some(ThinkingWire::Ollama),
        "minimax" => Some(ThinkingWire::MiniMax),
        "glm" | "zhipu" | "bigmodel" => Some(ThinkingWire::Glm),
        "moonshot" | "kimi" => Some(ThinkingWire::Moonshot),
        "openai" | "o-series" | "reasoning-effort" => Some(ThinkingWire::OpenAIReasoning),
        "anthropic" | "claude" | "budget-tokens" => Some(ThinkingWire::Anthropic),
        "gemini" | "google" => Some(ThinkingWire::Gemini),
        "xai" | "grok" => Some(ThinkingWire::Xai),
        "openrouter" | "router" => Some(ThinkingWire::OpenRouter),
        "enable-thinking" | "enable_thinking" | "ernie" | "hunyuan" | "stepfun" | "mimo"
        | "baichuan" | "nvidia" => Some(ThinkingWire::EnableThinking),
        "none" | "off" | "prompt" | "prompt-inject" => Some(ThinkingWire::PromptInject),
        "always-on" | "always_on" | "magistral" => Some(ThinkingWire::AlwaysOn),
        "gemini-level" | "gemini3" | "gemini-3" | "thinking-level" => {
            Some(ThinkingWire::GeminiLevel)
        }
        "openai-flex" | "gpt-5.1" | "gpt51" => Some(ThinkingWire::OpenAIFlexible),
        "qwen-hybrid" | "qwen4" | "qwen-4" => Some(ThinkingWire::QwenHybrid),
        "doubao" | "ark" | "seed" | "volces" => Some(ThinkingWire::Doubao),
        "moonshot-effort" | "kimi-effort" | "kimi-k3" | "kimi3" => {
            Some(ThinkingWire::MoonshotEffort)
        }
        "glm-effort" | "glm5" | "glm-5" => Some(ThinkingWire::GlmEffort),
        "gpt-oss" | "gptoss" | "oss" => Some(ThinkingWire::GptOss),
        "openai-xhigh" | "xhigh" | "codex-max" => Some(ThinkingWire::OpenAIXHigh),
        _ => None,
    }
}

/// Can the named dialect be offered in the profile dropdown? Used by the GUI.
pub fn wire_names() -> &'static [&'static str] {
    &[
        "auto",
        "thinking-type-effort",
        "qwen",
        "anthropic",
        "gemini",
        "openai",
        "xai",
        "glm",
        "moonshot",
        "minimax",
        "openrouter",
        "enable-thinking",
        "always-on",
        "gemini-level",
        "openai-flex",
        "qwen-hybrid",
        "doubao",
        "moonshot-effort",
        "glm-effort",
        "gpt-oss",
        "openai-xhigh",
        "ollama",
        "none",
    ]
}

pub(super) fn cache() -> &'static RwLock<HashMap<CacheKey, Capability>> {
    static CACHE: OnceLock<RwLock<HashMap<CacheKey, Capability>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Resolve the dialect. Order: explicit override > first-party host > relay
/// heuristics (model id) > local Ollama > unknown.
/// v1.0.102: the first-party host rule for a URL, if any. A vendor's own
/// endpoint is AUTHORITATIVE: lenient hosts (DashScope among them) answer 200
/// to ANY unknown thinking field, so a probe "acceptance" there proves
/// nothing — letting it override the host rule is exactly how qwen4-max ended
/// up on the OpenAI dialect, whose OFF form sends nothing, so the model kept
/// thinking with the toggle off.
pub fn host_wire(base_url: &str) -> Option<ThinkingWire> {
    let u = base_url.to_lowercase();
    if let Some(w) = HOST_RULES
        .iter()
        .find(|r| u.contains(r.needle))
        .map(|r| r.wire)
    {
        return Some(w);
    }
    // v1.0.104: the vendor registry is the single source of truth for every
    // vendor the hand-written table does not name. Order matters: the specific
    // hand-written rules above keep their exact historical behaviour, and the
    // registry only fills the gaps (it is longest-needle-first, so a specific
    // child host still beats its generic parent).
    //
    // RELAYS are deliberately excluded: an aggregator's own wire says nothing
    // about the vendor behind the model (siliconflow serving Claude must still
    // get the Anthropic budget dialect), so a relay must fall through to the
    // model-id inference below.
    crate::vendors::by_base_url(&u)
        .filter(|v| v.kind != crate::vendors::VendorKind::Relay)
        .map(|v| v.wire)
}

pub(super) fn detect(model: &str, base_url: &str, override_name: &str) -> Capability {
    // v1.0.96: an explicit choice always wins.
    if let Some(w) = wire_from_name(override_name) {
        return registry(w);
    }

    let m = model.to_lowercase();
    let u = base_url.to_lowercase();

    // v1.0.102: a first-party host beats the probe cache (see host_wire).
    if let Some(w) = host_wire(&u) {
        return refine_by_model(registry(w), &m);
    }

    // Otherwise, if this endpoint has been probed recently, its *measured*
    // dialect beats the static table — that is what makes a model released
    // after this build still get working thinking controls on relays.
    if override_name.trim().is_empty() || override_name.trim().eq_ignore_ascii_case("auto") {
        if let Some(name) = crate::probe::wire_for(base_url, model) {
            if let Some(w) = wire_from_name(&name) {
                return registry(w);
            }
        }
    }

    // Local inference servers (Ollama / LM Studio / llama.cpp / vLLM / SGLang /
    // MLX / LocalAI). The registry knows their usual ports.
    //
    // v1.0.104: this branch used to answer "unknown" for EVERY local model
    // except a Qwen id, so a locally served gpt-oss (the most widely deployed
    // open-weights reasoner) got no intensity control at all even though vLLM,
    // Ollama and llama.cpp all accept `reasoning_effort` for it. Reasoning-only
    // distillations are detected too: they accept no OFF flag, so sending one
    // is a wasted 400 — the honest dialect is AlwaysOn.
    let local_vendor =
        crate::vendors::by_base_url(&u).filter(|v| v.kind == crate::vendors::VendorKind::Local);
    let is_local = local_vendor.is_some()
        || u.contains("127.0.0.1")
        || u.contains("localhost")
        || u.contains("0.0.0.0")
        || u.contains("[::1]");
    if is_local {
        if m.contains("gpt-oss") || m.contains("gptoss") {
            return registry(ThinkingWire::GptOss);
        }
        if m.contains("-r1")
            || m.contains("qwq")
            || m.contains("reasoner")
            || m.contains("thinking")
            || m.contains("magistral")
        {
            return registry(ThinkingWire::AlwaysOn);
        }
        // Only Qwen3+ reacts to Ollama's top-level `thinking` flag.
        if m.contains("qwen") {
            return registry(ThinkingWire::Ollama);
        }
        return Capability::unknown();
    }

    // OpenAI proper: only the reasoning family accepts `reasoning_effort`.
    if u.contains("openai.com") {
        if gpt_reasoning_family(&m) || m.contains("reasoning") {
            if gpt5_xhigh(&m) {
                return registry(ThinkingWire::OpenAIXHigh);
            }
            if gpt5_flexible(&m) {
                return registry(ThinkingWire::OpenAIFlexible);
            }
            return registry(ThinkingWire::OpenAIReasoning);
        }
        return Capability::unknown();
    }

    // Relays: URL is generic, so trust the model id. This is what makes a
    // one-api / siliconflow / aihubmix endpoint light up the right tiers
    // instead of showing nothing.
    if is_relay(&u) {
        if let Some(w) = wire_from_model(&m) {
            return registry(w);
        }
        // OpenRouter has a portable `reasoning` field of its own.
        if u.contains("openrouter.ai") {
            return registry(ThinkingWire::OpenRouter);
        }
        // v1.0.85 — a relay serving a model id nobody has catalogued yet
        // (a vendor release newer than this build). Speak the most widely
        // understood dialect instead of showing nothing: most relays pass
        // `reasoning_effort` straight through, and if the upstream rejects it
        // the provider retries the turn without thinking params and caches
        // that verdict, so a wrong guess costs exactly one request.
        // v1.1.6 (B-line fail-open): a GUESSED dialect carries no evidence, so
        // it must not claim an OFF form. Note (review #10): the registry entry
        // for OpenAIReasoning ALREADY has can_disable=false and apply() emits
        // nothing for a disabled directive — so this branch adds no behaviour.
        // It stays explicit as the place where the rule is visible, and the
        // test below pins both halves (capability + wire) against regression.
        if crate::openai_provider::reasoning_capable(&m) {
            return registry(ThinkingWire::OpenAIReasoning);
        }
        return Capability::unknown();
    }

    // Unknown endpoint. It is most likely an unlisted relay (one-api, a
    // company-internal proxy, a self-hosted gateway), so trust the model id.
    //
    // v1.0.71: this used to accept only the OpenAI/DeepSeek spelling, which
    // meant a proxy serving Claude showed NO intensity tiers at all and Auto
    // reasoning stayed off — even though the upstream accepts a thinking
    // budget. Guessing is safe now because a wrong guess is recovered
    // automatically: the provider retries the turn without thinking params and
    // caches that verdict per endpoint.
    if let Some(w) = wire_from_model(&m) {
        return registry(w);
    }

    // v1.0.85 — self-hosted gateway / brand-new first-party host with a model
    // id this build has never seen. Same reasoning as the relay branch above.
    // v1.1.6 (B-line fail-open): same rule — see the note in the relay branch;
    // the registry entry already refuses to claim an OFF form.
    if crate::openai_provider::reasoning_capable(&m) {
        return registry(ThinkingWire::OpenAIReasoning);
    }

    Capability::unknown()
}

/// Resolve a model's thinking capability with an explicit dialect override
/// (`ModelProfile::thinking_wire`; empty/"auto" = detect).
pub fn capability_for_with(model: &str, base_url: &str, override_name: &str) -> Capability {
    if model.trim().is_empty() {
        return Capability::unknown();
    }
    let key: CacheKey = (
        model.to_lowercase(),
        base_url.to_lowercase(),
        override_name.trim().to_lowercase(),
    );
    if let Some(c) = cache().read().get(&key) {
        return c.clone();
    }
    let cap = detect(model, base_url, override_name);
    cache().write().insert(key, cap.clone());
    cap
}

/// Resolve a model's thinking capability (auto-detection only).
pub fn capability_for(model: &str, base_url: &str) -> Capability {
    capability_for_with(model, base_url, "")
}

/// Forget every cached capability. Called when the user edits a profile so a
/// corrected base URL / dialect takes effect without an app restart.
pub fn invalidate_cache() {
    cache().write().clear();
}

/// True when the model has a NATIVE thinking API (used by Auto mode upstream).
pub fn is_native_thinking_capable(model: &str, base_url: &str) -> bool {
    !matches!(
        capability_for(model, base_url).wire,
        ThinkingWire::PromptInject
    )
}

/// Same as [`is_native_thinking_capable`] but honouring a dialect override.
pub fn is_native_thinking_capable_with(model: &str, base_url: &str, over: &str) -> bool {
    !matches!(
        capability_for_with(model, base_url, over).wire,
        ThinkingWire::PromptInject
    )
}

/// OpenAI o-series effort wire string (no "max" tier).
pub(super) fn openai_effort_wire(e: ReasoningEffort) -> &'static str {
    match e {
        ReasoningEffort::Max | ReasoningEffort::High => "high",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::Low => "low",
    }
}

/// Claude `budget_tokens` for a tier. The API requires a budget strictly
/// smaller than `max_tokens`, and 1024 is its documented minimum.
pub(super) fn anthropic_budget(e: ReasoningEffort) -> u32 {
    match e {
        ReasoningEffort::Low => 1024,
        ReasoningEffort::Medium => 4096,
        ReasoningEffort::High => 16_384,
        ReasoningEffort::Max => 31_984,
    }
}

/// v1.0.72 (audit G7): DashScope/Qwen `thinking_budget` for a tier.
///
/// Qwen reused `gemini_budget`, which is 8x too coarse for DashScope's
/// documented 1k/4k/8k ladder — a "Medium" Qwen request asked for 8192 and was
/// routinely rejected or silently clamped.
pub(super) fn qwen_budget(e: ReasoningEffort) -> u32 {
    match e {
        ReasoningEffort::Low => 1024,
        ReasoningEffort::Medium => 4096,
        ReasoningEffort::High | ReasoningEffort::Max => 8192,
    }
}

/// Gemini 2.5 `thinking_budget` for a tier (-1 would mean dynamic/unbounded).
pub(super) fn gemini_budget(e: ReasoningEffort) -> u32 {
    match e {
        ReasoningEffort::Low => 1024,
        ReasoningEffort::Medium => 8192,
        ReasoningEffort::High | ReasoningEffort::Max => 24_576,
    }
}
