//! Vendor registry — ONE table that answers "what is this endpoint?".
//!
//! Before v1.0.104 the project kept the same knowledge in four unrelated
//! places: `thinking::HOST_RULES` (dialect), `config::known_context_window`
//! (window), the GUI's hard-coded `vendorOrder` array (dropdown) and an
//! ad-hoc `guessVendor()` in `app.js` (label). Adding a vendor meant editing
//! four files in two languages, so in practice only ~18 vendors ended up
//! genuinely adapted while the rest were "compatible" in name only.
//!
//! This module is now the single source of truth. Every entry carries:
//!
//! * `id`     — stable machine id (also the GUI's `vendor.<id>` i18n key)
//! * `label`  — human name shown in the UI
//! * `hosts`  — URL needles that identify the vendor (substring, lowercased)
//! * `wire`   — the thinking-control dialect the vendor's own API speaks
//! * `window` — the flagship context window (tokens)
//! * `vision` — does the flagship family accept image input
//! * `kind`   — Cloud / Relay / Local
//!
//! The second half of the registry is the BEHAVIOUR table ([`VendorWire`]):
//! how the vendor reports a tool call, whether it wants its reasoning echoed
//! back, how it spells "the output limit was reached" and which of its error
//! codes are worth a retry. v1.0.104 (audit C-07) kept that knowledge in the
//! provider — or nowhere at all — which is why every vendor was handled with
//! the generic OpenAI rules and MiniMax lost its tool calls.
//!
//! `thinking::host_wire` falls back to this table, `config` derives its
//! unknown-vendor window from it, and the HTTP API serves it to the GUI so the
//! dropdown, the label guesser and the "Detected:" line can never disagree with
//! the backend again.
//!
//! HOW TO ADD A VENDOR (no code change needed anywhere else):
//!   1. append one [`Vendor`] entry below;
//!   2. if it speaks a dialect that does not exist yet, add a
//!      `thinking::ThinkingWire` variant + its `apply()` arm + a registry row;
//!   3. that's it — the host rule, the window and the UI list all follow.

use crate::thinking::ThinkingWire;
use serde::Serialize;

/// Where the endpoint physically runs. Drives the GUI's grouping and the
/// "there is no API key, do not ask for one" rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VendorKind {
    /// First-party cloud API with its own dialect.
    Cloud,
    /// Aggregator / router: the URL identifies the host, the MODEL ID
    /// identifies the vendor behind it.
    Relay,
    /// Local inference server (Ollama / LM Studio / llama.cpp / vLLM / …).
    Local,
}

impl VendorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            VendorKind::Cloud => "cloud",
            VendorKind::Relay => "relay",
            VendorKind::Local => "local",
        }
    }
}

/// The tool-call request/response shape a vendor speaks.
///
/// v1.0.104 (audit C-07): the registry used to describe only the THINKING
/// dialect, so every vendor was assumed to speak the OpenAI
/// `tools` / `delta.tool_calls` protocol. Almost all of them do — but the
/// ones that do not are exactly the ones that silently lost their tool calls,
/// so the shape is declared per vendor instead of being assumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallStyle {
    /// `tools: [{type:"function",…}]` + `delta.tool_calls` (OpenAI, DeepSeek,
    /// MiniMax, Qwen, GLM — and every relay and local runtime).
    OpenAiFunction,
    /// Anthropic-style `tool_use` content blocks.
    AnthropicBlock,
    /// Gemini-style `functionCall` parts.
    GeminiFunctionCall,
    /// The model writes the call as prose — there is no structured field to read.
    TextEmbedded,
}

/// The behavioural half of the vendor table.
///
/// v1.0.104 (audit C-07, M-1..M-5, P2-1, P2-5): the registry above answers
/// "where does this endpoint live and how does it ask for thinking". It says
/// nothing about how the vendor BEHAVES, so every vendor was handled with the
/// generic OpenAI rules. This struct carries the behaviour that used to be
/// hard-coded in the provider (MiniMax's error codes, DeepSeek's reasoning
/// echo) or missing entirely (the vendor's spelling of "the output limit was
/// reached").
#[derive(Debug, Clone, Copy)]
pub struct VendorWire {
    /// The tool-call request/response shape this vendor speaks.
    pub tool_call_style: ToolCallStyle,
    /// The vendor requires the assistant's reasoning to be echoed back on later
    /// requests when `tools` is present (DeepSeek-style).
    pub echoes_reasoning: bool,
    /// The vendor puts its chain-of-thought INSIDE the assistant content,
    /// wrapped in `<think>…</think>` (MiniMax-style).
    pub reasoning_in_content: bool,
    /// Alternative spellings of the "output token limit reached" stop reason.
    pub stop_reason_aliases: &'static [&'static str],
    /// Vendor error codes that mean "retry with backoff".
    pub retryable_status_codes: &'static [u32],
    /// Vendor error codes that mean "permanent failure".
    pub permanent_status_codes: &'static [u32],
}

