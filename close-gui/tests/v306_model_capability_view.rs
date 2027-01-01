//! v3.0.6 (model route): the capability VIEW — the mapping from what the probe
//! measured to the words the pane renders verbatim, and the shape it serializes
//! to. The words live in close-core so they are pinned in Rust, not in JS.
//!
//! What this file does NOT cover (and used to claim it did): the settings
//! PAYLOAD. That end is pinned by
//! `web_gui::settings_carry_the_capability_view`, which goes through
//! GET /api/settings.

use close_core::capability::{Capabilities, Verdict, WindowSource};
use close_gui::dto::CapabilityView;

#[test]
fn an_unprobed_endpoint_is_shown_as_unprobed() {
    let v = CapabilityView::from_caps(None);
    assert_eq!(v.state, "unprobed");
    assert!(!v.probed);
    assert!(v.summary.contains("unprobed"), "{}", v.summary);
    let json = serde_json::to_value(&v).unwrap();
    assert_eq!(json["state"], "unprobed");
    assert!(
        json["summary"].as_str().unwrap().contains("unprobed"),
        "the pane renders this string verbatim: {}",
        json["summary"]
    );
}

#[test]
fn a_measured_endpoint_is_shown_with_the_numbers_it_measured() {
    let caps = Capabilities {
        tools: Verdict::Yes,
        parallel_tools: Verdict::No,
        streaming: Verdict::Yes,
        reasoning: Verdict::Unknown,
        window: Some(128_000),
        window_source: WindowSource::Endpoint,
        probed: true,
        note: String::new(),
        at: 1,
    };
    let v = CapabilityView::from_caps(Some(&caps));
    assert_eq!(v.state, "probed");
    assert_eq!(v.tools, "yes");
    assert_eq!(v.parallel_tools, "no");
    assert_eq!(v.streaming, "yes");
    assert_eq!(v.window, Some(128_000));
    assert_eq!(v.window_source, "endpoint");
    assert!(v.summary.contains("Capability probe: probed"), "{}", v.summary);
    assert!(!v.summary.contains("unprobed"), "{}", v.summary);
}
