use super::*;

#[test]
fn v101_gemini3_speaks_thinking_level_not_budget() {
    for (model, url) in [
        (
            "gemini-3-pro-preview",
            "https://generativelanguage.googleapis.com/v1beta",
        ),
        ("google/gemini-3-flash", "https://api.siliconflow.cn/v1"),
        ("gemini-4-pro", "https://llm.internal.example.com/v1"),
    ] {
        let d = resolve_with(model, url, "", true, Some(ReasoningEffort::High));
        assert_eq!(d.wire, ThinkingWire::GeminiLevel, "{model}");
        let w = apply(&d);
        assert_eq!(w.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            w.thinking_config.as_ref().unwrap()["thinking_level"],
            json!("high")
        );
        assert!(w.thinking_budget.is_none(), "a budget is a 400 on gemini-3");
        assert!(w.thinking_config.unwrap().get("thinking_budget").is_none());
    }
    // Low maps to low; the family cannot be silenced.
    let d = resolve_with(
        "gemini-3-pro",
        "https://generativelanguage.googleapis.com/v1",
        "",
        true,
        Some(ReasoningEffort::Low),
    );
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("low"));
    assert!(!can_disable_thinking(
        "gemini-3-pro",
        "https://generativelanguage.googleapis.com/v1"
    ));
}

#[test]
fn v101_gemini_25_pro_cannot_be_silenced() {
    let cap = capability_for(
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta",
    );
    assert_eq!(cap.wire, ThinkingWire::Gemini);
    assert!(!cap.can_disable, "budget 0 is a 400 on 2.5 pro");
    // Flash keeps its real OFF switch.
    assert!(can_disable_thinking(
        "gemini-2.5-flash",
        "https://generativelanguage.googleapis.com/v1beta"
    ));
}

#[test]
fn v101_gpt51_has_a_real_none_off_form() {
    for url in ["https://api.openai.com/v1", "https://api.aihubmix.com/v1"] {
        let d = resolve_with("gpt-5.1", url, "", false, None);
        assert_eq!(d.wire, ThinkingWire::OpenAIFlexible, "{url}");
        assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("none"));
        let on = resolve_with("gpt-5.2", url, "", true, Some(ReasoningEffort::Max));
        assert_eq!(apply(&on).reasoning_effort.as_deref(), Some("high"));
    }
    // gpt-5.0 keeps the old always-on behaviour (no OFF form).
    let d = resolve_with("gpt-5", "https://api.openai.com/v1", "", false, None);
    assert_eq!(d.wire, ThinkingWire::OpenAIReasoning);
    assert!(apply(&d).reasoning_effort.is_none());
}

#[test]
fn v101_grok4_and_magistral_send_nothing() {
    for (model, url) in [
        ("grok-4", "https://api.x.ai/v1"),
        ("grok-4.1-fast", "https://api.x.ai/v1"),
        ("grok-5", "https://api.x.ai/v1"),
        ("magistral-medium-2509", "https://api.mistral.ai/v1"),
    ] {
        let d = resolve_with(model, url, "", true, Some(ReasoningEffort::High));
        assert_eq!(d.wire, ThinkingWire::AlwaysOn, "{model}");
        let w = apply(&d);
        assert!(
            !w.has_wire_params(),
            "{model} must not receive any effort field"
        );
        assert!(d.can_disable == false);
    }
    // grok-3-mini keeps its low|high ladder.
    let d = resolve_with(
        "grok-3-mini",
        "https://api.x.ai/v1",
        "",
        true,
        Some(ReasoningEffort::Low),
    );
    assert_eq!(d.wire, ThinkingWire::Xai);
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("low"));
}

#[test]
fn v101_new_wire_names_round_trip() {
    for (name, wire) in [
        ("always-on", ThinkingWire::AlwaysOn),
        ("gemini-level", ThinkingWire::GeminiLevel),
        ("openai-flex", ThinkingWire::OpenAIFlexible),
    ] {
        assert_eq!(wire_from_name(name), Some(wire));
        assert_eq!(wire.as_name(), name);
        assert!(
            wire_names().contains(&name),
            "{name} must be offered in the UI"
        );
    }
}

#[test]
fn registry_resolution_per_vendor() {
    let c = capability_for("deepseek-chat", "https://api.deepseek.com/v1");
    assert_eq!(c.wire, ThinkingWire::ThinkingTypeEffort);
    assert!(c.can_disable);
    assert_eq!(c.efforts, HIGH_MAX, "DeepSeek exposes high and max only");

    let c = capability_for("qwen3:8b", "http://127.0.0.1:11434/v1");
    assert_eq!(c.wire, ThinkingWire::Ollama);

    let c = capability_for(
        "qwen-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
    );
    assert_eq!(c.wire, ThinkingWire::QwenDashscope);

    let c = capability_for("MiniMax-M3", "https://api.minimaxi.com/v1");
    assert_eq!(c.wire, ThinkingWire::MiniMax);

    let c = capability_for("o4-mini", "https://api.openai.com/v1");
    assert_eq!(c.wire, ThinkingWire::OpenAIReasoning);
    assert!(c.thinks_by_default);
    assert_eq!(c.efforts, LOW_MED_HIGH);
}

