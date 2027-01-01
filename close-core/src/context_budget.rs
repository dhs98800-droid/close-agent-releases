//! v1.1 P0-3a — context budget and pressure thresholds (pure functions).
//!
//! ## Why
//!
//! The ReAct loop appends to one transcript forever: each turn adds the user
//! text, the model's reasoning, its tool calls and the tool results, and nothing
//! measures how close that transcript is to the model's context window. Long
//! tasks therefore degrade silently instead of failing loudly — quality drops,
//! or the provider rejects the whole request at the very end of the work. the reference implementation
//! handles this with three levels: keep going, compact the transcript, start a
//! fresh window. This module is only the decision layer for that policy: given
//! "tokens used" and a window size, it answers "how much room is left".
//!
//! Deliberately side-effect free: no clock, no environment, no filesystem, no
//! globals, no interior mutability. Two calls with the same arguments return the
//! same value on every machine, so the policy is unit-testable and the main loop
//! can wire it in later without behavioural surprises. Wiring (when to actually
//! summarise a turn, what to keep) is NOT here on purpose.
//!
//! ## Token estimation is an OPTIMISTIC estimate, not an upper bound
//!
//! `estimate_tokens` is a cheap character-class model, not the BPE counter in
//! `crate::tokenizer`:
//!
//! * ASCII: 4 characters per token, ceiling per class run.
//! * CJK (ideographs, kana, Hangul): 1.5 characters per token — 2 tokens per
//!   3 characters, ceiling.
//! * Everything else (accented Latin, Cyrillic, fullwidth punctuation, emoji):
//!   1 character per token.
//!
//! Mixed text counts each class separately and sums the per-class ceilings, so
//! "400 ASCII + 300 CJK" costs `100 + 200`, not `700 / 4`.
//!
//! This is an OPTIMISTIC (low) estimate — it is NOT a conservative upper bound.
//! Measured against real BPE counts: English prose really is close to 4
//! chars/token, but code, JSON, paths and punctuation-dense logs run nearer 3,
//! so those are under-counted by ~25%; rare CJK characters cost a full token
//! each instead of two thirds; and a newline usually costs a full token while
//! this model charges it as a quarter of one. The true count can therefore
//! exceed the estimate by 10-30% on code/log-heavy transcripts and by a few
//! percent on prose — it is never safely *below* the truth. Consequences for
//! callers:
//!
//! * a transcript estimated at 70% may already be past 80% of the real window,
//!   so treat `Pressure::Warn` as "start trimming", not "plenty of time";
//! * `Pressure::Reset` means the window genuinely has no room left;
//! * when an exact vocabulary is installed, prefer
//!   `crate::tokenizer::count_active` and feed that number in here instead.

/// Percentage of the window that starts warning the caller.
const WARN_PCT: usize = 70;
/// Percentage of the window at which the transcript should be compacted.
const COMPACT_PCT: usize = 85;
/// Percentage of the window at which the context is effectively full.
const RESET_PCT: usize = 95;

/// A context window to budget against, in tokens.
///
/// `window == 0` means "not configured" (older sessions, a provider without a
/// declared limit): `pressure` reports `Pressure::Calm` instead of dividing
/// by it or claiming the context is full, and `remaining` reports `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    window: usize,
    /// Tokens that CANNOT be reclaimed: the system prompt, the tool schemas and
    /// the wrap-up reserve. A window is only usable to the extent it exceeds
    /// this floor, and a window that does not exceed it cannot serve a turn at
    /// all — no amount of compaction shrinks a system prompt.
    floor: usize,
}

impl Budget {
    /// A budget over `window` tokens with no floor. Zero is tolerated.
    pub const fn new(window: usize) -> Self {
        Self { window, floor: 0 }
    }

    /// A budget that knows what cannot be compressed away.
    pub const fn with_floor(window: usize, floor: usize) -> Self {
        Self { window, floor }
    }

