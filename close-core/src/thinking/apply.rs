use super::*;

/// The intensity tiers the vendor actually accepts, as labels
/// ("low"|"medium"|"high"|"max"). An EMPTY list means the model has thinking
/// but no adjustable intensity — the UI shows only an on/off toggle.
pub fn supported_efforts(model: &str, base_url: &str) -> Vec<String> {
    supported_efforts_with(model, base_url, "")
}

/// Tier list honouring a dialect override.
///
/// v1.0.96: a measured probe result wins over the static table. That is what
/// lets a vendor ship a new model — or change which effort values it accepts —
/// without a new build of Close Agent: the probe records what the endpoint
/// actually took, and the dropdown shows exactly that.
pub fn supported_efforts_with(model: &str, base_url: &str, over: &str) -> Vec<String> {
    let auto = over.trim().is_empty() || over.trim().eq_ignore_ascii_case("auto");
    // v1.0.102: on a first-party host the static (version-refined) capability
    // is authoritative — a lenient host's probe "acceptance" of every effort
    // word must not inflate the picker with tiers the vendor rejects.
    if auto && host_wire(base_url).is_none() {
        let measured = crate::probe::efforts_for(base_url, model);
        if !measured.is_empty() {
            // Keep only names we can actually serialise.
            let filtered: Vec<String> = measured
                .into_iter()
                .filter(|e| {
                    matches!(
                        e.as_str(),
                        "low" | "medium" | "high" | "max" | "xhigh" | "minimal" | "none"
                    )
                })
                .collect();
            if !filtered.is_empty() {
                return filtered;
            }
        }
    }
    capability_for_with(model, base_url, over)
        .efforts
        .iter()
        .map(|e| e.as_str().to_string())
        .collect()
}

/// Whether the model can be explicitly switched OFF on the wire.
pub fn can_disable_thinking(model: &str, base_url: &str) -> bool {
    capability_for(model, base_url).can_disable
}

/// Whether the model can be explicitly switched OFF, honouring an override.
pub fn can_disable_thinking_with(model: &str, base_url: &str, over: &str) -> bool {
    capability_for_with(model, base_url, over).can_disable
}

/// Reconcile a thinking budget with the requested output cap.
///
/// Returns `(budget, max_tokens)`. Both failure modes are handled by the same
/// rule — always leave at least `BUDGET_HEADROOM` tokens for the visible
/// answer:
///
/// * cap too small → raise it to `budget + headroom` (bounded by
///   `MAX_AUTO_OUTPUT`), because a request guaranteed to 400 is worse than a
///   larger cap;
/// * cap already at the ceiling → shrink the budget to fit, since the cap is
///   what the model actually supports.
///
/// `max_tokens == None` means "provider default"; a thinking request has to
/// materialise a value anyway, because the budget needs a number to fit under.
pub fn fit_thinking_budget(budget: u32, max_tokens: Option<u32>) -> (u32, Option<u32>) {
    let mut cap = max_tokens
        .unwrap_or(4096)
        .max(budget.saturating_add(BUDGET_HEADROOM))
        .min(MAX_AUTO_OUTPUT);

    let mut b = budget;
    if b.saturating_add(BUDGET_HEADROOM) > cap {
        // The cap is pinned at MAX_AUTO_OUTPUT and the budget does not fit.
        b = cap.saturating_sub(BUDGET_HEADROOM);
    }
    if b < MIN_THINKING_BUDGET {
        b = MIN_THINKING_BUDGET;
        cap = cap
            .max(b.saturating_add(BUDGET_HEADROOM))
            .min(MAX_AUTO_OUTPUT);
    }
    (b, Some(cap))
}