#[test]
fn first_party_hosts_are_recognised() {
    for (model, url, want) in [
        (
            "claude-3-7-sonnet",
            "https://api.anthropic.com/v1",
            ThinkingWire::Anthropic,
        ),
        (
            "gemini-2.5-pro",
            "https://generativelanguage.googleapis.com/v1beta",
            ThinkingWire::Gemini,
        ),
        ("grok-3-mini", "https://api.x.ai/v1", ThinkingWire::Xai),
        (
            "glm-4.6",
            "https://open.bigmodel.cn/api/paas/v4",
            ThinkingWire::Glm,
        ),
        (
            "kimi-k2-thinking",
            "https://api.moonshot.cn/v1",
            ThinkingWire::Moonshot,
        ),
        (
            "anything",
            "https://openrouter.ai/api/v1",
            ThinkingWire::OpenRouter,
        ),
    ] {
        assert_eq!(capability_for(model, url).wire, want, "{model} @ {url}");
    }
}

#[test]
fn relays_infer_dialect_from_model_id() {
    // One-api / siliconflow style: generic URL, namespaced model id.
    let c = capability_for("anthropic/claude-sonnet-4", "https://api.siliconflow.cn/v1");
    assert_eq!(c.wire, ThinkingWire::Anthropic);
    assert_eq!(c.efforts, ALL_TIERS, "Claude tiers are budget buckets");

    let c = capability_for("google/gemini-2.5-flash", "https://api.aihubmix.com/v1");
    assert_eq!(c.wire, ThinkingWire::Gemini);

    let c = capability_for("deepseek-ai/DeepSeek-V4", "https://api.together.xyz/v1");
    assert_eq!(c.wire, ThinkingWire::ThinkingTypeEffort);

    let c = capability_for("qwen3-235b", "https://one-api.example.com/v1");
    assert_eq!(c.wire, ThinkingWire::QwenDashscope);

    // v1.0.101: grok-4 dropped reasoning_effort entirely — the honest
    // dialect is AlwaysOn (send nothing), not the grok-3-mini ladder.
    let c = capability_for("x-ai/grok-4", "https://api.groq.com/openai/v1");
    assert_eq!(c.wire, ThinkingWire::AlwaysOn);
    assert!(c.efforts.is_empty());
    let c = capability_for("x-ai/grok-3-mini", "https://api.groq.com/openai/v1");
    assert_eq!(c.wire, ThinkingWire::Xai);
    assert_eq!(c.efforts, LOW_HIGH);
}

#[test]
fn openrouter_uses_its_unified_field() {
    let d = resolve(
        "some-vendor/unknown-model",
        "https://openrouter.ai/api/v1",
        true,
        Some(ReasoningEffort::High),
    );
    assert_eq!(d.wire, ThinkingWire::OpenRouter);
    let w = apply(&d);
    assert_eq!(w.reasoning, Some(json!({ "effort": "high" })));
    // Must not smuggle vendor-specific fields to a router.
    assert!(w.thinking.is_none());
    assert!(w.reasoning_effort.is_none());

    let d = resolve("x/y", "https://openrouter.ai/api/v1", false, None);
    assert_eq!(apply(&d).reasoning, Some(json!({ "enabled": false })));
}

#[test]
fn anthropic_tiers_map_to_budgets() {
    let d = resolve(
        "claude-3-7-sonnet",
        "https://api.anthropic.com/v1",
        true,
        Some(ReasoningEffort::Max),
    );
    let w = apply(&d);
    assert_eq!(
        w.thinking,
        Some(json!({ "type": "enabled", "budget_tokens": 31_984 }))
    );

    let d = resolve(
        "claude-3-7-sonnet",
        "https://api.anthropic.com/v1",
        true,
        Some(ReasoningEffort::Low),
    );
    assert_eq!(
        apply(&d).thinking,
        Some(json!({ "type": "enabled", "budget_tokens": 1024 }))
    );

    let d = resolve(
        "claude-3-7-sonnet",
        "https://api.anthropic.com/v1",
        false,
        None,
    );
    assert_eq!(apply(&d).thinking, Some(json!({ "type": "disabled" })));
}

#[test]
fn gemini_tiers_map_to_thinking_budget() {
    let d = resolve(
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta",
        true,
        Some(ReasoningEffort::High),
    );
    let w = apply(&d);
    assert_eq!(w.thinking_budget, Some(24_576));
    assert_eq!(
        w.thinking_config,
        Some(json!({ "thinking_budget": 24_576, "include_thoughts": true }))
    );

    let d = resolve(
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta",
        false,
        None,
    );
    assert_eq!(apply(&d).thinking_budget, Some(0));
}

