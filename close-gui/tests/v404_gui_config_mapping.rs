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
        assert!(
            src.contains("apply_config(&cfg)"),
            "close-gui/src/{name} must map Config through AgentConfig::apply_config"
        );
    }
}
