//! v3.0.6 M5 — HOW WRONG IS THE BUDGET'S TOKEN MODEL?
//!
//! `context_budget::estimate_tokens` is a character-class rule (ASCII 4 chars,
//! CJK 1.5 chars, everything else 1 char per token). Every compaction decision is
//! made on it. Before replacing it with a real counter, this measures the
//! disagreement on REAL text from this repository:
//!
//! * the three assembled system prompts (the biggest fixed per-turn cost),
//! * the tool manual,
//! * a Rust source sample and a JSON log line (the shapes the module header
//!   admits are under-counted).
//!
//! Two references are used, and the test prints which one it used:
//!  * `tokenizer::estimate` — the in-repo calibrated estimator (documented ~6.5%
//!    mean absolute error against real BPE counts) — always available;
//!  * `tokenizer::count_exact` — a REAL byte-level BPE vocabulary, used when one
//!    is installed (`CLOSE_TOKENIZER_DIR`). That one is ground truth.
//!
//! Run with `-- --nocapture`: the table is the measurement, and the numbers are
//! also asserted, so a silent drift in either counter fails the build.

use close_core::agent::build_system_prompt_for_wire;
use close_core::config::AutonomyLevel;
use close_core::context_budget::estimate_tokens as budget_estimate;
use close_core::tokenizer;

const CODE_SAMPLE: &str = r#"
pub fn resolve(model: &str, base_url: &str, enabled: bool) -> Directive {
    let cap = capability_for_with(model, base_url, "");
    let effort = if enabled { user_effort.or(Some(ReasoningEffort::Medium)) } else { None };
    Directive { enabled, effort, wire: cap.wire, can_disable: cap.can_disable }
}
"#;

const LOG_SAMPLE: &str = r#"{"type":"tool_call_finished","task_id":"8f3c","call_id":"call-17","ok":false,"exit_code":101,"duration_ms":4213,"path":"close-core/src/tools/grep_files.rs"}"#;

const PROSE_SAMPLE: &str = "The context window is a budget. Compaction rewrites the transcript so the next request fits, and the decision to compact is made from an estimate of how many tokens the request will cost.";

const ZH_SAMPLE: &str = "\u{4e0a}\u{4e0b}\u{6587}\u{7a97}\u{53e3}\u{662f}\u{4e00}\u{4efd}\u{9884}\u{7b97}\u{3002}\u{538b}\u{7f29}\u{4f1a}\u{91cd}\u{5199}\u{5bf9}\u{8bdd}\u{8bb0}\u{5f55}\u{ff0c}\u{4f7f}\u{4e0b}\u{4e00}\u{6b21}\u{8bf7}\u{6c42}\u{4ecd}\u{7136}\u{88c5}\u{5f97}\u{4e0b}\u{ff1b}\u{662f}\u{5426}\u{538b}\u{7f29}\u{ff0c}\u{53d6}\u{51b3}\u{4e8e}\u{8fd9}\u{6b21}\u{8bf7}\u{6c42}\u{5927}\u{7ea6}\u{8981}\u{82b1}\u{591a}\u{5c11} token\u{3002}";

fn samples() -> Vec<(&'static str, String)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_str().expect("utf8");
    let mut out = Vec::new();
    for (wire, label) in [
        ("openai", "system prompt (openai)"),
        ("anthropic", "system prompt (anthropic)"),
        ("local", "system prompt (local)"),
    ] {
        out.push((label, build_system_prompt_for_wire(AutonomyLevel::Balanced, cwd, wire)));
    }
    out.push(("manual.md", include_str!("../manual.md").to_string()));
    out.push(("rust code sample", CODE_SAMPLE.to_string()));
    out.push(("json log line", LOG_SAMPLE.to_string()));
    out.push(("english prose", PROSE_SAMPLE.to_string()));
    out.push(("chinese prose", ZH_SAMPLE.to_string()));
    out
}

fn reference(text: &str) -> usize {
    if tokenizer::is_exact() {
        tokenizer::count_exact(text, "qwen3").unwrap_or_else(|| tokenizer::estimate(text))
    } else {
        tokenizer::estimate(text)
    }
}

fn error_pct(estimate: usize, reference: usize) -> f64 {
    if reference == 0 {
        return 0.0;
    }
    (estimate as f64 - reference as f64) * 100.0 / reference as f64
}

#[test]
fn the_budget_estimator_is_measured_against_a_real_counter() {
    let rows = samples();
    println!();
    println!("reference: {}", if tokenizer::is_exact() {
        "real BPE vocabulary (exact)"
    } else {
        "tokenizer::estimate (calibrated, ~6.5% MAE)"
    });
    println!("{:<28} {:>8} {:>8} {:>10}", "sample", "budget", "ref", "error %");
    let mut abs_sum = 0.0f64;
    let mut worst = 0.0f64;
    let mut worst_name = "";
    for (name, text) in &rows {
        let mine = budget_estimate(text);
        let want = reference(text);
        let e = error_pct(mine, want);
        println!("{:<28} {:>8} {:>8} {:>+10.1}", name, mine, want, e);
        abs_sum += e.abs();
        if e.abs() > worst {
            worst = e.abs();
            worst_name = name;
        }
    }
    let mae = abs_sum / rows.len() as f64;
    println!();
    println!("mean absolute error: {mae:.1}%   worst: {worst:.1}% ({worst_name})");

    // The bound is only meaningful against GROUND TRUTH. Without a vocabulary
    // the reference is itself a calibrated estimator, so a 20% disagreement
    // between two estimators says little — what it does say is printed above and
    // is why the exact counter is preferred whenever one is installed.
    if tokenizer::is_exact() {
        assert!(
            mae < 15.0,
            "the budget estimate is {mae:.1}% off the real BPE count on real text"
        );
    } else {
        println!("no vocabulary installed: the table compares TWO estimators, not an estimator to truth");
        assert!(
            mae < 40.0,
            "two estimators disagree by {mae:.1}%, which is a calibration bug"
        );
    }
    let code_ref = reference(CODE_SAMPLE);
    assert!(
        budget_estimate(CODE_SAMPLE) <= code_ref,
        "code must be under-counted by the budget model ({} vs {code_ref})",
        budget_estimate(CODE_SAMPLE)
    );
}

/// M5, the DECISION this file measured: the budget prefers the real vocabulary.
///
/// With a vocabulary installed the count must equal the BPE count exactly;
/// without one it must fall back to the documented estimate. Both branches run
/// in one binary, so the log shows which one this machine took.
#[test]
fn the_budget_counter_prefers_the_real_vocabulary() {
    let used = close_core::agent::count_tokens_for_budget(CODE_SAMPLE);
    let estimate = budget_estimate(CODE_SAMPLE);
    println!(
        "count_tokens_for_budget: exact={} used={} estimate={}",
        tokenizer::is_exact(),
        used,
        estimate
    );
    if tokenizer::is_exact() {
        let exact = tokenizer::count_exact(CODE_SAMPLE, "qwen3").expect("vocabulary");
        assert_eq!(used, exact, "with a vocabulary the budget must be EXACT");
        assert_ne!(used, estimate, "and it must not be the character estimate");
    } else {
        assert_eq!(
            used, estimate,
            "without a vocabulary the budget falls back to the documented estimate"
        );
    }
}
