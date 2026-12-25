use super::*;

/// v1.0.122: profiles written by 1.0.121 carry `device` / `mmap` /
/// `keep_alive`. Those fields are gone, and serde ignores unknown fields by
/// default — this pins that, because the alternative (deny_unknown_fields)
/// would make every upgraded user's config unreadable.
#[test]
fn legacy_local_fields_are_ignored_not_fatal() {
    // Build a valid config, then inject the 1.0.121-only fields into the
    // serialized text — that keeps every required section present.
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig::default());
    cfg.profiles = vec![ModelProfile {
        name: "mine".into(),
        vendor: "custom".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        api_key: "k".into(),
        api_key_ref: None,
        model: "qwen2.5".into(),
        vision: false,
        reasoning: ReasoningMode::Auto,
        effort: ReasoningEffort::High,
        context_window: 0,
        thinking_wire: String::new(),
        wire_api: "openai".into(),
        ..Default::default()
    }];
    let mut raw = toml::to_string_pretty(&cfg).expect("serialize");
    raw.push_str("device = \"gpu\"\nmmap = \"on\"\nkeep_alive = \"-1\"\n");
    let parsed: Config = toml::from_str(&raw).expect("legacy fields must be ignored");
    assert_eq!(parsed.profiles.len(), 1);
    assert_eq!(parsed.profiles[0].name, "mine");
}