#[test]
fn xai_clamps_max_down_to_high() {
    let d = resolve(
        "grok-3-mini",
        "https://api.x.ai/v1",
        true,
        Some(ReasoningEffort::Max),
    );
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("high"));
    let d = resolve(
        "grok-3-mini",
        "https://api.x.ai/v1",
        true,
        Some(ReasoningEffort::Low),
    );
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("low"));
}

#[test]
fn dialect_override_beats_detection() {
    // A relay serving Claude, but the user knows the proxy strips
    // `budget_tokens`; forcing "openai" must change the emitted field.
    let auto = capability_for_with(
        "anthropic/claude-sonnet-4",
        "https://relay.example.com/v1",
        "",
    );
    assert_eq!(auto.wire, ThinkingWire::Anthropic);

    let forced = capability_for_with(
        "anthropic/claude-sonnet-4",
        "https://relay.example.com/v1",
        "openai",
    );
    assert_eq!(forced.wire, ThinkingWire::OpenAIReasoning);
    assert_eq!(forced.efforts, LOW_MED_HIGH);

    let off = capability_for_with("claude-3-7-sonnet", "https://api.anthropic.com/v1", "none");
    assert_eq!(off.wire, ThinkingWire::PromptInject);
}

#[test]
fn unknown_model_never_fails_and_still_offers_a_dialect() {
    // v1.0.85 — the old contract was "unknown model => prompt injection
    // only", which made a brand-new vendor release invisible in the UI
    // (no intensity picker at all). The new contract is "never fail, and
    // speak the widest dialect". A wrong guess is not a dead end: the
    // provider marks the endpoint on a 400 and stops sending thinking
    // params to it (covered by openai_provider::tests).
    let c = capability_for("totally-unknown-model", "https://example.com/v1");
    assert_ne!(c.wire, ThinkingWire::PromptInject);
    assert!(!c.efforts.is_empty());

    let d = resolve(
        "totally-unknown-model",
        "https://example.com/v1",
        true,
        Some(ReasoningEffort::High),
    );
    assert!(d.enabled);
    let w = apply(&d);
    assert!(!w.prompt_inject);
    assert!(w.has_wire_params(), "it should carry a real request field");
    assert_eq!(w.reasoning_effort.as_deref(), Some("high"));

    // Disabling must never emit a thinking field for a family with no OFF form.
    let off = resolve(
        "totally-unknown-model",
        "https://example.com/v1",
        false,
        Some(ReasoningEffort::High),
    );
    let w2 = apply(&off);
    assert!(w2.reasoning_effort.is_none());
}

#[test]
fn user_effort_is_honored_then_clamped() {
    let d = resolve(
        "deepseek-chat",
        "https://api.deepseek.com/v1",
        true,
        Some(ReasoningEffort::Low),
    );
    assert_eq!(d.effort, Some(ReasoningEffort::Low)); // directive keeps intent
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("high")); // wire clamps

    let d = resolve(
        "deepseek-chat",
        "https://api.deepseek.com/v1",
        true,
        Some(ReasoningEffort::Max),
    );
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("max"));
}

#[test]
fn off_produces_explicit_disable_where_supported() {
    let d = resolve("deepseek-chat", "https://api.deepseek.com/v1", false, None);
    assert_eq!(apply(&d).thinking, Some(json!({ "type": "disabled" })));

    let d = resolve("qwen3:8b", "http://127.0.0.1:11434/v1", false, None);
    assert_eq!(apply(&d).thinking, Some(json!(false)));

    // always-thinking family has no OFF form: nothing is sent.
    let d = resolve("o3", "https://api.openai.com/v1", false, None);
    assert!(!apply(&d).has_wire_params());
}

#[test]
fn default_effort_is_medium_when_unset() {
    let d = resolve("deepseek-chat", "https://api.deepseek.com/v1", true, None);
    assert_eq!(d.effort, Some(ReasoningEffort::Medium));
    assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("high"));
}

#[test]
fn wire_name_round_trips() {
    for w in [
        ThinkingWire::ThinkingTypeEffort,
        ThinkingWire::QwenDashscope,
        ThinkingWire::Ollama,
        ThinkingWire::MiniMax,
        ThinkingWire::Glm,
        ThinkingWire::Moonshot,
        ThinkingWire::OpenAIReasoning,
        ThinkingWire::Anthropic,
        ThinkingWire::Gemini,
        ThinkingWire::Xai,
        ThinkingWire::OpenRouter,
        ThinkingWire::PromptInject,
    ] {
        let name = w.as_name();
        assert_eq!(
            wire_from_name(name),
            Some(w),
            "{name} must parse back to the same dialect"
        );
        assert!(
            wire_names().contains(&name),
            "{name} must be advertised in wire_names()"
        );
    }
}

#[test]
fn wire_names_all_parse() {
    for n in wire_names() {
        // every advertised name must be parseable (or explicitly "auto")
        if *n == "auto" {
            assert!(wire_from_name(n).is_none());
        } else {
            assert!(wire_from_name(n).is_some(), "unparseable wire name {n}");
        }
    }
}