    /// The configured window, in tokens.
    pub const fn window(&self) -> usize {
        self.window
    }

    /// The part of the window no compaction can reach.
    pub const fn floor(&self) -> usize {
        self.floor
    }

    /// The room compaction can actually reclaim: window minus floor.
    pub fn usable(&self) -> usize {
        self.window.saturating_sub(self.floor)
    }

    /// Whether a request can physically fit at all.
    ///
    /// True when the floor is smaller than the window. `window == 0` (not
    /// configured) is NOT a failure: there is no budget to violate.
    pub fn floor_fits(&self) -> bool {
        self.window == 0 || self.floor < self.window
    }
}

/// How much room is left, as a coarse policy level.
///
/// The variants are ordered by severity (`Calm < Warn < Compact < Reset`), so a
/// caller can write `if p >= Pressure::Compact { ... }` instead of matching all
/// four arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    /// Below 70%: keep appending.
    Calm,
    /// At or above 70%: surface it, and prefer trimming tool output.
    Warn,
    /// At or above 85%: compact — summarise the older turns.
    Compact,
    /// At or above 95%: out of room — start a fresh context window.
    Reset,
}

/// The three thresholds as DATA, so a run can use its own.
///
/// v3.0.6: the three constants below used to be the only answer. They are still
/// the DEFAULT (`Thresholds::default()`), but a run may now carry its own — the
/// window of a 32k local model and a 200k cloud model do not fail the same way,
/// and a user who watched a turn die at 100% may want to compact at 70%.
///
/// `Thresholds::valid` is the fence: percentages are 1..=100 and strictly
/// increasing. An invalid set is REFUSED (the caller falls back to the default),
/// never clamped into something that silently means a different policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub warn: usize,
    pub compact: usize,
    pub reset: usize,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self { warn: WARN_PCT, compact: COMPACT_PCT, reset: RESET_PCT }
    }
}

impl Thresholds {
    /// A set that can be applied: three percentages in 1..=100, each strictly
    /// above the previous one. Anything else is a configuration mistake and the
    /// caller keeps the default (fail-safe: compaction still happens).
    pub fn valid(&self) -> bool {
        let in_range = |v: usize| (1..=100).contains(&v);
        in_range(self.warn)
            && in_range(self.compact)
            && in_range(self.reset)
            && self.warn < self.compact
            && self.compact < self.reset
    }

    /// These thresholds if they are valid, else the documented defaults.
    pub fn or_default(self) -> Self {
        if self.valid() {
            self
        } else {
            Self::default()
        }
    }
}

/// v3.0.6 — the CONSERVATIVE correction to the optimistic estimate.
///
/// `estimate_tokens` under-counts code, JSON and punctuation-dense logs by about
/// a quarter (see the module header). Under-counting is the wrong direction for
/// a budget: it means the loop believes it has room it does not have, so it
/// compacts late — or not at all — and the provider rejects the request at 100%.
///
/// This applies a 25% margin upward, rounding UP, so a 400-token estimate is
/// treated as 500. It is the number the BUDGET DECISION uses; the raw estimate
/// stays available (and unchanged) for anything that wants the optimistic figure.
pub fn with_margin(estimated: usize) -> usize {
    // ceil(n * 5 / 4) without overflowing: n/4 + (n%4 != 0) is the ceiling, and
    // the multiplication is done as `n + n/4` with saturating adds.
    estimated.saturating_add(ceil_div(estimated, 4))
}

/// Whether `used` is at or above `pct` percent of `window`.
///
/// Computed in `u128`: `used as u128 * 100` cannot overflow for any `usize`,
/// including `usize::MAX` on 64-bit, so the comparison stays exact at every
/// input instead of wrapping or being clamped by saturating arithmetic. Integer
/// only — no float rounding at the boundary.
fn at_least(used: usize, window: usize, pct: usize) -> bool {
    (used as u128) * 100 >= (window as u128) * (pct as u128)
}

