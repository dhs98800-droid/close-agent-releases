//! thinking.rs — standalone thinking-control engine.
//!
//! Owns everything about chain-of-thought control, so the GUI toggle and the
//! intensity picker are REAL, not decorative:
//!
//! 1. CAPABILITY DISCOVERY (information sources, highest priority first):
//!    a. an explicit per-profile override (`thinking_wire` in the model
//!       profile). This is the escape hatch for relays/aggregators whose URL
//!       and model name say nothing about the upstream vendor;
//!    b. the endpoint URL (an official vendor host implies that vendor's
//!       dialect);
//!    c. the model name (used for relays, where the URL is generic but the
//!       model id still names the upstream family, e.g. `anthropic/claude-…`);
//!    d. prompt-injection fallback, which never fails the request.
//!    The result is cached per (model, base_url, override).
//!
//! 2. DIRECTIVE RESOLUTION: user intent (on/off + intensity) x capability ->
//!    a `Directive` naming exactly what this endpoint accepts.
//!
//! 3. WIRE APPLICATION: `apply()` turns a Directive into concrete request
//!    fields. Every field is `skip_serializing_if = None` on the wire struct,
//!    so a provider that does not understand a dialect never receives it.
//!
//! ## Why the tier list is data, not code
//!
//! The GUI's intensity dropdown is rendered from `supported_efforts()`. A
//! vendor that physically accepts only `low|high` must therefore REPORT only
//! those two tiers — anything else is a UI lie the user discovers when the
//! request 400s. Each dialect below declares its real tier set, and the
//! mapping from tier -> wire value lives in the same table so the two can
//! never drift apart.

use crate::config::ReasoningEffort;

use parking_lot::RwLock;

use serde_json::{json, Value};

use std::collections::HashMap;

use std::sync::OnceLock;

/// How a provider expresses thinking control on the wire.
///
/// Each variant is one *dialect*, not one company: several vendors share the
/// `reasoning_effort` spelling, which is why it appears more than once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingWire {
    /// Generic "thinking switch + capped effort ladder" dialect:
    /// `thinking = {"type":"enabled"|"disabled"}` plus `reasoning_effort`
    /// limited to a declared tier subset (here high|max). Any vendor whose API
    /// behaves this way is just a row in the vendor table pointing at it.
    ThinkingTypeEffort,
    /// DashScope / Bailian compatible-mode: `enable_thinking = bool`, and for
    /// Qwen3 `thinking_budget = tokens`.
    QwenDashscope,
    /// Qwen served by Ollama: top-level `thinking = bool`.
    Ollama,
    /// MiniMax: `reasoning_split = true` separates thinking from content.
    MiniMax,
    /// Zhipu GLM (open.bigmodel.cn / api.z.ai): `thinking = {"type": …}`.
    Glm,
    /// Moonshot / Kimi thinking models: `thinking = {"type": …}`.
    Moonshot,
    /// OpenAI o-series / gpt-5: `reasoning_effort` (low|medium|high).
    OpenAIReasoning,
    /// OpenAI-compatible Claude endpoints: `thinking = {"type":"enabled",
    /// "budget_tokens": N}`, tiers map onto the token budget.
    Anthropic,
    /// Gemini OpenAI-compat layer: `thinking_config.thinking_budget`.
    Gemini,
    /// xAI Grok: `reasoning_effort` where grok-3-mini accepts low|high only.
    Xai,
    /// OpenRouter's unified `reasoning` object — the only portable way to ask
    /// an aggregator for a specific effort.
    OpenRouter,
    /// v1.0.72 (audit G2): the generic `enable_thinking: bool` family. Many
    /// Chinese vendors ship this exact field on their OpenAI-compatible
    /// surface (Baidu ERNIE via Qianfan, Tencent Hunyuan, StepFun, Xiaomi
    /// MiMo, ByteDance Seed/Doubao on Ark, Baichuan, 01.AI, NVIDIA NIM).
    /// Before this variant they were recognised by NAME but had no dialect,
    /// so their native thinking flag was never sent.
    EnableThinking,
    /// No native thinking API: prompt-injection fallback when forced on.
    PromptInject,
    /// v1.0.101: always-on thinkers with NO wire control (Grok-4+, Mistral
    /// Magistral, DeepSeek-R1-style reasoner-only ids). They reject every
    /// effort/budget field, so the honest plan is to send nothing.
    AlwaysOn,
    /// v1.0.101: Gemini 3 replaced the token budget with `thinking_level`
    /// ("low"|"high"). A budget of 0 is a 400 on these models.
    GeminiLevel,
    /// v1.0.101: GPT-5.1+ accepts `reasoning_effort: "none"` — the first
    /// OpenAI reasoning family with a real OFF switch on the wire.
    OpenAIFlexible,
    /// v1.0.102: Qwen4+ flagship hybrids (qwen4-max …). `enable_thinking`
    /// alone no longer silences them — the thinking loop also honours
    /// `thinking_budget`, and OFF must send BOTH `enable_thinking: false`
    /// AND `thinking_budget: 0` or the model keeps thinking.
    QwenHybrid,
    /// v1.0.102: ByteDance Ark (Doubao / Seed): `thinking = {"type":
    /// "enabled"|"disabled"}`. The generic `enable_thinking` flag is ignored
    /// on Ark, which is why "off" never reached these models before.
    Doubao,
    /// v1.0.103: Kimi K3+ (K3, K3.1 Pro, …). Keeps `thinking = {"type": …}`
    /// and adds `reasoning_effort` (low|medium|high) — the K2 line had no
    /// intensity control, so the family match alone hid the picker.
    MoonshotEffort,
    /// v1.0.103: GLM 5+ (5.3 flash, 5.4, 5.5, …). Keeps `thinking = {"type":
    /// …}` and adds `reasoning_effort` (low|medium|high). GLM 4.x stays on
    /// the plain on/off dialect.
    GlmEffort,
    /// v1.0.104: `openai/gpt-oss-*` — the open-weights reasoning family that
    /// every local runtime and most aggregators now serve. The ONLY control it
    /// accepts is `reasoning_effort` (low|medium|high); it has no OFF form and
    /// no `thinking` object, so an earlier build sent it the generic
    /// OpenAI/unknown dialect and its intensity picker lied on vLLM, Ollama,
    /// Groq, Together and OpenRouter alike.
    GptOss,
    /// v4.4.0: OpenAI's extended ladder on the `codex-max` models —
    /// `reasoning_effort` adds a fourth, higher tier `xhigh` (low|medium|high|
    /// xhigh) and there is no OFF form. Only ids that explicitly carry
    /// `codex-max` select it, so plain gpt-5.1/5.2 keep their flexible dialect.
    OpenAIXHigh,
}