#[test]
fn thinking_rejection_detection() {
    assert!(is_thinking_rejected(
        r#"{"error":{"message":"Unknown field `reasoning_effort`","type":"invalid_request_error"}}"#
    ));
    assert!(is_thinking_rejected("unsupported parameter: thinking"));
    assert!(is_thinking_rejected(
        "thinking_config is not supported by this model"
    ));
    // Unrelated 400s must NOT be swallowed.
    assert!(!is_thinking_rejected("model not found"));
    assert!(!is_thinking_rejected("invalid api key"));
}

#[test]
// v1.1.6 (B-line fail-open): a GUESSED dialect (unknown relay host + a
// reasoning-capable model id nobody catalogued) keeps its effort ladder
// but must never claim an OFF form — the OFF field is the one a wrong
// guess sends to an endpoint that rejects it. Evidence for can_disable
// can only come from (a) an explicit thinking_wire override, (b) a probe
// that succeeded, (c) the documented vendor table — a heuristic is none
// of the three.
fn guessed_dialect_never_claims_a_disable_form() {
    for (model, url) in [
        (
            "some-brand-new-reasoning-model",
            "https://relay.example.com/v1",
        ),
        (
            "some-brand-new-reasoning-model",
            "https://internal.example.com/v1",
        ),
    ] {
        let cap = capability_for(model, url);
        assert!(
            !cap.can_disable,
            "{model} on {url}: guessed dialect must not claim OFF"
        );
        // Review #10: the capability assert alone cannot tell the rule from
        // its absence (the registry already says false). Pin the WIRE too: a
        // forced-off guessed dialect must put NO thinking field on the wire
        // — an OFF word is exactly what an unknown endpoint rejects.
        let off = apply(&resolve(model, url, false, None));
        assert!(
            !off.has_wire_params(),
            "{model} on {url}: a disabled guess must send no thinking field"
        );
    }
}

#[test]
// v1.1.6: the exact body bigmodel returned for glm-5.3 when asked to
// disable thinking (reproduced 2026-12-02, /tmp/x baseline session).
// The old English-only matcher missed it entirely: no retry, dead end.
fn thinking_rejection_detection_chinese_protocol_layer() {
    let body = "{\"error\":{\"code\":\"1210\",\"message\":\"\u{8be5}\u{6a21}\u{578b}\u{59cb}\u{7ec8}\u{601d}\u{8003}\u{ff0c}\u{4e0d}\u{652f}\u{6301}\u{5173}\u{95ed}\u{601d}\u{8003}\u{ff1b}\u{8bf7}\u{4f7f}\u{7528} low\u{3001}high \u{6216} max\u{3002}\"}}";
    assert!(
        is_thinking_rejected(body),
        "bigmodel 1210 zh body must be detected via the protocol layer"
    );
}

#[test]
fn thinking_rejection_detection_chinese_text_layer() {
    // Plain-text zh bodies (non-JSON) from one-api / new-api style relays.
    assert!(is_thinking_rejected("\u{9519}\u{8bef}\u{ff1a}\u{4e0d}\u{652f}\u{6301}\u{5173}\u{95ed}\u{601d}\u{8003}"));
    assert!(is_thinking_rejected("\u{53c2}\u{6570}\u{9519}\u{8bef}: thinking_config \u{65e0}\u{6548}"));
    assert!(is_thinking_rejected("enable_thinking: \u{4e0d}\u{652f}\u{6301}\u{7684}\u{53c2}\u{6570}"));
    // Chinese unrelated errors must NOT be swallowed.
    assert!(!is_thinking_rejected("\u{4f59}\u{989d}\u{4e0d}\u{8db3}"));
    assert!(!is_thinking_rejected("\u{6a21}\u{578b}\u{4e0d}\u{5b58}\u{5728}"));
    assert!(!is_thinking_rejected("\u{5bc6}\u{94a5}\u{65e0}\u{6548}"));
}

#[test]
fn thinking_rejection_detection_422_and_json_detail() {
    // FastAPI-style 422 (bigmodel/deepseek-openplatform use this shape).
    assert!(is_thinking_rejected(
        r#"{"detail":[{"loc":["body","thinking"],"msg":"extra fields not permitted"}]}"#
    ));
    // JSON without an error envelope but naming the parameter + a zh msg.
    assert!(is_thinking_rejected(
        "{\"message\":\"reasoning_effort \u{53c2}\u{6570}\u{9519}\u{8bef}\"}"
    ));
    // Unrelated JSON must stay undetected.
    assert!(!is_thinking_rejected(
        r#"{"error":{"message":"insufficient quota","code":"429"}}"#
    ));
}

#[test]
fn cache_invalidation_clears_entries() {
    let _ = capability_for("deepseek-chat", "https://api.deepseek.com/v1");
    invalidate_cache();
    assert!(cache().read().is_empty());
}

// ---- v1.0.72 (audit P0-3): budget must fit under max_tokens -----------