/// The stop reasons every vendor may use for "the model ran out of output
/// tokens".
///
/// v1.0.104 (audit P-C / M-4): OpenAI says `length`, Anthropic and MiniMax
/// say `max_tokens`, several Chinese gateways say `token_limit` or
/// `truncated`. 1.0.104 understood only `length`, so a truncated answer
/// reported as `max_tokens` was shown as a finished reply. The list lives
/// here so every vendor benefits without anyone re-typing it.
pub const GENERIC_STOP_REASON_ALIASES: &[&str] =
    &["max_tokens", "max_output_tokens", "token_limit", "truncated"];

impl VendorWire {
    /// The generic OpenAI-compatible behaviour every vendor starts from.
    ///
    /// A `const` so the behaviour table can be a plain `static` (the
    /// `Default` impl cannot be called in a constant initialiser).
    pub const GENERIC: VendorWire = VendorWire {
        tool_call_style: ToolCallStyle::OpenAiFunction,
        echoes_reasoning: false,
        reasoning_in_content: false,
        stop_reason_aliases: GENERIC_STOP_REASON_ALIASES,
        retryable_status_codes: &[],
        permanent_status_codes: &[],
    };
}

impl Default for VendorWire {
    /// The generic OpenAI behaviour: OpenAI-shaped tool calls, no reasoning
    /// echo, no in-content reasoning, the shared stop-reason aliases and no
    /// vendor-specific error codes.
    fn default() -> Self {
        Self::GENERIC
    }
}

/// The behaviour of every vendor that is NOT the generic OpenAI one.
///
/// A vendor that is absent from this table uses [`VendorWire::default`].
/// Keeping the exceptions explicit (instead of a field per vendor) means a
/// new vendor costs one entry and the generic path stays free of conditionals.
static VENDOR_WIRES: &[(&str, VendorWire)] = &[
    // v1.0.104 (audit M-1..M-5): MiniMax was the vendor that broke the most
    // rules: it wraps its chain-of-thought in `<think>` inside the assistant
    // content, it wants the reasoning echoed back once tools are in play, it
    // spells the output limit `max_tokens`/`length`/`token_limit`, and it
    // reports its failures as numeric `status_code`s (1002 = rate limit,
    // 1004 = bad key, 1008 = no balance).
    (
        "minimax",
        VendorWire {
            tool_call_style: ToolCallStyle::OpenAiFunction,
            echoes_reasoning: true,
            reasoning_in_content: true,
            stop_reason_aliases: &["max_tokens", "length", "token_limit"],
            retryable_status_codes: &[1002],
            permanent_status_codes: &[1004, 1008],
        },
    ),
    // v1.0.104 (audit M-1): DeepSeek rejects a request whose assistant turn
    // carries tool calls but no `reasoning_content`, so the reasoning has to
    // be echoed back.
    (
        "deepseek",
        VendorWire {
            tool_call_style: ToolCallStyle::OpenAiFunction,
            echoes_reasoning: true,
            reasoning_in_content: false,
            stop_reason_aliases: GENERIC_STOP_REASON_ALIASES,
            retryable_status_codes: &[],
            permanent_status_codes: &[],
        },
    ),
];

/// The friendly explanation each vendor gives for its own error codes.
///
/// v1.0.104 (audit M-1..M-5): the advice used to sit in a flat marker table
/// inside the provider, where the code was a magic string
/// (`"status_code":1002`). Attaching the wording to the vendor that owns the
/// code keeps the numbers in one place and lets a new vendor bring its own
/// phrasing.
pub const VENDOR_STATUS_ADVICE: &[(&str, &[(u32, &str)])] = &[
    (
        "minimax",
        &[
            (1002, "MiniMax reports rate limiting. Wait a moment and retry."),
            (1004, "MiniMax rejected the API key. Check Settings."),
            (1008, "MiniMax reports the account balance is exhausted."),
        ],
    ),
];

/// The behaviour table entry of a vendor, if it has one.
fn custom_wire(vendor_id: &str) -> Option<&'static VendorWire> {
    let id = vendor_id.trim().to_lowercase();
    VENDOR_WIRES.iter().find(|(vid, _)| *vid == id).map(|(_, w)| w)
}

/// The behaviour of one vendor (the generic OpenAI behaviour when the vendor
/// is unknown or has no special behaviour).
pub fn wire_for(vendor_id: &str) -> &'static VendorWire {
    custom_wire(vendor_id).unwrap_or(&VendorWire::GENERIC)
}

