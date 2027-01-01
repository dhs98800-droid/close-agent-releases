//! v1.0.104 — vendor-adaptation regression suite.
//!
//! "More vendors adapted" is only real if three things agree for every vendor:
//! the dialect the backend will actually put on the wire, the context window it
//! budgets history against, and the label/group the GUI shows. Historically all
//! three lived in different files (and two of them in JavaScript), so a vendor
//! could be "compatible" in the dropdown while the backend knew nothing about
//! it. These tests pin the single-source-of-truth behaviour.

use close_core::thinking::{self, ThinkingWire};
use close_core::vendors;

#[test]
fn v104_every_registered_vendor_has_a_dialect_and_a_window() {
    for v in vendors::VENDORS {
        // The URL each vendor should be recognised from.
        let url = if v.hosts[0].starts_with(':') {
            format!("http://127.0.0.1{}/v1", v.hosts[0])
        } else {
            format!("https://{}/v1", v.hosts[0])
        };
        assert_eq!(
            vendors::by_base_url(&url).map(|d| d.id),
            Some(v.id),
            "{} is not recognised from {}",
            v.id,
            v.hosts[0]
        );
        // A first-party host (Cloud) and a local runtime decide the dialect on
        // their own. Relays deliberately do NOT: an aggregator's wire says
        // nothing about the vendor behind the model id, so it must fall through
        // to the model-id inference (siliconflow serving Claude still gets the
        // Anthropic budget dialect).
        if v.kind == vendors::VendorKind::Relay {
            continue;
        }
        assert!(
            thinking::host_wire(&url).is_some(),
            "{} ({}) is in the registry but no host rule resolves its dialect",
            v.id,
            v.hosts[0]
        );
        assert!(v.window >= 8_000, "{} has an implausible window {}", v.id, v.window);
    }
}

#[test]
fn v104_local_runtimes_are_recognised_as_local() {
    for (url, id) in [
        ("http://127.0.0.1:11434/v1", "ollama"),
        ("http://localhost:1234/v1", "lmstudio"),
        ("http://127.0.0.1:8080/v1", "llamacpp"),
        ("http://127.0.0.1:8000/v1", "vllm"),
        ("http://127.0.0.1:30000/v1", "sglang"),
    ] {
        let v = vendors::by_base_url(url).unwrap_or_else(|| panic!("{url} not detected"));
        assert_eq!(v.id, id);
        assert_eq!(v.kind, vendors::VendorKind::Local, "{id} must be a local runtime");
    }
}

#[test]
fn v104_gpt_oss_gets_its_own_dialect_everywhere_it_is_served() {
    // gpt-oss accepts exactly one control (reasoning_effort) and has no OFF
    // form. It used to fall through to the generic OpenAI / unknown dialect,
    // which either sent max_completion_tokens (a 400 on vLLM) or nothing at all
    // (no intensity picker).
    for (model, base) in [
        ("gpt-oss:20b", "http://127.0.0.1:11434/v1"),
        ("openai/gpt-oss-120b", "https://openrouter.ai/api/v1"),
        ("gpt-oss-120b", "http://127.0.0.1:8000/v1"),
        ("gpt-oss-20b", "https://api.groq.com/openai/v1"),
    ] {
        let cap = thinking::capability_for(model, base);
        assert_eq!(cap.wire, ThinkingWire::GptOss, "{model} @ {base}");
        assert_eq!(
            cap.efforts,
            &[
                close_core::config::ReasoningEffort::Low,
                close_core::config::ReasoningEffort::Medium,
                close_core::config::ReasoningEffort::High,
            ],
            "gpt-oss exposes low|medium|high"
        );
        assert!(!cap.can_disable, "gpt-oss has no OFF form");
        assert!(cap.thinks_by_default);
    }

    // ON puts a real effort on the wire…
    let d = thinking::resolve("gpt-oss:20b", "http://127.0.0.1:11434/v1", true, Some(close_core::config::ReasoningEffort::Low));
    let w = thinking::apply(&d);
    assert_eq!(w.reasoning_effort.as_deref(), Some("low"));
    assert!(w.thinking.is_none(), "gpt-oss has no thinking object");
    assert!(w.enable_thinking.is_none());
    // …and OFF sends nothing at all rather than an invalid value.
    let d = thinking::resolve("gpt-oss:20b", "http://127.0.0.1:11434/v1", false, None);
    let w = thinking::apply(&d);
    assert!(w.reasoning_effort.is_none());
    assert!(!w.has_wire_params(), "OFF must not send an unsupported field");
}

#[test]
fn v104_reasoning_only_local_models_are_not_sent_an_off_flag() {
    // deepseek-r1 / qwq / *-thinking distills cannot be silenced: sending an
    // OFF flag is a wasted 400 on llama.cpp and LM Studio.
    for model in ["deepseek-r1:14b", "qwq-32b", "some-thinking-model"] {
        let cap = thinking::capability_for(model, "http://127.0.0.1:8080/v1");
        assert_eq!(cap.wire, ThinkingWire::AlwaysOn, "{model}");
        let d = thinking::resolve(model, "http://127.0.0.1:8080/v1", false, None);
        assert!(
            !thinking::apply(&d).has_wire_params(),
            "{model} must receive no thinking params when switched off"
        );
    }
}

