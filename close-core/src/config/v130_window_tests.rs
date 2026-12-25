use super::*;

fn cfg_with_profile(name: &str, model: &str) -> Config {
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig {
        active_profile: Some(name.into()),
        ..Default::default()
    });
    cfg.profiles.push(ModelProfile {
        name: name.into(),
        vendor: "custom".into(),
        base_url: "http://127.0.0.1:8084/v1".into(),
        api_key: String::new(),
        api_key_ref: None,
        model: model.into(),
        vision: false,
        reasoning: ReasoningMode::Auto,
        effort: ReasoningEffort::High,
        context_window: 0,
        thinking_wire: String::new(),
        wire_api: "openai".into(),
        ..Default::default()
    });
    cfg
}

#[test]
fn endpoint_window_outranks_the_name_table_and_loses_to_the_user() {
    let mut cfg = cfg_with_profile("local", "some-local-model");
    assert_eq!(
        cfg.context_window_with_source(),
        (32_768, ContextWindowSource::Auto)
    );
    cfg.endpoint_windows.insert("local".into(), 262_144);
    assert_eq!(
        cfg.context_window_with_source(),
        (262_144, ContextWindowSource::Endpoint),
        "what the endpoint said must beat a substring guess"
    );
    cfg.profiles[0].context_window = 100_000;
    assert_eq!(
        cfg.context_window_with_source(),
        (100_000, ContextWindowSource::Profile)
    );
}

#[test]
fn a_declared_ceiling_clamps_every_path() {
    let mut cfg = cfg_with_profile("local", "some-local-model");
    cfg.profiles[0].context_window = 1_000_000;
    cfg.endpoint_window_caps.insert("local".into(), 128_000);
    assert_eq!(
        cfg.context_window_with_source(),
        (128_000, ContextWindowSource::Profile),
        "a user value above the endpoint ceiling must be clamped, not sent"
    );
    cfg.profiles[0].context_window = 0;
    cfg.endpoint_windows.insert("local".into(), 1_000_000);
    assert_eq!(cfg.context_window_with_source().0, 128_000);
}

#[test]
fn discovered_windows_are_only_written_from_the_endpoint() {
    let mut cfg = cfg_with_profile("local", "qwen3:8b");
    let entries = vec![
        crate::providers::discovery::ModelEntry {
            id: "qwen3:8b".into(),
            display_name: String::new(),
            context_window: 40_960,
            vision: false,
            source: "endpoint".into(),
            window_source: "endpoint".into(),
        },
        crate::providers::discovery::ModelEntry {
            id: "other".into(),
            display_name: String::new(),
            context_window: 999,
            vision: false,
            source: "catalog".into(),
            window_source: "catalog".into(),
        },
    ];
    let n = cfg.apply_discovered_windows("http://127.0.0.1:8084/v1", &entries);
    assert_eq!(n, 1, "only the matching profile/model pair counts");
    assert_eq!(cfg.endpoint_windows.get("local"), Some(&40_960));
    assert_eq!(cfg.endpoint_window_caps.get("local"), Some(&40_960));
    let mut other = cfg_with_profile("local", "qwen3:8b");
    assert_eq!(
        other.apply_discovered_windows("https://elsewhere/v1", &entries),
        0
    );
}
