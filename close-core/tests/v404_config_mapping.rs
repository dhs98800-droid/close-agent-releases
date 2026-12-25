//! v4.0.4 — Config -> AgentConfig mapping contract.
//!
//! One shared mapper (AgentConfig::apply_config) feeds the GUI, the TUI,
//! close ask/headless, automation and sub-agents. This test pins every
//! Config-owned runtime field, including the 0 semantics the config docs give.

use close_core::agent::AgentConfig;
use close_core::config::{
    AutonomyLevel, Config, ModelConfig, ModelProfile, ReasoningEffort, ReasoningMode,
};
use close_core::intercept::InterceptMode;

fn hot_config() -> Config {
    let mut cfg = Config::default();
    let mut m = ModelConfig::default();
    m.context_window = Some(200_000);
    m.max_tokens = 24_576;
    m.temperature = 0.25;
    m.max_steps = Some(37);
    m.autonomy_level = AutonomyLevel::Full;
    m.trust_mode = true;
    m.paranoid_mode = true;
    m.confirm_timeout_secs = 12;
    m.max_retries = 4;
    m.retry_mode = "normal".to_string();
    m.retry_initial_delay_ms = 123;
    m.retry_max_delay_ms = 4_567;
    m.retry_jitter_ratio = 0.25;
    m.active_profile = Some("p".to_string());
    cfg.model = Some(m);
    cfg.profiles.push(ModelProfile {
        name: "p".to_string(),
        vendor: "custom".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        model: "claude-test".to_string(),
        vision: true,
        video: true,
        audio: true,
        reasoning: ReasoningMode::On,
        effort: ReasoningEffort::Max,
        context_window: 300_000,
        thinking_wire: "anthropic".to_string(),
        wire_api: "anthropic".to_string(),
        ..Default::default()
    });
    cfg.tools.timeout_secs = 77;
    cfg.tools.intercept = "block".to_string();
    cfg.tools.judge_enabled = true;
    cfg.tools.approval_timeout_secs = 44;
    cfg.tools.judge_timeout_ms = 321;
    cfg.tools.context_warn_pct = 60;
    cfg.tools.context_compact_pct = 80;
    cfg.tools.context_reset_pct = 90;
    cfg.tools.max_turn_secs = 0;
    cfg.tools.max_parallel_tool_calls = 4;
    cfg
}

#[test]
fn every_config_owned_runtime_field_reaches_agent_config() {
    let cfg = hot_config();
    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);

    assert_eq!(ac.max_tokens, Some(24_576), "[model].max_tokens");
    assert_eq!(ac.temperature, Some(0.25), "[model].temperature");
    assert_eq!(ac.max_steps, 37, "[model].max_steps");
    assert_eq!(ac.autonomy_level, AutonomyLevel::Full);
    assert!(ac.trust_mode);
    assert!(ac.paranoid_mode);
    assert_eq!(ac.confirm_timeout_secs, 12);

    // Active profile wins over [model] for wire / window / dialect.
    assert_eq!(ac.wire_api, "anthropic");
    assert_eq!(ac.context_window, 300_000);
    assert!(ac.vision_enabled, "profile vision");
    assert!(ac.video_enabled, "profile video");
    assert!(ac.audio_enabled, "profile audio");
    assert!(ac.reasoning, "profile reasoning = on");
    assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::Max));

    // [tools] limits and gaps the CLI entry points used to leave at defaults.
    assert_eq!(ac.intercept, InterceptMode::Block);
    assert!(ac.judge_enabled);
    assert_eq!(ac.approval_timeout_secs, 44);
    assert_eq!(ac.judge_timeout_ms, 321);
    assert_eq!(
        (ac.context_thresholds.warn, ac.context_thresholds.compact, ac.context_thresholds.reset),
        (60, 80, 90),
        "[tools] context_*_pct"
    );
    assert_eq!(ac.max_turn_secs, 0, "0 = no deadline must be preserved verbatim");
    assert_eq!(ac.max_parallel_tool_calls, 4);

    // [model] retry_* fields drive the loop retry policy.
    assert_eq!(ac.retry_policy.max_retries, 4);
    assert_eq!(ac.retry_policy.initial_delay_ms, 123);
    assert_eq!(ac.retry_policy.max_delay_ms, 4_567);
    assert!((ac.retry_policy.jitter_ratio - 0.25).abs() < 1e-9);
}

#[test]
fn zero_means_provider_default_only_where_the_docs_say_so() {
    let mut cfg = hot_config();
    let mut m = cfg.model.clone().unwrap();
    m.max_tokens = 0;
    m.max_steps = None;
    cfg.model = Some(m);
    cfg.tools.approval_timeout_secs = 0;
    cfg.tools.judge_timeout_ms = 0;
    cfg.tools.max_turn_secs = 0;

    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);
    assert_eq!(ac.max_tokens, None, "max_tokens = 0 is the unset/provider-default sentinel");
    assert_eq!(ac.max_steps, usize::MAX, "unset max_steps means unlimited");
    assert_eq!(
        ac.approval_timeout_secs, 0,
        "0 is handed to the approval layer, which applies its documented 600 s default"
    );
    assert_eq!(
        ac.judge_timeout_ms, 0,
        "0 is handed to the judge layer, which applies its documented 2000 ms default"
    );
    assert_eq!(ac.max_turn_secs, 0, "0 = no turn wall clock");
}

#[test]
fn effective_wire_follows_the_configured_profile_not_a_stale_model_section() {
    let mut cfg = Config::default();
    let mut m = ModelConfig::default();
    m.active_profile = Some("p".to_string());
    m.base_url = "https://stale.example/v1".to_string();
    m.model_name = "stale-model".to_string();
    cfg.model = Some(m);
    cfg.profiles.push(ModelProfile {
        name: "p".to_string(),
        base_url: "https://api.anthropic.com".to_string(),
        model: "claude-test".to_string(),
        wire_api: "anthropic".to_string(),
        ..Default::default()
    });
    assert_eq!(cfg.effective_wire_api(), "anthropic");
    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);
    assert_eq!(ac.wire_api, "anthropic");
}
