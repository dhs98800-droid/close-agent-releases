use super::*;

/// CLI-015: the verdict a script branches on is the exit status.
#[test]
fn sandbox_verdicts_map_to_exit_statuses() {
    assert_eq!(sandbox_verdict(true, false, false), ("ALLOWED", 0));
    assert_eq!(sandbox_verdict(false, true, false), ("DENIED (policy)", 2));
    assert_eq!(
        sandbox_verdict(false, false, true),
        ("FAILED (network client refused by itself — see stderr)", 1)
    );
    // A child that ran and failed is not ALLOWED, and not a policy denial.
    let (label, status) = sandbox_verdict(false, false, false);
    assert!(label.starts_with("FAILED"), "{label}");
    assert_ne!(status, 0, "a failed check must not exit 0");
}

#[test]
fn removing_the_active_model_clears_the_legacy_endpoint_and_key() {
    let mut cfg = close_core::config::Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("gone".into());
    m.base_url = "https://gone.example/v1".into();
    m.model_name = "gm".into();
    m.api_key = "sk-secret".into();
    m.wire_api = "anthropic".into();
    cfg.model = Some(m);

    clear_legacy_model_for(&mut cfg, "gone");

    let m = cfg.model.unwrap();
    assert_eq!(m.active_profile, None);
    assert!(m.base_url.is_empty());
    assert!(m.model_name.is_empty());
    assert!(m.api_key.is_empty());
    assert!(m.wire_api.is_empty());
}

#[test]
fn clearing_another_model_does_not_touch_the_active_one() {
    let mut cfg = close_core::config::Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("keep".into());
    m.api_key = "sk-keep".into();
    cfg.model = Some(m);
    clear_legacy_model_for(&mut cfg, "other");
    assert_eq!(cfg.model.unwrap().api_key, "sk-keep");
}