/// Apply `fit_thinking_budget` to every budget-carrying field of a plan and
/// return the output cap the caller must send. No-op when the plan carries no
/// token budget (DeepSeek/Grok/OpenAI use dimensionless effort words).
pub fn clamp_budgets(wt: &mut WireThinking, max_tokens: Option<u32>) -> Option<u32> {
    let mut cap = max_tokens;

    // Anthropic: `thinking.budget_tokens`
    if let Some(obj) = wt.thinking.as_mut().and_then(|v| v.as_object_mut()) {
        if let Some(b) = obj.get("budget_tokens").and_then(|v| v.as_u64()) {
            let (nb, ncap) = fit_thinking_budget(b as u32, cap);
            obj.insert("budget_tokens".into(), json!(nb));
            cap = ncap;
        }
    }

    // DashScope / Gemini flat field. v1.0.102: a budget of 0 is the explicit
    // OFF sentinel (Qwen4 hybrids) — clamping it up to 1024 would re-enable
    // the very thinking the user switched off.
    if let Some(b) = wt.thinking_budget {
        if b > 0 {
            let (nb, ncap) = fit_thinking_budget(b, cap);
            wt.thinking_budget = Some(nb);
            cap = ncap;
        }
    }

    // Gemini nested config. Same OFF-sentinel rule as the flat field.
    if let Some(obj) = wt.thinking_config.as_mut().and_then(|v| v.as_object_mut()) {
        if let Some(b) = obj.get("thinking_budget").and_then(|v| v.as_u64()) {
            if b > 0 {
                let (nb, ncap) = fit_thinking_budget(b as u32, cap);
                obj.insert("thinking_budget".into(), json!(nb));
                cap = ncap;
            }
        }
    }

    cap
}

/// Resolve user intent x capability -> Directive.
///
/// THE CONTRACT: when the user explicitly chose an intensity it is kept
/// verbatim in the Directive (source of truth for the UI echo), and clamped
/// per vendor only at the wire layer inside `apply()`. When the user did not
/// choose, Medium is the default. `enabled=false` always produces the
/// provider's explicit OFF form when one exists.
pub fn resolve(
    model: &str,
    base_url: &str,
    enabled: bool,
    user_effort: Option<ReasoningEffort>,
) -> Directive {
    resolve_with(model, base_url, "", enabled, user_effort)
}

/// [`resolve`] with a dialect override.
pub fn resolve_with(
    model: &str,
    base_url: &str,
    over: &str,
    enabled: bool,
    user_effort: Option<ReasoningEffort>,
) -> Directive {
    let cap = capability_for_with(model, base_url, over);
    let effort = if enabled {
        let e = user_effort.or(Some(ReasoningEffort::Medium));
        if cap.efforts.is_empty() {
            None
        } else {
            e
        }
    } else {
        None
    };
    Directive {
        enabled,
        effort,
        wire: cap.wire,
        can_disable: cap.can_disable,
    }
}

impl WireThinking {
    /// True when this plan actually puts a thinking directive on the wire.
    /// Used by the "endpoint rejected our thinking params" recovery path.
    pub fn has_wire_params(&self) -> bool {
        self.enable_thinking.is_some()
            || self.thinking.is_some()
            || self.reasoning_effort.is_some()
            || self.reasoning_split.is_some()
            || self.reasoning.is_some()
            || self.thinking_budget.is_some()
            || self.thinking_config.is_some()
    }
}