#[test]
fn v104_newly_adapted_vendors_resolve_to_their_real_dialect() {
    // One representative per family that had NO host rule before v1.0.104.
    let cases: &[(&str, &str, ThinkingWire)] = &[
        ("command-a-reasoning", "https://api.cohere.com/v2", ThinkingWire::AlwaysOn),
        ("jamba-2-large", "https://api.ai21.com/studio/v1", ThinkingWire::AlwaysOn),
        ("palmyra-x6", "https://api.writer.com/v1", ThinkingWire::AlwaysOn),
        ("solar-pro3", "https://api.upstage.ai/v1", ThinkingWire::AlwaysOn),
        ("reka-core", "https://api.reka.ai/v1", ThinkingWire::AlwaysOn),
        ("gigachat-max", "https://gigachat.devices.sberbank.ru/api/v1", ThinkingWire::AlwaysOn),
        ("yandexgpt-5", "https://llm.api.cloud.yandex.net/v1", ThinkingWire::AlwaysOn),
        ("hyperclova-x", "https://clovastudio.apigw.ntruss.com/v1", ThinkingWire::AlwaysOn),
        ("mixtral-8x22b", "https://api.mistral.ai/v1", ThinkingWire::AlwaysOn),
        ("granite-4-h-small", "https://us-south.ml.cloud.ibm.com/v1", ThinkingWire::AlwaysOn),
        ("claude-sonnet-4", "https://api.anthropic.com/v1", ThinkingWire::Anthropic),
        ("deepseek-chat", "https://api.deepseek.com/v1", ThinkingWire::ThinkingTypeEffort),
        ("ernie-5", "https://qianfan.baidubce.com/v2", ThinkingWire::EnableThinking),
        ("hunyuan-turbos", "https://api.hunyuan.cloud.tencent.com/v1", ThinkingWire::EnableThinking),
    ];
    for (model, base, want) in cases {
        let cap = thinking::capability_for(model, base);
        assert_eq!(cap.wire, *want, "{model} @ {base}");
    }
}

#[test]
fn v104_context_windows_for_newly_adapted_families() {
    use close_core::config::known_context_window;
    // These used to fall through to the generic 32k assumption.
    assert_eq!(known_context_window("minimax-m2"), Some(1_000_000));
    assert_eq!(known_context_window("command-a"), Some(262_144));
    assert_eq!(known_context_window("jamba-2-mini"), Some(262_144));
    assert_eq!(known_context_window("palmyra-x6"), Some(262_144));
    assert_eq!(known_context_window("solar-pro3"), Some(131_072));
    assert_eq!(known_context_window("nemotron-3-nano"), Some(131_072));
    assert_eq!(known_context_window("ernie-5"), Some(131_072));
    assert_eq!(known_context_window("hunyuan-turbos"), Some(262_144));
    // The unknown-model fallback still answers 32k, not 0.
    assert_eq!(known_context_window("totally-unknown-model"), Some(32_768));
}

#[test]
fn v104_vendor_registry_is_fully_labelled() {
    // v5.3.1: the built-in English dictionary is web/lang/en.json (schema v1).
    // The popover groups profiles by vendor id and prints the label. A missing
    // `vendor.<id>` i18n key used to print the raw id ("modelbest").
    let js = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/lang/en.json")).expect("lang/en.json");
    let mut missing = Vec::new();
    for v in vendors::VENDORS {
        let key = format!("\"vendor.{}\":", v.id);
        if !js.contains(&key) {
            missing.push(v.id);
        }
    }
    assert!(missing.is_empty(), "registry vendors without an i18n label: {missing:?}");
}

#[test]
fn v104_gui_reads_the_vendor_catalog_instead_of_its_own_list() {
    let js = close_gui::server::app_js_source();
    assert!(
        js.contains("/api/vendors") && js.contains("loadVendorCatalog"),
        "the GUI must load the backend vendor catalog"
    );
    assert!(
        js.contains("vendorOrderList()"),
        "both profile lists must use the shared, catalog-backed order"
    );
    assert!(
        !js.contains("\"inference\", \"nvidia\""),
        "a second hard-coded vendor array is back in the client"
    );
}

#[test]
fn v104_wire_catalog_reaches_the_gui() {
    // Every dialect the backend can report must have a dropdown label, or the
    // "Thinking format" select shows an empty option.
    let js = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/lang/en.json")).expect("lang/en.json");
    for name in thinking::wire_names() {
        if *name == "auto" || *name == "none" {
            continue;
        }
        assert!(
            js.contains(&format!("\"wire.{name}\":")),
            "no i18n label for thinking format {name}"
        );
    }
}

#[test]
fn v104_catalog_json_round_trips_through_the_http_api() {
    // Same shape api_vendors serves.
    let j = vendors::catalog_json();
    let list = j["vendors"].as_array().unwrap();
    assert!(list.len() >= 60);
    for entry in list {
        assert!(entry["id"].is_string());
        assert!(entry["wire"].is_string());
        assert!(entry["kind"].is_string());
        assert!(entry["context_window"].as_u64().unwrap() > 0);
    }
}
