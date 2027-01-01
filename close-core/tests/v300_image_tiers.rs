//! v3.0 R2-E: image generation fails in named rungs, and never pretends.
//!
//! Tier 1 (unconfigured) and the failure classifier are pure and pinned here.
//! Tiers 2 and 3 need a real endpoint and are verified against a local stub in
//! the live run, not in this file.

use close_core::config::ImageConfig;
use close_core::tools::generate_image::{classify_failure, probe};

#[test]
fn an_empty_config_is_not_configured() {
    let c = ImageConfig::default();
    assert!(!c.is_configured(), "an empty [image] section must not look ready");
}

#[test]
fn configuration_needs_both_an_endpoint_and_a_model() {
    let mut c = ImageConfig { base_url: "http://127.0.0.1:9/v1".into(), ..Default::default() };
    assert!(!c.is_configured(), "an endpoint without a model cannot be called");
    c.model = "img-1".into();
    assert!(c.is_configured());
}

#[test]
fn the_probe_refuses_to_call_an_unconfigured_endpoint() {
    let err = probe(&ImageConfig::default()).unwrap_err();
    assert!(err.contains("Not configured"), "{err}");
}

#[test]
fn the_default_size_is_square_and_a_set_size_wins() {
    let c = ImageConfig::default();
    assert_eq!(c.size_or_default(), "1024x1024");
    let c = ImageConfig { size: "1792x1024".into(), ..Default::default() };
    assert_eq!(c.size_or_default(), "1792x1024");
}

#[test]
fn every_failure_names_its_rung() {
    assert_eq!(classify_failure("image endpoint returned HTTP 401: nope"), "API key rejected");
    assert_eq!(classify_failure("image endpoint returned HTTP 404: no route"), "endpoint has no such API");
    assert_eq!(classify_failure("image endpoint returned non-JSON: eof"), "response is not an image");
    assert_eq!(classify_failure("image endpoint returned an empty picture"), "returned a 0-byte image");
    assert_eq!(classify_failure("request timed out"), "request timed out");
    assert_eq!(classify_failure("something else"), "endpoint error");
}