/// Apply a Directive to the wire fields (step 3).
pub fn apply(d: &Directive) -> WireThinking {
    let mut out = WireThinking::default();
    match (d.wire, d.enabled) {
        (ThinkingWire::ThinkingTypeEffort, true) => {
            out.thinking = Some(json!({ "type": "enabled" }));
            if let Some(e) = d.effort {
                // Generic: map the requested effort onto the dialect's own
                // declared ladder (here [High, Max]) instead of a vendor fn.
                if let Some(w) = e.wire_for_tiers(registry(d.wire).efforts) {
                    out.reasoning_effort = Some(w.to_string());
                }
            }
        }
        (ThinkingWire::ThinkingTypeEffort, false) => {
            out.thinking = Some(json!({ "type": "disabled" }));
        }

        (ThinkingWire::QwenDashscope, enabled) => {
            out.enable_thinking = Some(enabled);
            if enabled {
                if let Some(e) = d.effort {
                    out.thinking_budget = Some(qwen_budget(e));
                }
            }
        }

        // v1.0.102: Qwen4+ hybrids. OFF must carry BOTH spellings — the
        // enable_thinking flag alone is ignored by the new thinking loop.
        (ThinkingWire::QwenHybrid, true) => {
            out.enable_thinking = Some(true);
            let e = d.effort.unwrap_or(ReasoningEffort::Medium);
            out.thinking_budget = Some(match e {
                ReasoningEffort::Low => 1024,
                ReasoningEffort::Medium => 4096,
                ReasoningEffort::High => 8192,
                ReasoningEffort::Max => 16_384,
            });
        }
        (ThinkingWire::QwenHybrid, false) => {
            out.enable_thinking = Some(false);
            out.thinking_budget = Some(0);
        }

        // v1.0.102: Ark Doubao/Seed — thinking.type is the only spelling the
        // endpoint honours; enable_thinking is silently dropped there.
        (ThinkingWire::Doubao, true) => {
            out.thinking = Some(json!({ "type": "enabled" }));
        }
        (ThinkingWire::Doubao, false) => {
            out.thinking = Some(json!({ "type": "disabled" }));
        }

        (ThinkingWire::Ollama, enabled) => {
            out.thinking = Some(json!(enabled));
        }

        (ThinkingWire::MiniMax, true) => {
            out.reasoning_split = Some(true);
        }
        (ThinkingWire::MiniMax, false) => {
            // MiniMax cannot hard-disable; send nothing and accept the default.
        }

        (ThinkingWire::Glm, true) | (ThinkingWire::Moonshot, true) => {
            out.thinking = Some(json!({ "type": "enabled" }));
        }
        (ThinkingWire::Glm, false) | (ThinkingWire::Moonshot, false) => {
            out.thinking = Some(json!({ "type": "disabled" }));
        }

        // v1.0.103: Kimi K3+ / GLM 5+ — thinking.type plus a real effort word.
        (ThinkingWire::MoonshotEffort, true) => {
            out.thinking = Some(json!({ "type": "enabled" }));
            let e = d.effort.unwrap_or(ReasoningEffort::Medium);
            out.reasoning_effort = Some(openai_effort_wire(e).to_string());
        }
        (ThinkingWire::MoonshotEffort, false) => {
            out.thinking = Some(json!({ "type": "disabled" }));
        }
        // v1.1.6 (measured): GLM 5.3 has NO off form — `type: disabled` is a
        // guaranteed 400 code 1210. Send the effort word only, and clamp any
        // Medium down to Low because "medium" is equally rejected.
        (ThinkingWire::GlmEffort, true) => {
            let e = match d.effort.unwrap_or(ReasoningEffort::Medium) {
                ReasoningEffort::Low => "low",
                ReasoningEffort::Medium => "low",
                ReasoningEffort::High => "high",
                ReasoningEffort::Max => "max",
            };
            out.reasoning_effort = Some(e.to_string());
        }
        (ThinkingWire::GlmEffort, false) => {}

        // v1.0.104: gpt-oss — `reasoning_effort` only, and no OFF form exists
        // (a disabled directive therefore sends nothing instead of an invalid
        // value, which would be a 400 on vLLM).
        (ThinkingWire::GptOss, true) => {
            let e = d.effort.unwrap_or(ReasoningEffort::Medium);
            out.reasoning_effort = Some(openai_effort_wire(e).to_string());
        }
        (ThinkingWire::GptOss, false) => {}

        (ThinkingWire::Anthropic, true) => {
            let budget = d.effort.map(anthropic_budget).unwrap_or(4096);
            out.thinking = Some(json!({ "type": "enabled", "budget_tokens": budget }));
        }
        (ThinkingWire::Anthropic, false) => {
            out.thinking = Some(json!({ "type": "disabled" }));
        }

        (ThinkingWire::Gemini, true) => {
            let budget = d.effort.map(gemini_budget).unwrap_or(8192);
            out.thinking_budget = Some(budget);
            out.thinking_config =
                Some(json!({ "thinking_budget": budget, "include_thoughts": true }));
        }
        (ThinkingWire::Gemini, false) => {
            out.thinking_budget = Some(0);
            out.thinking_config = Some(json!({ "thinking_budget": 0 }));
        }

        (ThinkingWire::Xai, true) => {
            // grok accepts low|high only.
            let v = match d.effort {
                Some(ReasoningEffort::Low) => "low",
                _ => "high",
            };
            out.reasoning_effort = Some(v.to_string());
        }
        (ThinkingWire::Xai, false) => {}

        (ThinkingWire::OpenAIReasoning, true) => {
            // Always-thinking family: there is no OFF form, so a disabled
            // directive simply sends nothing.
            if let Some(e) = d.effort {
                out.reasoning_effort = Some(openai_effort_wire(e).to_string());
            }
        }
        (ThinkingWire::OpenAIReasoning, false) => {}

        (ThinkingWire::OpenRouter, enabled) => {
            // OpenRouter's `reasoning` object is the one portable spelling:
            // `{"effort": "..."}` to ask for a tier, `{"enabled": false}` to
            // turn it off. Both are accepted by every upstream it fronts.
            if enabled {
                let e = d.effort.unwrap_or(ReasoningEffort::Medium);
                out.reasoning = Some(json!({ "effort": e.as_str() }));
            } else {
                out.reasoning = Some(json!({ "enabled": false }));
            }
        }

        (ThinkingWire::EnableThinking, enabled) => {
            out.enable_thinking = Some(enabled);
        }

        (ThinkingWire::PromptInject, true) => {
            out.prompt_inject = true;
        }
        (ThinkingWire::PromptInject, false) => {}

        // v1.0.101: always-on thinkers accept no field at all. Sending an
        // effort word here is a guaranteed 400, so both states send nothing.
        (ThinkingWire::AlwaysOn, _) => {}

        // v1.0.101: Gemini 3 `thinking_level`. "low"|"high" only; there is no
        // OFF form, so a disabled directive sends nothing (the model keeps
        // its default level rather than receiving an invalid budget of 0).
        (ThinkingWire::GeminiLevel, true) => {
            let level = match d.effort {
                Some(ReasoningEffort::Low) => "low",
                _ => "high",
            };
            out.reasoning_effort = Some(level.to_string());
            out.thinking_config =
                Some(json!({ "thinking_level": level, "include_thoughts": true }));
        }
        (ThinkingWire::GeminiLevel, false) => {}

        // v4.4.0: codex-max adds the xhigh tier on top of low|medium|high.
        // Always reasoning, so a disabled directive sends nothing.
        (ThinkingWire::OpenAIXHigh, true) => {
            if let Some(e) = d.effort {
                let v = match e {
                    ReasoningEffort::Low => "low",
                    ReasoningEffort::Medium => "medium",
                    ReasoningEffort::High => "high",
                    ReasoningEffort::Max => "xhigh",
                };
                out.reasoning_effort = Some(v.to_string());
            }
        }
        (ThinkingWire::OpenAIXHigh, false) => {}

        // v1.0.101: gpt-5.1+ — tiers as usual, plus a real "none" OFF form.
        (ThinkingWire::OpenAIFlexible, true) => {
            if let Some(e) = d.effort {
                out.reasoning_effort = Some(openai_effort_wire(e).to_string());
            }
        }
        (ThinkingWire::OpenAIFlexible, false) => {
            out.reasoning_effort = Some("none".to_string());
        }
    }
    out
}