/// Static per-dialect knowledge.
#[derive(Debug, Clone)]
pub struct Capability {
    pub wire: ThinkingWire,
    /// Effort tiers the vendor API physically accepts, low → max. Empty means
    /// the model thinks (or not) but exposes no adjustable intensity.
    pub efforts: &'static [ReasoningEffort],
    /// The model thinks even when not asked (cannot be silenced).
    pub thinks_by_default: bool,
    /// Can thinking be explicitly switched OFF on the wire?
    pub can_disable: bool,
}

const LOW_MED_HIGH: &[ReasoningEffort] = &[
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
];

const LOW_HIGH: &[ReasoningEffort] = &[ReasoningEffort::Low, ReasoningEffort::High];

const HIGH_MAX: &[ReasoningEffort] = &[ReasoningEffort::High, ReasoningEffort::Max];

// v1.1.6 (measured on bigmodel glm-5.3): the API rejects "medium" with the same
// 1210 code as a disabled thinking switch. Accepted words: low, high, max.
const GLM_EFFORT_TIERS: &[ReasoningEffort] = &[
    ReasoningEffort::Low,
    ReasoningEffort::High,
    ReasoningEffort::Max,
];

const ALL_TIERS: &[ReasoningEffort] = &[
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Max,
];

/// One recognised vendor host -> dialect.
struct HostRule {
    needle: &'static str,
    wire: ThinkingWire,
}

