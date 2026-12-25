use super::*;

/// v1.0.122: the writer must never be able to produce a duplicated table.
///
/// The user hit `[model]` twice in a hand-edited config, which broke the
/// whole file (TOML forbids redefining a table). Serialization goes through
/// `toml::to_string_pretty`, so uniqueness holds by construction — this test
/// pins it so a future "just append a header" shortcut cannot regress it.
#[test]
fn serialized_config_has_exactly_one_model_table() {
    // No model configured → the section is absent, never emitted empty.
    let empty = toml::to_string_pretty(&Config::default()).expect("serialize");
    assert_eq!(
        empty.lines().filter(|l| l.trim() == "[model]").count(),
        0,
        "an unset [model] must not be emitted at all"
    );
    // Configured → exactly one, no matter how many profiles exist.
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig::default());
    cfg.profiles = vec![
        ModelProfile {
            name: "a".into(),
            vendor: "custom".into(),
            base_url: "http://x/v1".into(),
            api_key: String::new(),
            api_key_ref: None,
            model: "m".into(),
            vision: false,
            reasoning: ReasoningMode::Auto,
            effort: ReasoningEffort::High,
            context_window: 0,
            thinking_wire: String::new(),
            wire_api: "openai".into(),
            ..Default::default()
        },
        ModelProfile {
            name: "b".into(),
            vendor: "custom".into(),
            base_url: "http://y/v1".into(),
            api_key: String::new(),
            api_key_ref: None,
            model: "n".into(),
            vision: false,
            reasoning: ReasoningMode::Auto,
            effort: ReasoningEffort::High,
            context_window: 0,
            thinking_wire: String::new(),
            wire_api: "openai".into(),
            ..Default::default()
        },
    ];
    let raw = toml::to_string_pretty(&cfg).expect("serialize");
    assert_eq!(
        raw.lines().filter(|l| l.trim() == "[model]").count(),
        1,
        "config must contain exactly one [model] table"
    );
}

#[test]
fn duplicate_header_detection_finds_model() {
    let raw = "[model]\nprovider = \"a\"\n\n[model]\nprovider = \"b\"\n";
    assert_eq!(duplicate_table_header(raw).as_deref(), Some("model"));
}

#[test]
fn duplicate_header_detection_allows_array_of_tables() {
    // `[[profiles]]` legitimately repeats; it must not be reported.
    let raw = "[[profiles]]\nname = \"a\"\n\n[[profiles]]\nname = \"b\"\n";
    assert_eq!(duplicate_table_header(raw), None);
}