/// True when a 400 body means the endpoint rejected our thinking parameters.
///
/// Relays that do not forward unknown fields answer exactly like this, and the
/// whole request fails even though the conversation itself was fine. Detecting
/// it lets the provider retry once WITHOUT thinking params instead of showing
/// the user a dead end.
///
/// v1.1.6: the old matcher was English-only keyword lists. A REAL case shipped
/// to a user: bigmodel answers `thinking: {"type":"disabled"}` on glm-5.3 with
/// HTTP 400 body `{"error":{"code":"1210","message":"<Chinese text: the model
/// always thinks and cannot disable thinking; use low, high or max>"}}` - no
/// English word anywhere, no retry, error surfaced. Detection now works in two
/// layers:
///
/// 1. PROTOCOL layer (authoritative, language-independent): a JSON body whose
///    `error.code` is a known thinking-rejection code, or whose structured
///    fields name a thinking parameter (field-name based, not prose based).
/// 2. TEXT fallback (best effort, zh + en): the old English keywords plus the
///    Chinese phrasings observed in the wild.
///
/// Coverage: 400/422/other 4xx and 200-with-error-body all flow through here
/// in the provider (see openai_provider.rs v1.1.6), so the same detector serves
/// every transport shape.
pub fn is_thinking_rejected(body: &str) -> bool {
    // ---- Layer 1: protocol-level detection (JSON structure, any language) ----
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        // OpenAI-style {"error": {"code": ..., "message": ...}}
        let err = v.get("error").cloned().unwrap_or(v.clone());
        if let Some(code) = err.get("code").and_then(|c| c.as_str()) {
            // bigmodel/zhipu: 1210 = "this model always thinks / thinking
            // control not supported" (observed on glm-5.3, 2026-12).
            // DeepSeek-style 4xx reuse 40001 for invalid params; keeping the
            // list tight avoids swallowing unrelated 400s.
            if code == "1210" {
                return true;
            }
        }
        // Structured field names on the wire: some relays echo the offending
        // parameter as a JSON path instead of prose.
        let body_lower = body.to_lowercase();
        let mentions_param = [
            "thinking",
            "reasoning_effort",
            "reasoning",
            "thinking_budget",
            "thinking_config",
            "enable_thinking",
            "budget_tokens",
            "reasoning_split",
        ]
        .iter()
        .any(|k| body_lower.contains(k));
        if !mentions_param {
            return false;
        }
        // Any language: a rejection needs an error-ish marker in the structure
        // OR in the text layer below. Structured markers first.
        let has_error_shape = v.get("error").is_some()
            || v.get("detail").is_some()
            || v.get("message").is_some()
            || v.get("msg").is_some();
        if has_error_shape {
            // zh: the exact bigmodel phrasing plus generic forms.
            let zh = [
                "\u{4e0d}\u{652f}\u{6301}\u{5173}\u{95ed}\u{601d}\u{8003}",
                "\u{4e0d}\u{652f}\u{6301}\u{601d}\u{8003}",
                "\u{601d}\u{8003}\u{53c2}\u{6570}",
                "\u{59cb}\u{7ec8}\u{601d}\u{8003}",
                "\u{65e0}\u{6cd5}\u{5173}\u{95ed}",
                "\u{4e0d}\u{652f}\u{6301}\u{8be5}\u{53c2}\u{6570}",
                "\u{672a}\u{77e5}\u{5b57}\u{6bb5}",
                "\u{4e0d}\u{652f}\u{6301}\u{7684}\u{53c2}\u{6570}",
                "\u{65e0}\u{6548}\u{53c2}\u{6570}",
                "\u{53c2}\u{6570}\u{9519}\u{8bef}",
                "\u{8bf7}\u{4f7f}\u{7528} low\u{3001}high \u{6216} max",
            ];
            let en = [
                "unknown field",
                "unrecognized",
                "unrecognised",
                "invalid parameter",
                "unsupported parameter",
                "not supported",
                "extra fields not permitted",
                "unexpected keyword",
                "invalid_request_error",
                "does not support",
                "must be one of",
                "is not a valid",
            ];
            return zh.iter().any(|k| body.contains(k))
                || en.iter().any(|k| body_lower.contains(k));
        }
        return false;
    }

    // ---- Layer 2: plain-text bodies (non-JSON) ----
    let b = body.to_lowercase();
    // v1.1.6: a zh-only body (a Chinese message such as "cannot disable
    // thinking") mentions no English field name, so the zh rejection phrases
    // are checked FIRST, before the mentions gate. An English body still needs
    // the mentions gate to avoid swallowing unrelated 400s.
    let zh_reject = [
        "\u{4e0d}\u{652f}\u{6301}\u{5173}\u{95ed}\u{601d}\u{8003}",
        "\u{4e0d}\u{652f}\u{6301}\u{601d}\u{8003}",
        "\u{601d}\u{8003}\u{53c2}\u{6570}",
        "\u{59cb}\u{7ec8}\u{601d}\u{8003}",
        "\u{601d}\u{8003}\u{5f00}\u{5173}",
    ];
    if zh_reject.iter().any(|k| body.contains(k)) {
        return true;
    }
    let mentions = [
        "thinking",
        "reasoning_effort",
        "reasoning",
        "thinking_budget",
        "thinking_config",
        "enable_thinking",
        "budget_tokens",
        "reasoning_split",
    ]
    .iter()
    .any(|k| b.contains(k));
    if !mentions {
        return false;
    }
    let zh = ["\u{672a}\u{77e5}\u{5b57}\u{6bb5}", "\u{4e0d}\u{652f}\u{6301}\u{7684}\u{53c2}\u{6570}", "\u{65e0}\u{6548}\u{53c2}\u{6570}", "\u{53c2}\u{6570}\u{9519}\u{8bef}"];
    if zh.iter().any(|k| body.contains(k)) {
        return true;
    }
    [
        "unknown field",
        "unrecognized",
        "unrecognised",
        "invalid parameter",
        "unsupported parameter",
        "not supported",
        "extra fields not permitted",
        "unexpected keyword",
        "invalid_request_error",
        "does not support",
    ]
    .iter()
    .any(|k| b.contains(k))
}