/// The behaviour of the vendor behind a model id / host pair.
///
/// The MODEL id is the stronger signal: a relay serving `deepseek-chat`
/// speaks DeepSeek's protocol even though the host is `openrouter.ai`. The
/// host is the fallback for a first-party endpoint whose model id says
/// nothing. An unknown pair gets the generic behaviour.
pub fn wire_for_model(model: &str, host: &str) -> &'static VendorWire {
    if let Some(v) = by_model_id(model) {
        if let Some(w) = custom_wire(v.id) {
            return w;
        }
    }
    if let Some(v) = by_base_url(host) {
        if let Some(w) = custom_wire(v.id) {
            return w;
        }
    }
    &VendorWire::GENERIC
}

/// The friendly explanation a vendor gives for one of its error codes.
pub fn status_advice_for(vendor_id: &str, code: u32) -> Option<&'static str> {
    VENDOR_STATUS_ADVICE
        .iter()
        .find(|(vid, _)| *vid == vendor_id.trim().to_lowercase())
        .and_then(|(_, pairs)| pairs.iter().find(|(c, _)| *c == code))
        .map(|(_, msg)| *msg)
}

/// One vendor.
#[derive(Debug, Clone, Copy)]
pub struct Vendor {
    pub id: &'static str,
    pub label: &'static str,
    /// Substring needles matched against the lowercased base URL.
    pub hosts: &'static [&'static str],
    pub wire: ThinkingWire,
    pub window: u64,
    pub vision: bool,
    pub kind: VendorKind,
}

const fn v(
    id: &'static str,
    label: &'static str,
    hosts: &'static [&'static str],
    wire: ThinkingWire,
    window: u64,
    vision: bool,
    kind: VendorKind,
) -> Vendor {
    Vendor { id, label, hosts, wire, window, vision, kind }
}

