//! v4.0.4 — every GUI AgentConfig construction point uses the shared
//! Config→AgentConfig mapper, so the same config.toml produces the same agent
//! in the foreground, background jobs, and workflow workers.

#[test]
fn gui_agent_construction_points_use_apply_config() {
    for (name, src) in [
        ("runtime.rs", include_str!("../src/runtime.rs")),
        ("jobs.rs", include_str!("../src/jobs.rs")),
        ("automation.rs", include_str!("../src/automation.rs")),
    ] {
        // v5.3.1: the runtime maps a per-provider copy of the config (the
        // same Config -> AgentConfig mapper, scoped to the active profile), so
        // it may call either the shared `apply_config(&cfg)` or its
        // provider-aware sibling.
        assert!(
            src.contains("apply_config(&cfg)") || src.contains("apply_config_for_provider("),
            "close-gui/src/{name} must map Config through the shared AgentConfig mapper"
        );
    }
}