#[test]
fn anthropic_budget_never_exceeds_max_tokens() {
    // The shipped default cap is 4096. Before v1.0.71 high/max produced
    // budget >= max_tokens, i.e. a guaranteed HTTP 400.
    for effort in [
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::Max,
    ] {
        let budget = anthropic_budget(effort);
        let (b, cap) = fit_thinking_budget(budget, Some(4096));
        let cap = cap.unwrap();
        assert!(
            b < cap,
            "effort {effort:?}: budget {b} must be < max_tokens {cap}"
        );
        assert!(
            b >= MIN_THINKING_BUDGET,
            "budget must respect the API minimum"
        );
    }
}

#[test]
fn anthropic_budget_fits_shipped_defaults() {
    // Concrete numbers for the default config, so a regression is obvious.
    let (b, cap) = fit_thinking_budget(31_984, Some(4096));
    assert_eq!(cap, Some(31_984 + BUDGET_HEADROOM));
    assert_eq!(b, 31_984);
}

#[test]
fn anthropic_budget_shrinks_when_cap_is_at_the_ceiling() {
    // A budget that cannot fit under the hard ceiling has to shrink: the
    // cap is what the model actually supports, so it wins.
    let (b, cap) = fit_thinking_budget(MAX_AUTO_OUTPUT, Some(MAX_AUTO_OUTPUT));
    assert_eq!(cap, Some(MAX_AUTO_OUTPUT));
    assert!(b < MAX_AUTO_OUTPUT);
    assert_eq!(b, MAX_AUTO_OUTPUT - BUDGET_HEADROOM);
}

#[test]
fn anthropic_budget_materialises_a_cap_when_unset() {
    let (b, cap) = fit_thinking_budget(16_384, None);
    assert_eq!(cap, Some(16_384 + BUDGET_HEADROOM));
    assert!(b < cap.unwrap());
}

#[test]
fn clamp_budgets_rewrites_anthropic_plan() {
    let mut wt = WireThinking {
        thinking: Some(json!({ "type": "enabled", "budget_tokens": 16_384 })),
        ..Default::default()
    };
    let cap = clamp_budgets(&mut wt, Some(4096)).unwrap();
    let b = wt.thinking.as_ref().unwrap()["budget_tokens"]
        .as_u64()
        .unwrap();
    assert!((b as u32) < cap, "budget {b} must be < cap {cap}");
}

#[test]
fn clamp_budgets_rewrites_gemini_nested_config() {
    let mut wt = WireThinking {
        thinking_budget: Some(24_576),
        thinking_config: Some(json!({ "thinking_budget": 24_576, "include_thoughts": true })),
        ..Default::default()
    };
    let cap = clamp_budgets(&mut wt, Some(8192)).unwrap();
    assert!(wt.thinking_budget.unwrap() < cap);
    let nested = wt.thinking_config.as_ref().unwrap()["thinking_budget"]
        .as_u64()
        .unwrap() as u32;
    assert_eq!(
        nested,
        wt.thinking_budget.unwrap(),
        "nested and flat must agree"
    );
    assert!(nested < cap);
}

#[test]
fn clamp_budgets_is_a_noop_without_a_budget() {
    // DeepSeek / Grok / OpenAI carry only dimensionless effort words; the
    // caller's cap must pass through untouched.
    let mut wt = WireThinking {
        thinking: Some(json!({ "type": "enabled" })),
        reasoning_effort: Some("high".into()),
        ..Default::default()
    };
    assert_eq!(clamp_budgets(&mut wt, Some(4096)), Some(4096));
    assert_eq!(wt.thinking.as_ref().unwrap()["budget_tokens"], json!(null));
}

#[test]
fn v102_qwen4_max_off_sends_both_off_spellings() {
    let d = resolve(
        "qwen4-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        false,
        None,
    );
    assert_eq!(d.wire, ThinkingWire::QwenHybrid);
    assert!(d.can_disable);
    let w = apply(&d);
    assert_eq!(w.enable_thinking, Some(false));
    assert_eq!(
        w.thinking_budget,
        Some(0),
        "flag alone is ignored by qwen4 hybrids"
    );
}

#[test]
fn v102_qwen4_max_off_survives_budget_clamping() {
    let d = resolve(
        "qwen4-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        false,
        None,
    );
    let mut w = apply(&d);
    clamp_budgets(&mut w, Some(4096));
    assert_eq!(
        w.thinking_budget,
        Some(0),
        "clamping must not re-enable thinking"
    );
    assert_eq!(w.enable_thinking, Some(false));
}

#[test]
fn v102_qwen4_max_on_exposes_the_full_ladder() {
    let cap = capability_for(
        "qwen4-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
    );
    assert_eq!(cap.efforts, ALL_TIERS);
    let d = resolve(
        "qwen4-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        true,
        Some(ReasoningEffort::Max),
    );
    let w = apply(&d);
    assert_eq!(w.enable_thinking, Some(true));
    assert_eq!(w.thinking_budget, Some(16_384));
}