/// Classify `used` tokens against `budget`.
///
/// Boundaries are inclusive: exactly 70% is already `Pressure::Warn` (the
/// levels read "at or above"). A zero window has no policy and returns
/// `Pressure::Calm` for every input; `used > window` returns
/// `Pressure::Reset` rather than panicking.
pub fn pressure(used: usize, budget: &Budget) -> Pressure {
    pressure_with(used, budget, &Thresholds::default())
}

/// [`pressure`] with an explicit threshold set.
///
/// An invalid set is answered with the default rather than by clamping, so a
/// typo can never mean "compact at 3%" or "never warn".
pub fn pressure_with(used: usize, budget: &Budget, thresholds: &Thresholds) -> Pressure {
    let t = thresholds.or_default();
    let window = budget.window;
    if window == 0 {
        return Pressure::Calm;
    }
    // A floor that already fills the window means nothing can be sent, whatever
    // `used` says. Reporting Calm here is how the loop kept trying.
    if !budget.floor_fits() {
        return Pressure::Reset;
    }
    if at_least(used, window, t.reset) {
        Pressure::Reset
    } else if at_least(used, window, t.compact) {
        Pressure::Compact
    } else if at_least(used, window, t.warn) {
        Pressure::Warn
    } else {
        Pressure::Calm
    }
}

/// Tokens still available before the window is full.
///
/// Saturating: `used >= window` (including `window == 0`) returns `0` instead
/// of underflowing to a huge `usize`.
pub fn remaining(used: usize, budget: &Budget) -> usize {
    budget.window.saturating_sub(used.max(budget.floor))
}

/// Ceiling division for a non-zero divisor.
fn ceil_div(n: usize, d: usize) -> usize {
    n / d + usize::from(n % d != 0)
}

/// Characters this model treats as "dense script" (~1.5 chars/token).
///
/// Ranges follow the published pre-tokenizer's CJK split: radicals, kana,
/// unified ideographs and their extensions, CJK punctuation, compatibility
/// ideographs, Hangul. Fullwidth forms (`U+FF00..=U+FFEF`) are deliberately NOT
/// included: they cost about one token each, which is what the catch-all bucket
/// charges, and putting them here would under-count them.
fn is_cjk(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x2E80..=0x9FFF      // radicals, kana, ideographs, CJK punctuation
        | 0xAC00..=0xD7AF    // Hangul syllables
        | 0xF900..=0xFAFF    // compatibility ideographs
        | 0x20000..=0x2FA1F  // extension B..F, compatibility supplement
    )
}

/// Estimate the token count of `text` from its character classes.
///
/// Three buckets, each rounded up separately, then summed: ASCII at 4 chars per
/// token, CJK at 2 tokens per 3 chars, everything else at 1 char per token.
///
/// See the module header: this is an OPTIMISTIC estimate. Empty input is `0`;
/// every non-empty input is at least `1`, and no input ever estimates more than
/// one token per character (so the result is bounded by `text.chars().count()`).
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii = 0usize;
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else if is_cjk(ch) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    let ascii_tokens = ceil_div(ascii, 4);
    // 2 tokens per 3 characters, rounded up: `ceil(cjk * 2 / 3)`.
    let cjk_tokens = ceil_div(cjk.saturating_mul(2), 3);
    ascii_tokens
        .saturating_add(cjk_tokens)
        .saturating_add(other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_costs_nothing_and_one_char_costs_one() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("\u{4e2d}"), 1);
        assert_eq!(estimate_tokens("🙂"), 1);
    }

    #[test]
    fn a_zero_window_is_calm_inside_the_module_too() {
        assert_eq!(pressure(usize::MAX, &Budget::new(0)), Pressure::Calm);
        assert_eq!(remaining(5, &Budget::new(0)), 0);
        assert_eq!(Budget::new(4096).window(), 4096);
    }
}
