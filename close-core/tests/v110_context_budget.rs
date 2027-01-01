//! v1.1 P0-3a acceptance — context budget thresholds and token estimation.
//!
//! Every test here pins a boundary the main loop will depend on. Loosening an
//! assertion is a policy change (the compaction trigger moves), not a test fix.
//!
//! Run with: `cargo test -p close-core --test v110_context_budget`

use close_core::context_budget::{estimate_tokens, pressure, remaining, Budget, Pressure};

fn budget(window: usize) -> Budget {
    Budget::new(window)
}

// ─────────────────────────────────────────────── pressure: 70% boundary ──

#[test]
fn exactly_seventy_percent_is_the_warn_boundary() {
    let b = budget(1000);
    // 70% - 1 token: still calm.
    assert_eq!(pressure(699, &b), Pressure::Calm);
    // Exactly 70%: the warn tier is inclusive ("at or above").
    assert_eq!(pressure(700, &b), Pressure::Warn);
    // 70% + 1: still warn, not promoted yet.
    assert_eq!(pressure(701, &b), Pressure::Warn);
}

#[test]
fn exactly_eighty_five_percent_is_the_compact_boundary() {
    let b = budget(1000);
    assert_eq!(pressure(849, &b), Pressure::Warn);
    assert_eq!(pressure(850, &b), Pressure::Compact);
    assert_eq!(pressure(851, &b), Pressure::Compact);
}

#[test]
fn exactly_ninety_five_percent_is_the_reset_boundary() {
    let b = budget(1000);
    assert_eq!(pressure(949, &b), Pressure::Compact);
    assert_eq!(pressure(950, &b), Pressure::Reset);
    assert_eq!(pressure(951, &b), Pressure::Reset);
}

#[test]
fn thresholds_are_integer_exact_on_a_window_that_does_not_divide_by_100() {
    // 70% of 999 is 699.3: 699 must stay calm, 700 must warn. This catches an
    // implementation that pre-divides (`window / 100 * 70 == 630` would fire
    // far too early) as well as one that compares floats at the boundary.
    let b = budget(999);
    assert_eq!(pressure(699, &b), Pressure::Calm);
    assert_eq!(pressure(700, &b), Pressure::Warn);
    // 85% of 999 is 849.15.
    assert_eq!(pressure(849, &b), Pressure::Warn);
    assert_eq!(pressure(850, &b), Pressure::Compact);
    // 95% of 999 is 949.05.
    assert_eq!(pressure(949, &b), Pressure::Compact);
    assert_eq!(pressure(950, &b), Pressure::Reset);
}

#[test]
fn large_windows_keep_exact_percentages() {
    // Multiplies of 1e9 would overflow a 32-bit `usize` when scaled by 100.
    let b = budget(1_000_000_000);
    assert_eq!(pressure(699_999_999, &b), Pressure::Calm);
    assert_eq!(pressure(700_000_000, &b), Pressure::Warn);
    assert_eq!(pressure(850_000_000, &b), Pressure::Compact);
    assert_eq!(pressure(950_000_000, &b), Pressure::Reset);
}

#[test]
fn pressure_never_decreases_as_usage_grows() {
    // A tier that can flip back to a calmer level would make the loop compact
    // twice or reset early; the classification must be monotone in `used`.
    let b = budget(100);
    let mut prev = Pressure::Calm;
    for used in 0..=200usize {
        let p = pressure(used, &b);
        assert!(
            p >= prev,
            "pressure went backwards at {used}: {prev:?} -> {p:?}"
        );
        prev = p;
    }
    assert_eq!(prev, Pressure::Reset);
}

// ────────────────────────────────────────── pressure: degenerate inputs ──

#[test]
fn a_zero_window_is_calm_and_never_panics() {
    let b = budget(0);
    for used in [0usize, 1, 7, 100, usize::MAX] {
        assert_eq!(pressure(used, &b), Pressure::Calm, "used={used}");
        assert_eq!(remaining(used, &b), 0, "used={used}");
    }
}

#[test]
fn used_beyond_the_window_is_reset_not_an_underflow() {
    let b = budget(1000);
    assert_eq!(pressure(1001, &b), Pressure::Reset);
    assert_eq!(pressure(usize::MAX, &b), Pressure::Reset);
    // 0, never `window - used` wrapped to ~1.8e19.
    assert_eq!(remaining(1001, &b), 0);
    assert_eq!(remaining(usize::MAX, &b), 0);
}

#[test]
fn extreme_values_do_not_overflow() {
    // used == window at the very top of `usize`: full, so Reset, and remaining
    // is 0. A `used * 100` in plain `usize` would wrap here and could report
    // Calm on a full window.
    let max = budget(usize::MAX);
    assert_eq!(pressure(usize::MAX, &max), Pressure::Reset);
    assert_eq!(remaining(usize::MAX, &max), 0);
    // A near-empty load against a maximal window must not wrap into a false
    // alert.
    assert_eq!(pressure(0, &max), Pressure::Calm);
    assert_eq!(pressure(1, &max), Pressure::Calm);
    assert_eq!(pressure(usize::MAX - 1, &max), Pressure::Reset);
    // Half of a maximal window is 50%, not 95%.
    let half = budget(usize::MAX / 2);
    assert_eq!(pressure(usize::MAX / 2, &half), Pressure::Reset);
    assert_eq!(pressure(usize::MAX / 4, &half), Pressure::Calm);
}