#[test]
fn v102_qwen3_keeps_the_old_dialect() {
    let d = resolve(
        "qwen3-max",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        false,
        None,
    );
    assert_eq!(d.wire, ThinkingWire::QwenDashscope);
    let w = apply(&d);
    assert_eq!(w.enable_thinking, Some(false));
    assert!(
        w.thinking_budget.is_none(),
        "budget 0 is not a qwen3 spelling"
    );
}

#[test]
fn v102_qwen4_on_a_relay_also_gets_the_hybrid_dialect() {
    let d = resolve(
        "Qwen/Qwen4-Max",
        "https://api.siliconflow.cn/v1",
        false,
        None,
    );
    assert_eq!(d.wire, ThinkingWire::QwenHybrid);
    assert_eq!(apply(&d).thinking_budget, Some(0));
}

#[test]
fn v102_doubao_off_sends_thinking_type_disabled() {
    for (model, url) in [
        (
            "doubao-seed-1-6",
            "https://ark.cn-beijing.volces.com/api/v3",
        ),
        ("doubao-2.0-pro", "https://api.siliconflow.cn/v1"),
        ("seed-3.0", "https://ark.cn-beijing.volces.com/api/v3"),
    ] {
        let d = resolve(model, url, false, None);
        assert_eq!(d.wire, ThinkingWire::Doubao, "{model}");
        let w = apply(&d);
        assert_eq!(w.thinking, Some(json!({ "type": "disabled" })));
        assert!(w.enable_thinking.is_none(), "Ark ignores enable_thinking");
    }
    let d = resolve(
        "doubao-seed-1-6",
        "https://ark.cn-beijing.volces.com/api/v3",
        true,
        None,
    );
    assert_eq!(apply(&d).thinking, Some(json!({ "type": "enabled" })));
}

#[test]
fn v102_gemini_off_budget_zero_is_not_clamped_up() {
    let d = resolve(
        "gemini-2.5-flash",
        "https://generativelanguage.googleapis.com/v1beta",
        false,
        None,
    );
    let mut w = apply(&d);
    clamp_budgets(&mut w, Some(4096));
    assert_eq!(w.thinking_budget, Some(0));
    assert_eq!(w.thinking_config.unwrap()["thinking_budget"], json!(0));
}

#[test]
fn v102_new_wire_names_round_trip() {
    for w in [ThinkingWire::QwenHybrid, ThinkingWire::Doubao] {
        assert_eq!(wire_from_name(w.as_name()), Some(w));
        assert!(wire_names().contains(&w.as_name()));
    }
}

#[test]
fn v102_probe_cache_cannot_override_a_first_party_host() {
    // THE qwen4-max "off still thinks" regression: DashScope answers 200
    // to reasoning_effort (it ignores unknown fields), the probe cached
    // wire="openai", and OpenAI's OFF form sends nothing. The host rule
    // must win over any cached probe verdict.
    let _guard = crate::probe::env_lock().lock().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let prev = std::env::var("CLOSE_CODE_HOME").ok();
    std::env::set_var("CLOSE_CODE_HOME", tmp.path());
    crate::probe::clear();
    crate::probe::remember(
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        "qwen4-max-regression",
        &crate::probe::ProbeReport {
            ok: true,
            wire: "openai".into(),
            efforts: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            models: vec![],
            note: "lenient 200".into(),
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            weak_evidence: false,
        },
    );
    invalidate_cache();
    let d = resolve(
        "qwen4-max-regression",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        false,
        None,
    );
    assert_eq!(
        d.wire,
        ThinkingWire::QwenHybrid,
        "probe verdict must not override the host rule"
    );
    let w = apply(&d);
    assert_eq!(w.enable_thinking, Some(false));
    assert_eq!(w.thinking_budget, Some(0));
    let tiers = supported_efforts(
        "qwen4-max-regression",
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
    );
    assert_eq!(tiers, vec!["low", "medium", "high", "max"]);
    crate::probe::clear();
    invalidate_cache();
    match prev {
        Some(h) => std::env::set_var("CLOSE_CODE_HOME", h),
        None => std::env::remove_var("CLOSE_CODE_HOME"),
    }
}

// ---- v1.0.103: frontier-model intensity adaptation ---------------------

#[test]
fn v103_kimi_k3_series_gets_real_effort_tiers() {
    for (model, url) in [
        ("kimi-k3", "https://api.moonshot.cn/v1"),
        ("kimi-k3.1pro", "https://api.moonshot.cn/v1"),
        ("moonshotai/kimi-k3.1-pro", "https://api.siliconflow.cn/v1"),
        ("kimi-k4-preview", "https://api.moonshot.ai/v1"),
    ] {
        let cap = capability_for(model, url);
        assert_eq!(cap.wire, ThinkingWire::MoonshotEffort, "{model}");
        assert_eq!(
            cap.efforts, LOW_MED_HIGH,
            "{model} must expose an intensity picker"
        );
        assert!(cap.can_disable, "{model}");
        let on = apply(&resolve(model, url, true, Some(ReasoningEffort::High)));
        assert_eq!(on.thinking, Some(json!({ "type": "enabled" })), "{model}");
        assert_eq!(on.reasoning_effort.as_deref(), Some("high"), "{model}");
        let off = apply(&resolve(model, url, false, None));
        assert_eq!(off.thinking, Some(json!({ "type": "disabled" })), "{model}");
        assert!(
            off.reasoning_effort.is_none(),
            "OFF must not carry an effort word"
        );
    }
}

