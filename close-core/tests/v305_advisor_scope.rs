//! v3.0.5 (B-16) — the worker model and the advisor model share ONE scope.
//!
//! The defect had two halves:
//!
//!   1. SCOPE. The executor model was per CONVERSATION (the
//!      `sessions.profile` column) while the advisor was GLOBAL
//!      (`[advisor].profile`). Switching conversations moved the worker and
//!      left the advisor where it was - in the worst case the advisor was the
//!      worker. The user's words were: set it once, every conversation is the same.
//!
//!   2. THE GUARD. `advisor::from_config` compared a profile NAME with a
//!      provider id ("profile:big"), so the equality never fired in the GUI:
//!      the advisor ran a "second opinion" that was the worker's own model,
//!      and the user never learned about it.
//!
//! What is pinned here:
//!   * the guard fires for the same PROFILE and for a different profile that
//!     carries the same MODEL id;
//!   * the skip has a REASON, so the turn can tell the user;
//!   * a genuinely different model is still accepted.

use close_core::advisor::{resolve, AdvisorMode, AdvisorStart};
use close_core::config::{Config, ModelProfile, ReasoningEffort, ReasoningMode};

fn profile(name: &str, model: &str) -> ModelProfile {
    ModelProfile {
        name: name.into(),
        vendor: "custom".into(),
        base_url: "https://api.example/v1".into(),
        api_key: "sk-test".into(),
        api_key_ref: None,
        model: model.into(),
        vision: false,
        reasoning: ReasoningMode::Auto,
        effort: ReasoningEffort::High,
        context_window: 32_000,
        thinking_wire: String::new(),
        wire_api: "openai".into(), ..Default::default() }
}

/// A config with a worker profile and an advisor profile.
fn config_with(worker_model: &str, advisor_model: &str) -> Config {
    let mut cfg = Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("worker".into());
    m.model_name = worker_model.into();
    cfg.model = Some(m);
    cfg.profiles = vec![
        profile("worker", worker_model),
        profile("advisor", advisor_model),
    ];
    cfg.advisor.enabled = true;
    cfg.advisor.profile = "advisor".into();
    cfg.advisor.mode = AdvisorMode::Auto;
    cfg
}

#[test]
fn the_advisor_is_refused_when_it_points_at_the_workers_own_profile() {
    let mut cfg = config_with("model-a", "model-b");
    // The advisor points at the worker's PROFILE.
    cfg.advisor.profile = "worker".into();
    match resolve(&cfg, "worker") {
        AdvisorStart::Skipped(skip) => {
            assert_eq!(skip.code(), "same_as_worker");
            assert!(skip.is_self_review(), "this is a self-review");
        }
        AdvisorStart::Ready(_) => panic!("the advisor must not review the worker"),
    }
}

#[test]
fn the_advisor_is_refused_when_it_carries_the_workers_model_under_another_name() {
    // Two profiles, ONE model id: the same self-review with a different name.
    let cfg = config_with("model-a", "model-a");
    match resolve(&cfg, "worker") {
        AdvisorStart::Skipped(skip) => {
            assert_eq!(skip.code(), "same_model_as_worker");
            assert!(skip.is_self_review(), "this is a self-review");
        }
        AdvisorStart::Ready(_) => panic!("the advisor must not review the worker"),
    }
}

#[test]
fn the_guard_sees_through_the_provider_id_spelling() {
    // The GUI used to hand the guard a provider id ("profile:worker"), which
    // never matched the profile name - that is how the self-review slipped
    // through. The id spelling must resolve to the same profile.
    let mut cfg = config_with("model-a", "model-b");
    cfg.advisor.profile = "worker".into();
    match resolve(&cfg, "profile:worker") {
        AdvisorStart::Skipped(skip) => {
            assert_eq!(skip.code(), "same_as_worker");
        }
        AdvisorStart::Ready(_) => panic!("the provider id spelling must not fool the guard"),
    }
    // And the same for the model comparison.
    let cfg = config_with("model-a", "model-a");
    match resolve(&cfg, "profile:worker") {
        AdvisorStart::Skipped(skip) => {
            assert_eq!(skip.code(), "same_model_as_worker");
        }
        AdvisorStart::Ready(_) => panic!("the provider id spelling must not fool the guard"),
    }
}

#[test]
fn a_genuinely_different_model_is_still_accepted() {
    let cfg = config_with("model-a", "model-b");
    match resolve(&cfg, "worker") {
        AdvisorStart::Ready(advisor) => {
            assert_eq!(advisor.model(), "model-b", "the advisor runs its own model");
        }
        AdvisorStart::Skipped(skip) => panic!("a different model must be accepted: {skip:?}"),
    }
}

#[test]
fn an_advisor_that_is_off_is_not_a_self_review() {
    let mut cfg = config_with("model-a", "model-b");
    cfg.advisor.enabled = false;
    match resolve(&cfg, "worker") {
        AdvisorStart::Skipped(skip) => {
            assert_eq!(skip.code(), "not_configured");
            assert!(
                !skip.is_self_review(),
                "an advisor that is simply off is not a self-review"
            );
        }
        AdvisorStart::Ready(_) => panic!("a disabled advisor must not be built"),
    }
}

#[test]
fn the_worker_profile_is_the_global_one_whatever_the_caller_holds() {
    let cfg = config_with("model-a", "model-b");
    // Every spelling of the same worker resolves to the same profile.
    for spelling in ["worker", "profile:worker", ""] {
        assert_eq!(
            close_core::advisor::worker_profile_name(&cfg, spelling),
            "worker",
            "spelling {spelling:?} must resolve to the same profile"
        );
    }
    assert_eq!(
        close_core::advisor::worker_model_id(&cfg, "worker"),
        "model-a",
        "the worker model is the ACTIVE profile's model"
    );
}
