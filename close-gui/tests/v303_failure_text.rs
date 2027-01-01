//! v3.0.3 F3 (B-12) — the closing hint is chosen by TERMINAL STATE.
//!
//! Before this, app-tools.js had ONE fallback sentence for every abort:
//! "Retry once or switch models". A wall-clock timeout is the one case where neither
//! retrying nor switching models helps — the fix is to continue, or to raise
//! the limit. The four branches are exercised here by running the real function
//! out of the shipped file, not a copy of its text.

mod common;

use std::path::Path;

fn app_tools_js() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("app-tools.js"),
    )
    .expect("app-tools.js")
}

/// The two functions under test, sliced from the real source.
///
/// They are adjacent (failureLimitText, then failureSuggestion) and are followed
/// by outcomeAction, so the slice is exact — and if the layout moves, this test
/// says so instead of silently testing nothing.
fn functions() -> String {
    let js = app_tools_js();
    let start = js
        .find("function failureLimitText(secs)")
        .expect("failureLimitText must exist");
    let end = js
        .find("function outcomeAction(")
        .expect("outcomeAction must follow the suggestion helpers");
    assert!(start < end, "the helpers moved; fix this extractor");
    js[start..end].to_string()
}

fn call(terminal: &str, stage: &str, limit: Option<u64>) -> String {
    let limit = match limit {
        Some(v) => format!("{v}"),
        None => "null".to_string(),
    };
    let script = format!(
        "var __out = failureSuggestion({stage:?}, {terminal:?}, {limit});\nprint(__out);"
    );
    common::eval(&(functions() + "\n" + &script))
        .trim()
        .to_string()
}

#[test]
fn a_timeout_names_the_limit_that_was_hit_and_the_two_real_fixes() {
    let text = call("failed", "timeout", Some(3600));
    assert!(
        text.contains("The turn reached its time limit"),
        "the timeout must say what happened: {text}"
    );
    assert!(
        text.contains("(60 min)"),
        "the actual limit must appear in minutes: {text}"
    );
    assert!(text.contains("continue"), "it must offer the way forward: {text}");
    assert!(
        text.contains("Settings \u{2192} Safety"),
        "it must name where the limit lives: {text}"
    );
    assert!(
        !text.contains("switch models"),
        "a timeout must not suggest switching models: {text}"
    );
    // A sub-minute ceiling (the 5 s acceptance case) is stated in seconds
    // instead of lying with "0 min".
    let short = call("failed", "timeout", Some(5));
    assert!(short.contains("(5 s)"), "got: {short}");
}

#[test]
fn a_stop_says_stopped_and_nothing_else() {
    let text = call("cancelled", "", None);
    assert_eq!(text, "Stopped.");
    assert!(
        !text.contains("Retry"),
        "a stop is not a failure: {text}"
    );
}

#[test]
fn a_failure_names_its_reason_and_offers_a_retry() {
    let text = call("failed", "provider", None);
    assert!(text.starts_with("Failed: "), "got: {text}");
    assert!(
        text.contains("the model endpoint rejected this request"),
        "got: {text}"
    );
    assert!(text.contains("try again"), "got: {text}");
}

#[test]
fn any_other_terminal_keeps_the_original_sentence() {
    // The pre-3.0.3 text, character for character: this branch is "do not
    // change what was not broken".
    let text = call("done", "provider", None);
    assert_eq!(
        text,
        "The model endpoint rejected this request: check the key, model name and balance in Settings, or switch models and retry."
    );
}