#[test]
fn v103_kimi_k2_keeps_the_on_off_dialect() {
    let cap = capability_for("kimi-k2-thinking", "https://api.moonshot.cn/v1");
    assert_eq!(cap.wire, ThinkingWire::Moonshot);
    assert!(cap.efforts.is_empty(), "K2 has no effort ladder");
}

#[test]
// v1.1.6: REWRITTEN against measured behaviour (curl, 2026-12-02). The old
// v1.0.103 expectation — [low, medium, high] + a real OFF form — was wrong
// on BOTH counts for glm-5.3 on bigmodel: `reasoning_effort:"medium"` and
// `thinking:{"type":"disabled"}` each answer 400 code 1210. The wire
// takes low|high|max and cannot be disabled at all.
fn v103_glm5_series_gets_real_effort_tiers() {
    for (model, url) in [
        ("glm-5.3flash", "https://open.bigmodel.cn/api/paas/v4"),
        ("glm-5.4", "https://open.bigmodel.cn/api/paas/v4"),
        ("glm-5.5", "https://api.z.ai/api/paas/v4"),
        ("glm-6", "https://api.siliconflow.cn/v1"),
    ] {
        let cap = capability_for(model, url);
        assert_eq!(cap.wire, ThinkingWire::GlmEffort, "{model}");
        assert_eq!(cap.efforts, GLM_EFFORT_TIERS, "{model}");
        assert!(
            !cap.can_disable,
            "{model}: a disabled thinking switch is a 400 (code 1210)"
        );
        let on = apply(&resolve(model, url, true, Some(ReasoningEffort::Low)));
        assert_eq!(on.reasoning_effort.as_deref(), Some("low"), "{model}");
        // medium is rejected by the endpoint; the wire layer clamps to low.
        let med = apply(&resolve(model, url, true, Some(ReasoningEffort::Medium)));
        assert_eq!(
            med.reasoning_effort.as_deref(),
            Some("low"),
            "{model}: medium must clamp to low"
        );
        // No off form exists: a disabled directive sends NOTHING rather
        // than a field the endpoint rejects.
        let off = apply(&resolve(model, url, false, None));
        assert!(off.thinking.is_none(), "{model}");
        assert!(off.reasoning_effort.is_none(), "{model}");
    }
}

#[test]
fn v103_glm4_keeps_the_on_off_dialect() {
    let cap = capability_for("glm-4.6", "https://open.bigmodel.cn/api/paas/v4");
    assert_eq!(cap.wire, ThinkingWire::Glm);
    assert!(cap.efforts.is_empty());
}

#[test]
fn v103_chatgpt6_series_gets_flexible_reasoning() {
    for (model, url) in [
        ("gpt-6.2", "https://api.openai.com/v1"),
        ("chatgpt-6.2", "https://api.openai.com/v1"),
        ("gpt-6.2-turbo", "https://api.siliconflow.cn/v1"),
        ("openai/gpt-6", "https://openrouter.ai/api/v1"),
    ] {
        let cap = capability_for(model, url);
        assert!(
            matches!(
                cap.wire,
                ThinkingWire::OpenAIFlexible | ThinkingWire::OpenRouter
            ),
            "{model} must not fall back to prompt injection, got {:?}",
            cap.wire
        );
        assert!(crate::openai_provider::reasoning_capable(model), "{model}");
    }
    let d = resolve("gpt-6.2", "https://api.openai.com/v1", false, None);
    assert_eq!(d.wire, ThinkingWire::OpenAIFlexible);
    assert_eq!(
        apply(&d).reasoning_effort.as_deref(),
        Some("none"),
        "real OFF form"
    );
    let on = resolve(
        "gpt-6.2",
        "https://api.openai.com/v1",
        true,
        Some(ReasoningEffort::Max),
    );
    assert_eq!(apply(&on).reasoning_effort.as_deref(), Some("high"));
}

#[test]
fn v103_gemini4_harbin_speaks_thinking_level() {
    for (model, url) in [
        (
            "gemini-4-harbin",
            "https://generativelanguage.googleapis.com/v1beta",
        ),
        ("google/gemini-4-harbin", "https://api.siliconflow.cn/v1"),
    ] {
        let cap = capability_for(model, url);
        assert_eq!(cap.wire, ThinkingWire::GeminiLevel, "{model}");
        assert_eq!(cap.efforts, LOW_HIGH, "{model}");
        let w = apply(&resolve(model, url, true, Some(ReasoningEffort::Low)));
        assert_eq!(w.thinking_config.unwrap()["thinking_level"], json!("low"));
    }
}