/// Official first-party hosts. A match here is authoritative: the URL tells us
/// the dialect even when the model id is unfamiliar.
const HOST_RULES: &[HostRule] = &[
    HostRule {
        needle: "dashscope",
        wire: ThinkingWire::QwenDashscope,
    },
    HostRule {
        needle: "aliyuncs.com",
        wire: ThinkingWire::QwenDashscope,
    },
    HostRule {
        needle: "api.minimaxi",
        wire: ThinkingWire::MiniMax,
    },
    HostRule {
        needle: "api.minimax",
        wire: ThinkingWire::MiniMax,
    },
    HostRule {
        needle: "bigmodel.cn",
        wire: ThinkingWire::Glm,
    },
    HostRule {
        needle: "api.z.ai",
        wire: ThinkingWire::Glm,
    },
    HostRule {
        needle: "open.bigmodel",
        wire: ThinkingWire::Glm,
    },
    HostRule {
        needle: "api.moonshot.cn",
        wire: ThinkingWire::Moonshot,
    },
    HostRule {
        needle: "api.moonshot.ai",
        wire: ThinkingWire::Moonshot,
    },
    HostRule {
        needle: "api.anthropic.com",
        wire: ThinkingWire::Anthropic,
    },
    HostRule {
        needle: "generativelanguage.googleapis.com",
        wire: ThinkingWire::Gemini,
    },
    HostRule {
        needle: "api.x.ai",
        wire: ThinkingWire::Xai,
    },
    HostRule {
        needle: "openrouter.ai",
        wire: ThinkingWire::OpenRouter,
    },
    // v1.0.72 (audit G2): these vendors were listed in `reasoning_capable`
    // by name only — the URL rule and the dialect were missing, so their
    // native thinking flag was unreachable.
    HostRule {
        needle: "aip.baidubce.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "qianfan.baidubce.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "hunyuan.tencentcloudapi.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "api.stepfun.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "api.xiaomimimo.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "ark.cn-beijing.volces.com",
        wire: ThinkingWire::Doubao,
    },
    HostRule {
        needle: "volces.com",
        wire: ThinkingWire::Doubao,
    },
    HostRule {
        needle: "api.baichuan-ai.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "api.lingyiwanwu.com",
        wire: ThinkingWire::EnableThinking,
    },
    HostRule {
        needle: "integrate.api.nvidia.com",
        wire: ThinkingWire::EnableThinking,
    },
];

/// Relay / aggregator hosts. The URL is generic, so the dialect must be
/// inferred from the model id (see `wire_from_model`). OpenRouter is listed
/// separately above because it has its own unified `reasoning` field.
const RELAY_HOSTS: &[&str] = &[
    "api.siliconflow",
    "siliconflow.cn",
    "api.together",
    "api.groq.com",
    "api.fireworks.ai",
    "api.deepinfra.com",
    "api.aihubmix.com",
    "aihubmix.com",
    "dmxapi",
    "302.ai",
    "one-api",
    "new-api",
    "api.oaiproxy",
    "openai-proxy",
    "api.gptsapi",
    "api.closeai",
    "apifox.ai",
    "api.lkeap",
    "api.hunyuan",
    "api.baichuan",
    "api.stepfun",
    "api.lingyiwanwu",
    "api.01.ai",
    "api.mistral.ai",
    "api.cohere",
    "api.perplexity",
    "api.venice",
    "api.kluster",
    "api.redpill",
];

/// Capability cache keyed by (model, base_url, override).
type CacheKey = (String, String, String);

// ---- v1.0.72 (audit P0-3): the budget must fit inside the output cap ------

/// `thinking.budget_tokens` is only valid when `budget_tokens < max_tokens`.
/// With the shipped defaults (`max_tokens = 4096`) every tier above Low was
/// guaranteed to come back as HTTP 400 — Medium sat exactly on the boundary and
/// High/Max were 4-8x over it, so thinking was unusable on that vendor.
pub const BUDGET_HEADROOM: u32 = 1024;

/// Documented minimum budget.
pub const MIN_THINKING_BUDGET: u32 = 1024;

/// Hard ceiling for the automatic output-cap raise. Claude's documented maximum
/// output is 64k; asking for more is a guaranteed 400, so we clamp instead of
/// promising something the API will reject.
pub const MAX_AUTO_OUTPUT: u32 = 64_000;

/// The resolved plan for one model request.
#[derive(Debug, Clone)]
pub struct Directive {
    pub enabled: bool,
    pub effort: Option<ReasoningEffort>,
    pub wire: ThinkingWire,
    pub can_disable: bool,
}

/// The concrete request fields produced from a Directive.
///
/// Every member is optional so `skip_serializing_if` keeps dialects disjoint:
/// a dialect never carries another dialect's fields, and vice versa.
#[derive(Debug, Clone, Default)]
pub struct WireThinking {
    pub enable_thinking: Option<bool>,
    pub thinking: Option<Value>,
    pub reasoning_effort: Option<String>,
    pub reasoning_split: Option<bool>,
    /// OpenRouter's unified reasoning object.
    pub reasoning: Option<Value>,
    /// DashScope / Gemini token budget.
    pub thinking_budget: Option<u32>,
    /// Gemini's nested config object (OpenAI-compat layer).
    pub thinking_config: Option<Value>,
    /// True only for PromptInject models forced ON: caller prepends a
    /// "think step by step" instruction to the last user message.
    pub prompt_inject: bool,
}