/// The registry. Ordered: first-party Chinese vendors, then frontier labs,
/// then aggregators, then local runtimes (the order the UI shows them in).
pub const VENDORS: &[Vendor] = &[
    // ── China / first-party ────────────────────────────────────────────────
    // One ordinary vendor row: the dialect is the generic
    // `ThinkingTypeEffort` capability, not a DeepSeek-specific wire.
    v("deepseek", "DeepSeek", &["api.deepseek.com"], ThinkingWire::ThinkingTypeEffort, 128_000, false, VendorKind::Cloud),
    v("qwen", "Qwen (DashScope)", &["dashscope", "aliyuncs.com"], ThinkingWire::QwenDashscope, 262_144, true, VendorKind::Cloud),
    v("glm", "Zhipu GLM", &["bigmodel.cn", "api.z.ai", "open.bigmodel"], ThinkingWire::Glm, 200_000, false, VendorKind::Cloud),
    v("kimi", "Moonshot Kimi", &["api.moonshot.cn", "api.moonshot.ai"], ThinkingWire::Moonshot, 262_144, true, VendorKind::Cloud),
    v("doubao", "ByteDance Doubao / Seed", &["volces.com", "ark.cn-beijing.volces.com"], ThinkingWire::Doubao, 262_144, true, VendorKind::Cloud),
    v("hunyuan", "Tencent Hunyuan", &["hunyuan.tencentcloudapi.com", "api.hunyuan.cloud.tencent.com"], ThinkingWire::EnableThinking, 262_144, true, VendorKind::Cloud),
    v("ernie", "Baidu ERNIE / Qianfan", &["aip.baidubce.com", "qianfan.baidubce.com"], ThinkingWire::EnableThinking, 131_072, true, VendorKind::Cloud),
    v("minimax", "MiniMax", &["api.minimaxi", "api.minimax"], ThinkingWire::MiniMax, 1_000_000, false, VendorKind::Cloud),
    v("stepfun", "StepFun Step", &["api.stepfun.com"], ThinkingWire::EnableThinking, 262_144, true, VendorKind::Cloud),
    v("spark", "iFlytek Spark", &["spark-api-open.xf-yun.com", "xf-yun.com"], ThinkingWire::EnableThinking, 32_768, false, VendorKind::Cloud),
    v("baichuan", "Baichuan", &["api.baichuan-ai.com"], ThinkingWire::EnableThinking, 32_768, false, VendorKind::Cloud),
    v("yi", "01.AI Yi", &["api.lingyiwanwu.com", "api.01.ai"], ThinkingWire::EnableThinking, 200_000, false, VendorKind::Cloud),
    v("mimo", "Xiaomi MiMo", &["api.xiaomimimo.com"], ThinkingWire::EnableThinking, 262_144, false, VendorKind::Cloud),
    v("sensetime", "SenseTime SenseNova", &["api.sensenova.cn", "sensenova"], ThinkingWire::EnableThinking, 131_072, true, VendorKind::Cloud),
    v("internlm", "InternLM", &["internlm.intern-ai.org.cn"], ThinkingWire::EnableThinking, 32_768, false, VendorKind::Cloud),
    v("modelbest", "ModelBest MiniCPM", &["api.modelbest.cn"], ThinkingWire::EnableThinking, 32_768, false, VendorKind::Cloud),
    v("ai360", "360 Zhinao", &["api.360.cn"], ThinkingWire::EnableThinking, 32_768, false, VendorKind::Cloud),

    // ── Frontier labs ──────────────────────────────────────────────────────
    v("openai", "OpenAI", &["api.openai.com"], ThinkingWire::OpenAIReasoning, 400_000, true, VendorKind::Cloud),
    v("anthropic", "Anthropic Claude", &["api.anthropic.com"], ThinkingWire::Anthropic, 200_000, true, VendorKind::Cloud),
    v("gemini", "Google Gemini", &["generativelanguage.googleapis.com"], ThinkingWire::Gemini, 1_048_576, true, VendorKind::Cloud),
    v("xai", "xAI Grok", &["api.x.ai"], ThinkingWire::Xai, 262_144, true, VendorKind::Cloud),
    // Mistral accepts no thinking-control field at all (an unknown key is a
    // 400), so the honest dialect is "send nothing": AlwaysOn.
    v("mistral", "Mistral", &["api.mistral.ai", "codestral.mistral.ai"], ThinkingWire::AlwaysOn, 131_072, false, VendorKind::Cloud),
    v("cohere", "Cohere", &["api.cohere.ai", "api.cohere.com"], ThinkingWire::AlwaysOn, 262_144, false, VendorKind::Cloud),
    v("perplexity", "Perplexity", &["api.perplexity.ai"], ThinkingWire::AlwaysOn, 131_072, false, VendorKind::Cloud),
    v("ai21", "AI21 Jamba", &["api.ai21.com", "studio.ai21.com"], ThinkingWire::AlwaysOn, 262_144, false, VendorKind::Cloud),
    v("writer", "Writer Palmyra", &["api.writer.com"], ThinkingWire::AlwaysOn, 262_144, false, VendorKind::Cloud),
    v("upstage", "Upstage Solar", &["api.upstage.ai"], ThinkingWire::AlwaysOn, 131_072, false, VendorKind::Cloud),
    v("reka", "Reka", &["api.reka.ai"], ThinkingWire::AlwaysOn, 131_072, true, VendorKind::Cloud),
    v("alephalpha", "Aleph Alpha", &["api.aleph-alpha.com"], ThinkingWire::AlwaysOn, 32_768, false, VendorKind::Cloud),
    v("yandex", "Yandex GPT", &["llm.api.cloud.yandex.net"], ThinkingWire::AlwaysOn, 32_768, false, VendorKind::Cloud),
    v("gigachat", "GigaChat", &["gigachat.devices.sberbank.ru"], ThinkingWire::AlwaysOn, 32_768, false, VendorKind::Cloud),
    v("naver", "Naver HyperCLOVA X", &["clovastudio.apigw.ntruss.com"], ThinkingWire::AlwaysOn, 32_768, false, VendorKind::Cloud),
    v("ibm", "IBM watsonx", &["watsonx.ai", "us-south.ml.cloud.ibm.com"], ThinkingWire::AlwaysOn, 131_072, false, VendorKind::Cloud),
    v("nvidia", "NVIDIA NIM", &["integrate.api.nvidia.com"], ThinkingWire::EnableThinking, 131_072, false, VendorKind::Cloud),
    v("databricks", "Databricks", &["databricks.com"], ThinkingWire::AlwaysOn, 128_000, false, VendorKind::Cloud),
    v("snowflake", "Snowflake Cortex", &["snowflakecomputing.com"], ThinkingWire::AlwaysOn, 128_000, false, VendorKind::Cloud),

    // ── Aggregators / relays ───────────────────────────────────────────────
    // These identify the HOST only; the dialect comes from the model id.
    v("openrouter", "OpenRouter", &["openrouter.ai"], ThinkingWire::OpenRouter, 128_000, true, VendorKind::Relay),
    v("siliconflow", "SiliconFlow", &["api.siliconflow", "siliconflow.cn"], ThinkingWire::OpenRouter, 128_000, true, VendorKind::Relay),
    v("groq", "Groq", &["api.groq.com"], ThinkingWire::OpenRouter, 131_072, false, VendorKind::Relay),
    v("together", "Together AI", &["api.together"], ThinkingWire::OpenRouter, 128_000, false, VendorKind::Relay),
    v("fireworks", "Fireworks AI", &["api.fireworks.ai"], ThinkingWire::OpenRouter, 128_000, false, VendorKind::Relay),
    v("deepinfra", "DeepInfra", &["api.deepinfra.com"], ThinkingWire::OpenRouter, 128_000, true, VendorKind::Relay),
    v("novita", "Novita AI", &["api.novita.ai"], ThinkingWire::OpenRouter, 128_000, true, VendorKind::Relay),
    v("nebius", "Nebius AI Studio", &["api.studio.nebius.ai", "api.nebius.ai"], ThinkingWire::OpenRouter, 128_000, false, VendorKind::Relay),
    v("hyperbolic", "Hyperbolic", &["api.hyperbolic.xyz"], ThinkingWire::OpenRouter, 128_000, false, VendorKind::Relay),
    v("cerebras", "Cerebras", &["api.cerebras.ai"], ThinkingWire::OpenRouter, 131_072, false, VendorKind::Relay),
    v("sambanova", "SambaNova", &["api.sambanova.ai"], ThinkingWire::OpenRouter, 131_072, false, VendorKind::Relay),
    v("lambda", "Lambda Inference", &["api.lambda.ai"], ThinkingWire::OpenRouter, 128_000, false, VendorKind::Relay),
    v("baseten", "Baseten", &["inference.baseten.co", "bridge.baseten.co"], ThinkingWire::OpenRouter, 128_000, false, VendorKind::Relay),
    v("vercel", "Vercel AI Gateway", &["ai-gateway.vercel.sh", "gateway.ai.vercel.sh"], ThinkingWire::OpenRouter, 128_000, true, VendorKind::Relay),
    v("requesty", "Requesty", &["router.requesty.ai"], ThinkingWire::OpenRouter, 128_000, true, VendorKind::Relay),
    v("huggingface", "Hugging Face", &["router.huggingface.co", "api-inference.huggingface.co"], ThinkingWire::OpenRouter, 32_768, false, VendorKind::Relay),

    // ── Local runtimes ─────────────────────────────────────────────────────
    v("ollama", "Ollama (local)", &["11434", "11435"], ThinkingWire::Ollama, 131_072, true, VendorKind::Local),
    v("lmstudio", "LM Studio (local)", &[":1234"], ThinkingWire::Ollama, 131_072, true, VendorKind::Local),
    v("llamacpp", "llama.cpp server (local)", &[":8080/v1", ":8081/v1", ":8082/v1"], ThinkingWire::Ollama, 131_072, false, VendorKind::Local),
    v("vllm", "vLLM (local)", &[":8000/v1", ":8000/"], ThinkingWire::Ollama, 131_072, true, VendorKind::Local),
    v("sglang", "SGLang (local)", &[":30000"], ThinkingWire::Ollama, 131_072, true, VendorKind::Local),
    v("localai", "LocalAI (local)", &[":8181"], ThinkingWire::Ollama, 32_768, false, VendorKind::Local),
    v("mlx", "MLX / mlx-lm (local)", &[":10240", "mlx"], ThinkingWire::Ollama, 131_072, false, VendorKind::Local),
    v("jan", "Jan (local)", &[":1337"], ThinkingWire::Ollama, 131_072, false, VendorKind::Local),
];

