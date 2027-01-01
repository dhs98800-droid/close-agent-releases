//! v5.3.1 — judge-timeout fallback and approval summary tests.

use super::*;
use super::gate::{approval_summary, timeout_fallback_allows};

#[test]
fn timeout_fallback_only_relaxes_unclassified_in_danger() {
    // Table Allow is always final.
    assert!(timeout_fallback_allows(true, "dev_command", false));
    // Unclassified (the table has no opinion) in an explicit danger sandbox:
    // do not ask the user because the judge was slow.
    assert!(timeout_fallback_allows(false, "unclassified", true));
    // Unclassified in workspace mode still asks.
    assert!(!timeout_fallback_allows(false, "unclassified", false));
    // A real risk category never relaxes, even in danger.
    assert!(!timeout_fallback_allows(false, "risk_class", true));
    assert!(!timeout_fallback_allows(false, "injection", true));
}

#[test]
fn approval_summary_shows_the_command_not_raw_json() {
    let args = serde_json::json!({
        "command": "cd nucleus && git status 2>&1 | head -30",
        "justification": "Check git status to see pending work"
    });
    let raw = args.to_string();
    let summary = approval_summary("run_shell", &args, &raw);
    assert_eq!(summary, "cd nucleus && git status 2>&1 | head -30");
    assert!(!summary.contains("\"command\""), "raw JSON leaked: {summary}");
    // Long commands are bounded without mid-sentence JSON.
    let long = serde_json::json!({ "command": "x".repeat(400) });
    let s = approval_summary("run_shell", &long, &long.to_string());
    assert!(s.chars().count() <= 160, "len={}", s.chars().count());
    // Non-shell tools fall back to their arguments.
    let other = serde_json::json!({"path": "a.txt"});
    assert_eq!(approval_summary("read_file", &other, &other.to_string()), "{\"path\":\"a.txt\"}");
}