#[test]
fn v103_claude_opus55_gets_the_full_budget_ladder() {
    for (model, url) in [
        ("claude-opus-5.5", "https://api.anthropic.com/v1"),
        ("anthropic/claude-opus-5.5", "https://openrouter.ai/api/v1"),
        ("claude-opus-5-5", "https://api.siliconflow.cn/v1"),
    ] {
        assert!(crate::openai_provider::reasoning_capable(model), "{model}");
        let cap = capability_for(model, url);
        assert!(
            matches!(cap.wire, ThinkingWire::Anthropic | ThinkingWire::OpenRouter),
            "{model} got {:?}",
            cap.wire
        );
    }
    let d = resolve(
        "claude-opus-5.5",
        "https://api.anthropic.com/v1",
        true,
        Some(ReasoningEffort::Max),
    );
    assert_eq!(d.wire, ThinkingWire::Anthropic);
    assert_eq!(d.can_disable, true);
    let w = apply(&d);
    assert_eq!(w.thinking.unwrap()["budget_tokens"], json!(31_984));
    let off = apply(&resolve(
        "claude-opus-5.5",
        "https://api.anthropic.com/v1",
        false,
        None,
    ));
    assert_eq!(off.thinking, Some(json!({ "type": "disabled" })));
}

#[test]
fn v103_latest_deepseek_keeps_high_max_effort() {
    for model in ["deepseek-v4", "deepseek-chat-2026", "deepseek-reasoner-v4"] {
        let cap = capability_for(model, "https://api.deepseek.com/v1");
        assert_eq!(cap.wire, ThinkingWire::ThinkingTypeEffort, "{model}");
        assert_eq!(cap.efforts, HIGH_MAX, "{model}");
        let off = apply(&resolve(model, "https://api.deepseek.com/v1", false, None));
        assert_eq!(off.thinking, Some(json!({ "type": "disabled" })));
    }
}

#[test]
fn v103_new_wire_names_round_trip() {
    for w in [ThinkingWire::MoonshotEffort, ThinkingWire::GlmEffort] {
        assert_eq!(wire_from_name(w.as_name()), Some(w));
        assert!(wire_names().contains(&w.as_name()));
    }
    assert_eq!(
        wire_from_name("kimi-k3"),
        Some(ThinkingWire::MoonshotEffort)
    );
    assert_eq!(wire_from_name("glm5"), Some(ThinkingWire::GlmEffort));
}

#[test]
fn v440_codex_max_gets_xhigh_tier_and_plain_gpt5_keeps_its_dialect() {
    for url in ["https://api.openai.com/v1", "https://api.aihubmix.com/v1"] {
        let cap = capability_for("gpt-5.1-codex-max", url);
        assert_eq!(cap.wire, ThinkingWire::OpenAIXHigh, "{url}");
        assert_eq!(cap.efforts, ALL_TIERS);
        assert!(!cap.can_disable, "codex-max has no OFF form");
        let d = resolve_with("gpt-5.1-codex-max", url, "", true, Some(ReasoningEffort::Max));
        assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("xhigh"));
        let d = resolve_with("gpt-5.2-codex-max", url, "", true, Some(ReasoningEffort::Low));
        assert_eq!(apply(&d).reasoning_effort.as_deref(), Some("low"));
        let off = resolve_with("gpt-5.1-codex-max", url, "", false, None);
        assert!(apply(&off).reasoning_effort.is_none(), "no OFF form on codex-max");
        // Plain gpt-5.2 keeps the existing flexible dialect (none|low|medium|high).
        let plain = resolve_with("gpt-5.2", url, "", true, Some(ReasoningEffort::Max));
        assert_eq!(plain.wire, ThinkingWire::OpenAIFlexible);
        assert_eq!(apply(&plain).reasoning_effort.as_deref(), Some("high"));
    }
    assert_eq!(wire_from_name("openai-xhigh"), Some(ThinkingWire::OpenAIXHigh));
    assert_eq!(wire_from_name("xhigh"), Some(ThinkingWire::OpenAIXHigh));
    assert_eq!(ThinkingWire::OpenAIXHigh.as_name(), "openai-xhigh");
    assert!(wire_names().contains(&"openai-xhigh"));
}

#[test]
fn v440_qwen35_hybrids_use_the_budget_zero_off_form() {
    let url = "https://dashscope.aliyuncs.com/compatible-mode/v1";
    let cap = capability_for("qwen3.5-max", url);
    assert_eq!(cap.wire, ThinkingWire::QwenHybrid);
    let off = resolve_with("qwen3.5-max", url, "", false, None);
    let w = apply(&off);
    assert_eq!(w.enable_thinking, Some(false));
    assert_eq!(w.thinking_budget, Some(0));
    // qwen3-max stays on the legacy DashScope dialect.
    assert_eq!(capability_for("qwen3-max", url).wire, ThinkingWire::QwenDashscope);
}