/// A local inference runtime Close can look for on its default port.
///
/// v3.1.1 (G04): the first-run wizard asks the machine "is a model server
/// already running?" before asking the user to type a URL. Each entry is one
/// of the local vendor presets above, with the endpoint its default launch
/// listens on. The list is the single source for the probe, the wizard and
/// the tests — the UI never hard-codes ports.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct LocalRuntime {
    /// Vendor id from [`VENDORS`] (`ollama`, `lmstudio`, ...).
    pub vendor: &'static str,
    /// Short human label shown on the wizard card.
    pub label: &'static str,
    /// Default OpenAI-compatible base URL for the runtime.
    pub base_url: &'static str,
}

/// The eight local runtimes Close knows how to discover.
pub const LOCAL_RUNTIMES: &[LocalRuntime] = &[
    LocalRuntime { vendor: "ollama", label: "Ollama", base_url: "http://127.0.0.1:11434/v1" },
    LocalRuntime { vendor: "lmstudio", label: "LM Studio", base_url: "http://127.0.0.1:1234/v1" },
    LocalRuntime { vendor: "llamacpp", label: "llama.cpp server", base_url: "http://127.0.0.1:8080/v1" },
    LocalRuntime { vendor: "vllm", label: "vLLM", base_url: "http://127.0.0.1:8000/v1" },
    LocalRuntime { vendor: "sglang", label: "SGLang", base_url: "http://127.0.0.1:30000/v1" },
    LocalRuntime { vendor: "localai", label: "LocalAI", base_url: "http://127.0.0.1:8181/v1" },
    LocalRuntime { vendor: "mlx", label: "MLX / mlx-lm", base_url: "http://127.0.0.1:10240/v1" },
    LocalRuntime { vendor: "jan", label: "Jan", base_url: "http://127.0.0.1:1337/v1" },
];

/// The local runtimes to probe, in display order.
pub fn local_runtimes() -> &'static [LocalRuntime] {
    LOCAL_RUNTIMES
}

