//! v5.2.1: context windows are stored and resolved per profile.
//!
//! The reported bug: editing ONE model's context window changed every model.
//! These tests pin the two halves of the fix:
//!   1. editing profile A persists only A; reloading from disk keeps B intact;
//!   2. mirroring a profile into [model] carries that profile's window (and
//!      clears the legacy slot when it has none), so a shared fallback can
//!      never leak one model's number into another.

use super::*;

fn profile(name: &str, model: &str, window: u64) -> ModelProfile {
    ModelProfile {
        name: name.into(),
        vendor: "custom".into(),
        base_url: "http://127.0.0.1:8084/v1".into(),
        model: model.into(),
        context_window: window,
        wire_api: "openai".into(),
        ..Default::default()
    }
}

#[test]
fn editing_one_profile_context_window_leaves_the_other_profile_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig {
        active_profile: Some("alpha".into()),
        ..Default::default()
    });
    cfg.profiles = vec![
        profile("alpha", "alpha-model", 100_000),
        profile("beta", "beta-model", 250_000),
    ];
    cfg.save(&path).expect("save initial config");

    // Exactly what the CLI edit path does: load, change only alpha, save.
    let mut edited = Config::load(&path).expect("reload config");
    let idx = edited.profiles.iter().position(|p| p.name == "alpha").unwrap();
    edited.profiles[idx].context_window = 999_999;
    edited.model.as_mut().unwrap().context_window = Some(999_999);
    edited.save(&path).expect("save edited config");

    let reloaded = Config::load(&path).expect("reload edited config");
    let a = reloaded.profiles.iter().find(|p| p.name == "alpha").unwrap();
    let b = reloaded.profiles.iter().find(|p| p.name == "beta").unwrap();
    assert_eq!(a.context_window, 999_999, "alpha takes the new value");
    assert_eq!(b.context_window, 250_000, "beta keeps its own value");
    assert_eq!(reloaded.context_window(), 999_999, "active alpha resolves to its own window");
}

#[test]
fn switching_the_active_profile_switches_the_resolved_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig {
        active_profile: Some("alpha".into()),
        context_window: Some(999_999), // legacy mirror written with alpha
        ..Default::default()
    });
    cfg.profiles = vec![
        profile("alpha", "alpha-model", 999_999),
        profile("beta", "beta-model", 250_000),
    ];
    cfg.save(&path).expect("save");

    let mut after = Config::load(&path).expect("reload");
    let beta = after.profiles.iter().find(|p| p.name == "beta").cloned().unwrap();
    after.model.as_mut().unwrap().mirror_profile(&beta);
    assert_eq!(
        after.model.as_ref().unwrap().context_window,
        Some(250_000),
        "mirroring beta replaces the legacy window with beta's own"
    );
    assert_eq!(after.context_window(), 250_000, "beta does not inherit alpha's 999_999");
    after.save(&path).expect("save switch");
    let reloaded = Config::load(&path).expect("reload switch");
    assert_eq!(reloaded.context_window(), 250_000);
    let a = reloaded.profiles.iter().find(|p| p.name == "alpha").unwrap();
    assert_eq!(a.context_window, 999_999, "alpha is untouched");
}

#[test]
fn mirroring_a_profile_without_its_own_window_clears_the_shared_fallback() {
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig {
        active_profile: Some("alpha".into()),
        context_window: Some(999_999),
        ..Default::default()
    });
    cfg.profiles = vec![
        profile("alpha", "alpha-model", 999_999),
        profile("beta", "auto-model", 0),
    ];
    let beta = cfg.profiles.iter().find(|p| p.name == "beta").cloned().unwrap();
    cfg.model.as_mut().unwrap().mirror_profile(&beta);
    assert_eq!(
        cfg.model.as_ref().unwrap().context_window,
        None,
        "an unset profile window clears the previous model's legacy number"
    );
    assert_eq!(
        cfg.context_window(),
        32_768,
        "beta resolves by its model name, never to alpha's 999_999"
    );
}