// ──────────────────────────────────────────────────────── remaining ──

#[test]
fn remaining_is_window_minus_used() {
    let b = budget(1000);
    assert_eq!(b.window(), 1000);
    assert_eq!(remaining(0, &b), 1000);
    assert_eq!(remaining(250, &b), 750);
    assert_eq!(remaining(699, &b), 301);
    // Exactly full is 0, not one token of headroom.
    assert_eq!(remaining(1000, &b), 0);
}

// ───────────────────────────────────────────── estimate_tokens: model ──

#[test]
fn estimate_ascii_is_four_characters_per_token() {
    assert_eq!(estimate_tokens(""), 0);
    // Ceiling, never floor: a partial token still costs a whole token.
    assert_eq!(estimate_tokens("a"), 1);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens(&"a".repeat(4000)), 1000);
    assert_eq!(estimate_tokens(&"a".repeat(4001)), 1001);
}

#[test]
fn estimate_cjk_is_one_and_a_half_characters_per_token() {
    // ceil(2/3) = 1, ceil(4/3) = 2, ceil(6/3) = 2, ceil(8/3) = 3.
    assert_eq!(estimate_tokens("\u{4e2d}"), 1);
    assert_eq!(estimate_tokens("\u{4e2d}\u{6587}"), 2);
    assert_eq!(estimate_tokens("\u{4e2d}\u{6587}\u{6d4b}"), 2);
    assert_eq!(estimate_tokens("\u{4e2d}\u{6587}\u{6d4b}\u{8bd5}"), 3);
    assert_eq!(estimate_tokens(&"\u{4e2d}".repeat(1500)), 1000);
    assert_eq!(estimate_tokens(&"\u{4e2d}".repeat(3000)), 2000);
    // Kana and Hangul ride the same bucket as ideographs.
    assert_eq!(estimate_tokens(&"\u{3042}".repeat(300)), 200);
    assert_eq!(estimate_tokens(&"\u{d55c}".repeat(300)), 200);
}

#[test]
fn estimate_mixed_text_accumulates_per_class() {
    // 400 ASCII (100 tokens) + 300 CJK (200 tokens) = 300. A "sum chars, divide
    // by 4" model would say 175; a per-character ceiling would say 700.
    let mixed = format!("{}{}", "a".repeat(400), "\u{4e2d}".repeat(300));
    assert_eq!(estimate_tokens(&mixed), 300);
    // Counting is by class, so the order of the runs cannot matter.
    let flipped = format!("{}{}", "\u{4e2d}".repeat(300), "a".repeat(400));
    assert_eq!(estimate_tokens(&flipped), 300);

    // Ceilings are per class, not merged across the boundary: 3 ASCII + 1 CJK
    // is 1 + 1 = 2, whereas (3+1)/4 would be 1.
    assert_eq!(estimate_tokens("aaa\u{4e2d}"), 2);
}

#[test]
fn estimate_is_monotonic_and_finite_at_one_hundred_thousand_chars() {
    // ASCII + CJK + a non-CJK/non-ASCII catch-all character, cycled.
    let seed = "The budget \u{4e0a}\u{4e0b}\u{6587} * 1.5 approx tokens \u{1f642} ";
    let long: String = seed.chars().cycle().take(100_000).collect();
    assert_eq!(long.chars().count(), 100_000);

    let est = estimate_tokens(&long);
    assert!(est > 0, "a 100k-char string cannot cost zero tokens");
    // No bucket charges more than one token per character, so the estimate is
    // bounded — this is the "finite" half of the requirement.
    assert!(
        est <= 100_000,
        "estimate {est} exceeds one token per character"
    );

    // Growing the text never lowers the estimate (prefix lengths, so the
    // character boundary is exact).
    let mut prev = 0usize;
    for n in [0usize, 1, 4, 97, 10_000, 50_000, 99_999, 100_000] {
        let prefix: String = long.chars().take(n).collect();
        let e = estimate_tokens(&prefix);
        assert!(e >= prev, "estimate fell from {prev} to {e} at {n} chars");
        assert!(e <= n, "estimate {e} exceeds the {n} characters it saw");
        prev = e;
    }
    assert!(prev > 0);
}

#[test]
fn estimate_charges_unknown_scripts_one_token_per_character() {
    // Emoji, accented Latin and fullwidth punctuation are not "dense script";
    // charging them one token each is the honest (not optimistic) choice.
    assert_eq!(estimate_tokens("🙂"), 1);
    assert_eq!(estimate_tokens("🙂🙂"), 2);
    assert_eq!(estimate_tokens("é"), 1);
    assert_eq!(estimate_tokens("\u{ff0c}"), 1);
}