/// Look one vendor up by its id.
pub fn find(id: &str) -> Option<&'static Vendor> {
    let id = id.trim().to_lowercase();
    VENDORS.iter().find(|v| v.id == id)
}

/// Human label for a vendor id (falls back to the id itself).
pub fn label(id: &str) -> &'static str {
    find(id).map(|v| v.label).unwrap_or("Custom")
}

/// Detect the vendor behind a base URL.
///
/// Longest-needle-first so a specific host (`ark.cn-beijing.volces.com`) beats
/// its generic parent (`volces.com`), and `:8000/v1` never swallows `:8080/v1`.
pub fn by_base_url(base_url: &str) -> Option<&'static Vendor> {
    let u = base_url.trim().to_lowercase();
    if u.is_empty() {
        return None;
    }
    let mut best: Option<(&'static Vendor, usize)> = None;
    for vendor in VENDORS {
        for needle in vendor.hosts {
            if needle.is_empty() || !u.contains(needle) {
                continue;
            }
            let len = needle.len();
            if best.map(|(_, l)| len > l).unwrap_or(true) {
                best = Some((vendor, len));
            }
        }
    }
    best.map(|(v, _)| v)
}

/// Detect the vendor behind a model id. Handles namespaced aggregator ids
/// (`anthropic/claude-sonnet-4`, `meta-llama/Llama-4-Scout`) and bare family
/// names (`deepseek-chat`, `glm-5`, `kimi-k3`).
pub fn by_model_id(model: &str) -> Option<&'static Vendor> {
    let m = model.trim().to_lowercase();
    if m.is_empty() {
        return None;
    }
    // Aliases are checked before the vendor ids so `qwen` also catches
    // `tongyi`, `kimi` catches `moonshot`, etc.
    const ALIASES: &[(&str, &str)] = &[
        ("tongyi", "qwen"),
        ("qwq", "qwen"),
        ("moonshot", "kimi"),
        ("chatglm", "glm"),
        ("zhipu", "glm"),
        ("claude", "anthropic"),
        ("gemini", "gemini"),
        ("gemma", "gemini"),
        ("grok", "xai"),
        ("seed", "doubao"),
        ("ark-", "doubao"),
        ("ernie", "ernie"),
        ("hunyuan", "hunyuan"),
        ("minimax", "minimax"),
        ("abab", "minimax"),
        ("step-", "stepfun"),
        ("spark", "spark"),
        ("baichuan", "baichuan"),
        ("yi-", "yi"),
        ("mimo", "mimo"),
        ("sensenova", "sensetime"),
        ("internlm", "internlm"),
        ("minicpm", "modelbest"),
        ("gpt-oss", "openai"),
        ("gpt-", "openai"),
        ("o1", "openai"),
        ("o3", "openai"),
        ("o4", "openai"),
        ("command", "cohere"),
        ("solar", "upstage"),
        ("jamba", "ai21"),
        ("palmyra", "writer"),
        ("granite", "ibm"),
        ("hyperclova", "naver"),
        ("gigachat", "gigachat"),
        ("yandexgpt", "yandex"),
        ("magistral", "mistral"),
        ("devstral", "mistral"),
        ("codestral", "mistral"),
        ("mistral", "mistral"),
        ("mixtral", "mistral"),
    ];
    for (needle, id) in ALIASES {
        if m.contains(needle) {
            return find(id);
        }
    }
    // A vendor id embedded in a namespaced id (`openai/gpt-5`, `deepseek/…`).
    for vendor in VENDORS {
        let dashed = vendor.id.replace('_', "-");
        for needle in [vendor.id, dashed.as_str()] {
            if !needle.is_empty() && m.contains(needle) {
                return Some(vendor);
            }
        }
    }
    None
}

/// The thinking dialect a BASE URL implies, if the vendor is in the registry.
pub fn wire_for_base_url(base_url: &str) -> Option<ThinkingWire> {
    by_base_url(base_url).map(|v| v.wire)
}

/// The flagship context window a base URL implies (used as the last-resort
/// auto-detection tier).
pub fn window_for_base_url(base_url: &str) -> Option<u64> {
    by_base_url(base_url).map(|v| v.window)
}

/// Every vendor id, in display order (the GUI dropdown reads this).
pub fn ids() -> Vec<&'static str> {
    VENDORS.iter().map(|v| v.id).collect()
}

/// Compact JSON for `GET /api/vendors` without user extensions.
pub fn catalog_json() -> serde_json::Value {
    catalog_json_with_presets(&[])
}