#[cfg(test)]
#[test]
fn enable_thinking_vendors_are_reachable_by_host() {
    // v1.0.72 (audit G2): these hosts had a NAME in `reasoning_capable` but
    // no HostRule/dialect, so their native flag was never sent.
    for host in [
        "https://qianfan.baidubce.com/v2",
        "https://api.stepfun.com/v1",
        "https://api.baichuan-ai.com/v1",
        "https://integrate.api.nvidia.com/v1",
    ] {
        let cap = resolve_with("some-model", host, "", true, None);
        assert_eq!(
            cap.wire,
            ThinkingWire::EnableThinking,
            "host {host} must map to the enable_thinking dialect"
        );
        assert!(cap.can_disable, "enable_thinking is an on/off flag");
    }
}

#[test]
fn enable_thinking_reaches_the_wire() {
    let d = Directive {
        wire: ThinkingWire::EnableThinking,
        enabled: true,
        effort: Some(ReasoningEffort::High),
        can_disable: true,
    };
    let w = apply(&d);
    assert_eq!(w.enable_thinking, Some(true), "flag must be serialized");
    assert!(
        w.reasoning_effort.is_none(),
        "this family has no effort tiers"
    );
}

#[test]
fn qwen_budget_uses_dashscope_ladder_not_gemini() {
    // v1.0.72 (audit G7): Qwen reused Gemini's 8k/24k ladder.
    assert_eq!(qwen_budget(ReasoningEffort::Low), 1024);
    assert_eq!(qwen_budget(ReasoningEffort::Medium), 4096);
    assert_eq!(qwen_budget(ReasoningEffort::High), 8192);
    assert_ne!(
        qwen_budget(ReasoningEffort::Medium),
        gemini_budget(ReasoningEffort::Medium)
    );
}

#[test]
fn unreleased_versions_of_known_families_are_auto_classified() {
    // v1.0.85 — the point of the family+version table. None of these ids
    // exist in this build's source; they are the NEXT releases.
    for m in [
        "glm-4.6",
        "glm-5.2",
        "glm-6",
        "kimi-k4",
        "kimi-k5-preview",
        "qwen4-max",
        "qwen3.5-72b",
        "claude-4.5-opus",
        "claude-5-sonnet",
        "gemini-3.5-pro",
        "grok-5",
        "ernie-5.5",
        "step-4",
        "seed-3.0",
        "nemotron-4",
        "olmo-4",
        "granite-5",
        "minimax-m3",
        "mimo-v3",
    ] {
        assert!(
            crate::openai_provider::reasoning_capable(m),
            "{m} should be auto-classified as reasoning"
        );
    }
    // Older siblings of the same families must stay OFF the picker.
    for m in [
        "glm-4",
        "glm-4.0",
        "qwen2.5:7b",
        "claude-3-opus",
        "grok-2",
        "ernie-4.0",
    ] {
        assert!(
            !crate::openai_provider::reasoning_capable(m),
            "{m} must NOT be classified as reasoning"
        );
    }
    // Plain chat models are also excluded (never-list wins over optimism).
    for m in [
        "gpt-4o",
        "gpt-4-turbo",
        "llama-2-70b",
        "claude-2.1",
        "text-embedding-3-large",
    ] {
        assert!(
            !crate::openai_provider::reasoning_capable(m),
            "{m} must NOT be classified as reasoning"
        );
    }
}

#[test]
fn qwen_exposes_the_tiers_its_wire_already_sends() {
    let cap = capability_for(
        "qwen3-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
    );
    assert_eq!(cap.wire, ThinkingWire::QwenDashscope);
    assert_eq!(
        cap.efforts.len(),
        3,
        "thinking_budget has three distinct values, so the picker must offer three tiers"
    );
}

#[test]
fn an_unknown_model_on_an_unknown_host_still_offers_tiers() {
    // A brand-new vendor reached through a self-hosted gateway. The build
    // has never heard of it; we speak the widest dialect and let the
    // retry+cache path correct a wrong guess.
    // A name that matches no vendor row in the registry at all.
    let cap = capability_for("nova-1-ultra", "https://llm.internal.example.com/v1");
    assert_ne!(
        cap.wire,
        ThinkingWire::PromptInject,
        "an unreleased model must not fall back to prompt injection only"
    );
    assert!(
        !cap.efforts.is_empty(),
        "it should offer real intensity tiers"
    );
}