/// Built-ins first, then validated user presets. The response contains no
/// profile credentials; presets only describe endpoint behavior and UI defaults.
pub fn catalog_json_with_presets(presets: &[crate::vendor_presets::VendorPreset]) -> serde_json::Value {
    let mut entries: Vec<serde_json::Value> = VENDORS
        .iter()
        .map(|v| serde_json::json!({
            "id": v.id,
            "label": v.label,
            "kind": v.kind.as_str(),
            "wire": v.wire.as_name(),
            "context_window": v.window,
            "vision": v.vision,
            "hosts": v.hosts,
            "custom": false,
        }))
        .collect();
    entries.extend(presets.iter().map(|preset| serde_json::json!({
        "id": preset.id,
        "label": preset.label,
        "kind": preset.kind,
        "wire": preset.wire,
        "context_window": preset.context_window,
        "vision": preset.vision,
        "hosts": preset.hosts,
        "default_effort": preset.default_effort,
        "efforts": preset.effective_efforts(),
        "can_disable": crate::thinking::can_disable_thinking_with("preset-validation-model", "", &preset.wire),
        // v1.0.125 (P2-2): the relay-station fields must reach the UI, or the
        // form would silently reset them on the next edit.
        "wire_api": preset.wire_api,
        "path_prefix": preset.path_prefix,
        "self_managed": preset.self_managed,
        "custom": true,
    })));
    serde_json::json!({
        "count": entries.len(),
        "vendors": entries,
        "wire_options": crate::thinking::wire_names(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_non_empty() {
        let mut seen = std::collections::HashSet::new();
        for v in VENDORS {
            assert!(!v.id.is_empty(), "empty vendor id");
            assert!(seen.insert(v.id), "duplicate vendor id: {}", v.id);
            assert!(!v.label.is_empty(), "{} has no label", v.id);
            assert!(v.window >= 2_048, "{} window too small: {}", v.id, v.window);
        }
    }

    #[test]
    fn registry_is_far_broader_than_the_old_hardcoded_lists() {
        // v1.0.104: the old GUI array had 60-odd names and only ~18 of them
        // were genuinely adapted (dialect + window + vision). The registry is
        // the one place that now decides all three.
        assert!(VENDORS.len() >= 60, "registry shrank to {}", VENDORS.len());
        let local = VENDORS.iter().filter(|v| v.kind == VendorKind::Local).count();
        assert!(local >= 7, "only {local} local runtimes adapted");
        let cloud = VENDORS.iter().filter(|v| v.kind == VendorKind::Cloud).count();
        assert!(cloud >= 35, "only {cloud} first-party vendors adapted");
    }

    #[test]
    fn every_vendor_host_is_detected() {
        for v in VENDORS {
            for host in v.hosts {
                let url = if host.starts_with(':') {
                    format!("http://127.0.0.1{host}")
                } else if host.starts_with("ark") {
                    format!("https://{host}/v1")
                } else {
                    format!("https://{host}/v1")
                };
                assert_eq!(
                    by_base_url(&url).map(|d| d.id),
                    Some(v.id),
                    "host {host} did not resolve to {} (url {url})",
                    v.id
                );
            }
        }
    }

    #[test]
    fn longest_needle_wins() {
        // The generic parent must not swallow the specific child.
        assert_eq!(by_base_url("https://ark.cn-beijing.volces.com/api/v3").map(|v| v.id), Some("doubao"));
        assert_eq!(by_base_url("https://volces.com/v1").map(|v| v.id), Some("doubao"));
        // Port-based local detection must not confuse neighbours.
        assert_eq!(by_base_url("http://127.0.0.1:8080/v1").map(|v| v.id), Some("llamacpp"));
        assert_eq!(by_base_url("http://127.0.0.1:8000/v1").map(|v| v.id), Some("vllm"));
        assert_eq!(by_base_url("http://127.0.0.1:11434/v1").map(|v| v.id), Some("ollama"));
        assert_eq!(by_base_url("http://localhost:1234/v1").map(|v| v.id), Some("lmstudio"));
    }

    #[test]
    fn model_ids_resolve_through_namespaces_and_aliases() {
        assert_eq!(by_model_id("anthropic/claude-sonnet-4").map(|v| v.id), Some("anthropic"));
        // A model that has no first-party API is not a vendor: the namespace
        // must not invent one.
        assert!(by_model_id("meta-llama/Llama-4-Scout").is_none());
        assert_eq!(by_model_id("deepseek-chat").map(|v| v.id), Some("deepseek"));
        assert_eq!(by_model_id("glm-5").map(|v| v.id), Some("glm"));
        assert_eq!(by_model_id("kimi-k3").map(|v| v.id), Some("kimi"));
        assert_eq!(by_model_id("tongyi-qwen-max").map(|v| v.id), Some("qwen"));
        assert_eq!(by_model_id("openai/gpt-oss-120b").map(|v| v.id), Some("openai"));
        assert_eq!(by_model_id("qwen/qwen3-32b").map(|v| v.id), Some("qwen"));
    }

    #[test]
    fn every_registered_wire_is_a_real_dialect() {
        // A vendor whose dialect does not exist would silently fall back to
        // prompt injection; assert the wire round-trips through its own name.
        for v in VENDORS {
            let name = v.wire.as_name();
            assert!(
                crate::thinking::wire_from_name(name).is_some(),
                "vendor {} uses wire {name} which no profile override accepts",
                v.id
            );
        }
    }

    #[test]
    fn catalog_json_is_ui_ready() {
        let j = catalog_json();
        assert_eq!(j["count"], VENDORS.len());
        assert!(j["vendors"].as_array().unwrap().len() == VENDORS.len());
        let first = &j["vendors"][0];
        for key in ["id", "label", "kind", "wire", "context_window", "vision", "hosts"] {
            assert!(first.get(key).is_some(), "catalog entry missing {key}");
        }
    }

    #[test]
    fn every_vendor_resolves_to_a_filled_wire() {
        // v1.0.104 (audit C-07): a vendor without a behaviour row must still
        // answer with the generic one — never a panic, never an empty alias
        // list (an empty list would silently disable the stop-reason
        // normalisation for that vendor).
        for v in VENDORS {
            let w = wire_for(v.id);
            assert!(
                !w.stop_reason_aliases.is_empty(),
                "{} has no stop-reason alias",
                v.id
            );
            assert_eq!(w.tool_call_style, ToolCallStyle::OpenAiFunction);
        }
    }

    #[test]
    fn minimax_declares_its_own_error_codes_and_stop_reasons() {
        // v1.0.104 (audit M-1..M-5): MiniMax reports rate limiting as 1002
        // and refuses to ever succeed on 1004/1008.
        let w = wire_for("minimax");
        assert!(w.retryable_status_codes.contains(&1002));
        assert!(w.permanent_status_codes.contains(&1004));
        assert!(w.permanent_status_codes.contains(&1008));
        assert!(w.reasoning_in_content);
        assert!(w.echoes_reasoning);
        assert!(w.stop_reason_aliases.contains(&"max_tokens"));
    }

    #[test]
    fn deepseek_echoes_its_reasoning() {
        // v1.0.104 (audit M-1): a DeepSeek turn that asks for tools but does
        // not carry the reasoning back is rejected by the API.
        assert!(wire_for("deepseek").echoes_reasoning);
        assert!(!wire_for("deepseek").reasoning_in_content);
    }

    #[test]
    fn unknown_vendor_falls_back_to_the_generic_behaviour() {
        let w = wire_for("totally-unknown-vendor");
        assert_eq!(w.tool_call_style, ToolCallStyle::OpenAiFunction);
        assert!(!w.echoes_reasoning);
        assert!(!w.reasoning_in_content);
        assert!(w.retryable_status_codes.is_empty());
        assert!(w.permanent_status_codes.is_empty());
    }

    #[test]
    fn wire_resolution_prefers_the_model_id_over_the_host() {
        // A relay serving a MiniMax model speaks MiniMax's protocol even
        // though the host is an aggregator.
        let w = wire_for_model("MiniMax-M2", "https://openrouter.ai/api/v1");
        assert!(w.reasoning_in_content);
        // …and the host answers when the model id says nothing.
        let w = wire_for_model("some-unreleased-model", "https://api.minimaxi.com/v1");
        assert!(w.reasoning_in_content);
        // An unknown pair is generic.
        let w = wire_for_model("totally-unknown", "https://unknown.example/v1");
        assert!(!w.echoes_reasoning);
        assert!(!w.reasoning_in_content);
    }

    #[test]
    fn local_runtimes_cover_the_eight_presets_and_resolve_to_themselves() {
        // v3.1.1 (G04): every wizard local card comes from this registry.
        assert_eq!(local_runtimes().len(), 8, "expected the eight advertised local presets");
        let mut ids: Vec<&str> = local_runtimes().iter().map(|r| r.vendor).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 8, "runtime vendor ids must be unique");
        for rt in local_runtimes() {
            let v = find(rt.vendor).unwrap_or_else(|| panic!("{} is not a vendor", rt.vendor));
            assert_eq!(v.kind, VendorKind::Local, "{} must be a local vendor", rt.vendor);
            assert!(!rt.label.is_empty(), "{} has no label", rt.vendor);
            assert!(
                rt.base_url.starts_with("http://127.0.0.1:"),
                "{} must probe loopback: {}",
                rt.vendor,
                rt.base_url
            );
            assert_eq!(
                by_base_url(rt.base_url).map(|d| d.id),
                Some(rt.vendor),
                "{} does not resolve back to its vendor",
                rt.base_url
            );
        }
    }

    #[test]
    fn status_advice_is_attached_to_its_vendor() {
        assert_eq!(
            status_advice_for("minimax", 1002),
            Some("MiniMax reports rate limiting. Wait a moment and retry.")
        );
        assert_eq!(status_advice_for("minimax", 9999), None);
        assert_eq!(status_advice_for("openai", 1002), None);
    }
}