#[test]
fn generic_thinking_type_effort_is_data_driven_and_works_on_any_gateway() {
    // The dialect has no vendor-named code branch: it is a generic
    // capability row reached through the vendor table / override.
    assert_eq!(
        wire_from_name("thinking-type-effort"),
        Some(ThinkingWire::ThinkingTypeEffort)
    );
    // Legacy override spelling keeps working.
    assert_eq!(
        wire_from_name("deepseek"),
        Some(ThinkingWire::ThinkingTypeEffort)
    );
    // api.deepseek.com is resolved by the generic vendor registry row,
    // not a hand-written HostRule in thinking.rs.
    assert_eq!(
        host_wire("https://api.deepseek.com/v1"),
        Some(ThinkingWire::ThinkingTypeEffort)
    );
    assert_eq!(
        wire_from_model("deepseek-chat"),
        Some(ThinkingWire::ThinkingTypeEffort)
    );
    assert_eq!(wire_from_model("totally-unknown-model"), None);

    // A custom, unlisted gateway with a DeepSeek model id goes through the
    // exact same generic path as any other model + override.
    let gateway = "https://gateway.example.com/v1";
    let cap = capability_for("deepseek-chat", gateway);
    assert_eq!(cap.wire, ThinkingWire::ThinkingTypeEffort);
    assert_eq!(cap.efforts, HIGH_MAX);
    assert!(cap.can_disable);
    let on = resolve("deepseek-chat", gateway, true, Some(ReasoningEffort::Low));
    assert_eq!(apply(&on).thinking, Some(json!({ "type": "enabled" })));
    assert_eq!(apply(&on).reasoning_effort.as_deref(), Some("high"));
    let off = resolve("deepseek-chat", gateway, false, None);
    assert_eq!(apply(&off).thinking, Some(json!({ "type": "disabled" })));

    // Model name alone does not privilege one vendor: an arbitrary id with
    // the same generic dialect override produces byte-identical fields.
    let a = resolve_with(
        "deepseek-chat",
        gateway,
        "thinking-type-effort",
        true,
        Some(ReasoningEffort::Max),
    );
    let b = resolve_with(
        "some-other-vendor-model",
        gateway,
        "thinking-type-effort",
        true,
        Some(ReasoningEffort::Max),
    );
    assert_eq!(a.wire, b.wire);
    assert_eq!(apply(&a).thinking, apply(&b).thinking);
    assert_eq!(apply(&a).reasoning_effort, apply(&b).reasoning_effort);
    assert_eq!(apply(&a).reasoning_effort.as_deref(), Some("max"));
}

#[test]
fn new_dialect_names_round_trip() {
    for name in ["enable-thinking", "ernie", "stepfun"] {
        assert_eq!(
            wire_from_name(name),
            Some(ThinkingWire::EnableThinking),
            "{name}"
        );
    }
    // v1.0.102: doubao moved to its own thinking.type dialect.
    assert_eq!(wire_from_name("doubao"), Some(ThinkingWire::Doubao));
    assert_eq!(ThinkingWire::EnableThinking.as_name(), "enable-thinking");
    assert!(
        wire_names().contains(&"enable-thinking"),
        "must be offered in the UI"
    );
}

mod apply;
mod registry;

pub use apply::apply;
pub use apply::can_disable_thinking;
pub use apply::can_disable_thinking_with;
pub use apply::clamp_budgets;
pub use apply::fit_thinking_budget;
pub use apply::is_thinking_rejected;
pub use apply::resolve;
pub use apply::resolve_with;
pub use apply::supported_efforts;
pub use apply::supported_efforts_with;
use registry::anthropic_budget;
use registry::cache;
pub use registry::capability_for;
pub use registry::capability_for_with;
use registry::detect;
use registry::gemini_budget;
use registry::gemini_major;
use registry::glm_major;
use registry::gpt5_flexible;
use registry::gpt_reasoning_family;
use registry::grok_major;
pub use registry::host_wire;
pub use registry::invalidate_cache;
pub use registry::is_native_thinking_capable;
pub use registry::is_native_thinking_capable_with;
use registry::is_relay;
use registry::kimi_major;
use registry::openai_effort_wire;
use registry::qwen_budget;
use registry::qwen_major;
use registry::refine_by_model;
use registry::registry;
use registry::wire_from_model;
pub use registry::wire_from_name;
pub use registry::wire_names;

#[cfg(test)]
mod tests;
