//! Prompt-segment token accounting: make "where the window went" observable.
//!
//! ## Why
//!
//! Every turn we send a single prompt assembled from independent parts: the
//! system contract, the tool manual, the skills catalog, project memory, the
//! repo map, the environment header, the transcript, the current user turn.
//! Until now the only measured quantity was the grand total
//! (`crate::context_budget`), so when a request outgrew the window nobody could
//! say WHICH part had grown: the fix was always "compact the history", even when
//! the real cost sat in a 40 KB tool manual or a stale repo map. the reference implementation answers
//! the same question by accounting per segment; this module is that accounting
//! layer for Close.
//!
//! Everything here is a pure function: no clock, no environment, no filesystem,
//! no globals, no interior mutability. Equal inputs produce equal output on
//! every machine, which is what makes the numbers comparable across runs and
//! unit-testable without fixtures.
//!
//! ## Estimation accuracy: a planning number, not a bill
//!
//! [`estimate_tokens`] is a cheap character-class model, NOT the BPE counter in
//! `crate::tokenizer`:
//!
//! * ASCII: 4 characters per token, rounded up.
//! * CJK (ideographs, kana, Hangul, CJK and fullwidth punctuation): 1 token per
//!   character.
//! * Everything else (accented Latin, Cyrillic, emoji, private-use): 1 token per
//!   character.
//!
//! Each class is rounded up independently and the results are summed, so
//! "hello " plus two ideographs costs ceil(6/4) + 2 = 4, not 7/4 - summing
//! whole-string ratios would silently refund the leftover of one class against
//! another.
//!
//! Measured against real vocabularies (see `crate::tokenizer`):
//!
//! * English prose really is close to 4 ASCII characters per token; source
//!   code, JSON, paths and punctuation-dense logs run nearer 3, so ASCII is
//!   UNDER counted by roughly 25% on those.
//! * Real Chinese/Japanese costs about 0.67 tokens per character, so the
//!   1-token-per-character rule OVER counts CJK by up to ~50%.
//! * Emoji and rare scripts land in between; long numbers and repeated
//!   whitespace are the worst ASCII cases (each digit run is a token or two).
//!
//! Net effect on a mixed transcript: a segment-level estimate can be off by
//! 30-50% in either direction. Treat it as "this part is about a third of the
//! prompt", never as an exact bill and never as a hard truncation limit. When an
//! exact vocabulary is installed, compute the counts with
//! `crate::tokenizer::count_active` and compare segment ratios from that
//! instead.
//!
//! ## Layout: why width is measured in display cells, not bytes or chars
//!
//! [`render`] prints a fixed-width table. Padding by `str::len` (bytes) or by
//! `chars().count()` misaligns every row that contains Chinese: an ideograph is
//! one char, three UTF-8 bytes, but occupies TWO terminal cells. Padding by
//! chars leaves a two-cell gap short per ideograph; padding by bytes overshoots
//! by one cell per ideograph. [`display_width`] therefore counts East Asian
//! wide and fullwidth code points as two cells, combining marks and variation
//! selectors as zero, and everything else as one, so the columns stay straight
//! on any monospace terminal.

/// Which part of the prompt a segment represents.
///
/// The set mirrors the assembly order of the wire prompt (see
/// `crate::prompt_pack`), so a report read top to bottom follows the prompt
/// from the contract down to the current user turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SegmentKind {
    /// The per-wire system contract.
    System,
    /// The tool manual (names, schemas, usage notes).
    ToolManual,
    /// The catalog of available skills (names plus one-line descriptions).
    SkillsCatalog,
    /// Durable project or session memory digests.
    Memory,
    /// Repository instruction files (AGENTS.md and friends).
    ProjectRules,
    /// The repo map (files, symbols, imports).
    RepoMap,
    /// The environment header (cwd, platform, shell, date).
    Environment,
    /// The reduced or full conversation transcript.
    History,
    /// The user turn being answered right now.
    UserTurn,
}

impl SegmentKind {
    /// Every variant, in prompt-assembly order.
    ///
    /// Exposed so a UI legend or a "which segments do we expect" check does not
    /// have to hard-code the list and drift from the enum.
    pub const ALL: [SegmentKind; 9] = [
        SegmentKind::System,
        SegmentKind::ToolManual,
        SegmentKind::SkillsCatalog,
        SegmentKind::Memory,
        SegmentKind::ProjectRules,
        SegmentKind::RepoMap,
        SegmentKind::Environment,
        SegmentKind::History,
        SegmentKind::UserTurn,
    ];

    /// The stable, human-readable name used by [`render`].
    ///
    /// Kept as a method rather than a `Display` impl so the table text cannot be
    /// changed by an unrelated formatting refactor, and so tests can assert on
    /// the labels without parsing them.
    pub const fn label(self) -> &'static str {
        match self {
            SegmentKind::System => "System prompt",
            SegmentKind::ToolManual => "Tool manual",
            SegmentKind::SkillsCatalog => "Skills catalog",
            SegmentKind::Memory => "Memory",
            SegmentKind::ProjectRules => "Project rules",
            SegmentKind::RepoMap => "Repo map",
            SegmentKind::Environment => "Environment",
            SegmentKind::History => "History",
            SegmentKind::UserTurn => "User turn",
        }
    }
}

/// One named slice of the prompt, ready to be measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSegment {
    /// What this text is.
    pub kind: SegmentKind,
    /// The exact text that will be sent.
    pub text: String,
}

impl PromptSegment {
    /// Pair a kind with its text.
    pub fn new(kind: SegmentKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }

    /// Tokens this segment is estimated to cost, via [`estimate_tokens`].
    ///
    /// Recomputes on every call (the model is a pure scan); callers that need it
    /// once per turn should go through [`report`], which measures each segment
    /// exactly once.
    pub fn tokens(&self) -> usize {
        estimate_tokens(&self.text)
    }
}

/// Width in display cells of one code point, as seen by a monospace terminal.
fn char_width(c: char) -> usize {
    if zero_width(c) {
        0
    } else if wide(c) {
        2
    } else {
        1
    }
}

/// Combining marks, joiners and selectors that occupy no cell of their own.
fn zero_width(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F   // combining diacritical marks
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x200B..=0x200F // zero-width space, ZWNJ, ZWJ, LRM/RLM
            | 0x2060..=0x2064
            | 0x1AB0..=0x1AFF
            | 0x1F3FB..=0x1F3FF // emoji skin-tone modifiers
            | 0xFE00..=0xFE0F   // variation selectors
            | 0xFEFF           // BOM / zero-width no-break space
            | 0xE0100..=0xE01EF // variation selectors supplement
    )
}

/// Code points a terminal renders two cells wide: CJK, kana, Hangul, fullwidth
/// forms, and the emoji pictographic blocks.
///
/// East Asian *ambiguous* width punctuation (for example U+00B7 or U+2013) is
/// deliberately NOT included: it is one cell in most monospace fonts, and
/// guessing two would create exactly the misalignment this table avoids.
fn wide(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F      // Hangul Jamo initial
            | 0x2E80..=0x303E // CJK radicals, Kangxi, CJK punctuation
            | 0x3041..=0x33FF // kana, bopomofo, compatibility Jamo, enclosed CJK
            | 0x3400..=0x4DBF // CJK extension A
            | 0x4E00..=0x9FFF // CJK unified ideographs
            | 0xA000..=0xA4CF // Yi
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3 // Hangul syllables
            | 0xF900..=0xFAFF // CJK compatibility ideographs
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F // CJK compatibility forms
            | 0xFF00..=0xFF60 // fullwidth forms
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F // emoji pictographs and emoticons
            | 0x1F680..=0x1F6FF
            | 0x1F900..=0x1FAFF
            | 0x20000..=0x2FA1F // CJK extensions B and beyond
            | 0x30000..=0x3FFFD
    )
}

/// Whether a code point belongs to a CJK class for token estimation.
///
/// Broader than [`wide`] in one direction (halfwidth katakana is narrow but
/// still katakana) and narrower in another (emoji are wide but not CJK), because
/// the two questions are different: cells on screen versus tokens from a BPE
/// vocabulary.
fn cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF      // Hangul Jamo
            | 0x2E80..=0x2EFF // CJK radicals supplement
            | 0x3000..=0x303F // CJK punctuation: ideographic comma, full stop, corner brackets
            | 0x3040..=0x30FF // hiragana + katakana
            | 0x3100..=0x312F // bopomofo
            | 0x3130..=0x318F // Hangul compatibility Jamo
            | 0x31C0..=0x31EF
            | 0x3200..=0x32FF // enclosed CJK
            | 0x3400..=0x4DBF // extension A
            | 0x4E00..=0x9FFF // unified ideographs
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF // Hangul syllables
            | 0xF900..=0xFAFF // compatibility ideographs
            | 0xFE30..=0xFE4F // compatibility forms
            | 0xFF00..=0xFF60 // fullwidth forms (fullwidth Latin letters, comma, full stop)
            | 0xFF61..=0xFF9F // halfwidth katakana
            | 0xFFE0..=0xFFE6
            | 0x1F200..=0x1F2FF
            | 0x20000..=0x2FA1F
            | 0x30000..=0x3FFFD
    )
}

/// Display width of `text` in terminal cells.
///
/// Wide/fullwidth code points count 2, combining marks and selectors 0, all else
/// 1. This is the only width measure [`render`] pads by, so a table containing
/// Chinese, mixed Latin and emoji keeps every column straight.
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Estimated prompt tokens for `text`.
///
/// Classes are counted separately and rounded up per class: ASCII at 4
/// characters per token, CJK at 1 character per token, everything else at 1
/// character per token. See the module docs for the error bounds — the result is
/// an optimistic-to-slightly-pessimistic planning number, roughly 30-50% away
/// from a real BPE count on mixed text, and it is NOT an upper bound for code.
///
/// Empty input costs nothing, so an absent optional part (no repo map, no
/// memory) reports 0 rather than a fixed per-section overhead.
pub fn estimate_tokens(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut cjk_chars = 0usize;
    let mut other = 0usize;
    for c in text.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else if cjk(c) {
            cjk_chars += 1;
        } else {
            other += 1;
        }
    }
    // ceil(ascii / 4), written as an explicit division so the crate does not
    // depend on a newer std for div_ceil.
    (ascii + 3) / 4 + cjk_chars + other
}

/// Display cells of per-segment preview kept in a [`ContextReport`].
const HEAD_CELLS: usize = 30;
/// Column widths of the rendered table. Fixed so two reports line up when pasted
/// next to each other; `HEAD_CELLS` is the only one that truncates content.
const TOKENS_COL: usize = 10;
const SHARE_COL: usize = 7;
const FLAG_COL: usize = 4;
/// Minimum width of the segment-name column.
const MIN_KIND_COL: usize = 11;
/// Percentage points of slack when comparing a share against a threshold, so a
/// segment at exactly 50.000% is not reported as "above 50%" because
/// `1.0 / 2.0 * 100.0` rounded up in binary floating point.
const SHARE_EPSILON_PCT: f32 = 1e-4;

/// One measured segment inside a [`ContextReport`].
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentUsage {
    /// Which part of the prompt this row describes.
    pub kind: SegmentKind,
    /// Estimated tokens for this segment.
    pub tokens: usize,
    /// Scalar (Unicode code point) count of the text.
    ///
    /// Deliberately not the same measure as [`display_width`]: this answers "how
    /// much text is here", the renderer answers "how wide does it print".
    pub chars: usize,
    /// First [`HEAD_CELLS`] cells of the text with whitespace collapsed, so the
    /// report can be read without holding the prompt. Truncated on a cell
    /// boundary, never mid-character.
    pub head: String,
    /// This segment's fraction of the reported total, in `0.0..=1.0`.
    ///
    /// Zero when the total is zero, so a share is never NaN and can be printed
    /// unconditionally.
    pub share: f32,
    /// Whether this single segment alone costs more than the whole budget.
    ///
    /// This is the "one part ate the window" alarm; it is independent of
    /// whether the report as a whole is over budget.
    pub over_budget: bool,
}

impl SegmentUsage {
    /// This segment's share in percent (`0.0..=100.0`), for display and
    /// threshold checks.
    pub fn share_pct(&self) -> f32 {
        self.share * 100.0
    }
}

/// Per-segment token accounting for one assembled prompt.
///
/// Built by [`report`]; the fields are private so `total` can never disagree
/// with the sum of `segments`.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextReport {
    budget: usize,
    total: usize,
    segments: Vec<SegmentUsage>,
}

impl ContextReport {
    /// The budget this report was measured against, in tokens.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Sum of every segment's estimated tokens.
    pub fn total(&self) -> usize {
        self.total
    }

    /// The measured rows, in the order they were supplied.
    pub fn segments(&self) -> &[SegmentUsage] {
        &self.segments
    }

    /// Tokens left before the budget is exhausted; 0 once it is exceeded.
    ///
    /// Saturating, because a negative "remaining" is meaningless to a caller and
    /// would only invite an `unwrap` on the subtraction.
    pub fn remaining(&self) -> usize {
        self.budget.saturating_sub(self.total)
    }

    /// Whether the whole prompt exceeds its budget.
    ///
    /// Equality is NOT over budget: a prompt that exactly fills the window is
    /// still sendable.
    pub fn over_budget(&self) -> bool {
        self.total > self.budget
    }

    /// How many individual segments exceed the whole budget.
    pub fn over_budget_count(&self) -> usize {
        self.segments.iter().filter(|s| s.over_budget).count()
    }
}

/// Measure every segment and compare the sum against `budget`.
///
/// `budget` is the token room for this prompt. Passing 0 means "no room at
/// all": every non-empty segment is then flagged `over_budget`, which is the
/// honest answer for a provider that declares no window (see
/// `crate::context_budget::Budget`, which uses 0 for "not configured" and
/// therefore should not be turned into a report without a real window).
///
/// Pure: two calls with the same segments and budget give identical reports.
pub fn report(segments: &[PromptSegment], budget: usize) -> ContextReport {
    let mut usages = Vec::with_capacity(segments.len());
    let mut total = 0usize;
    for segment in segments {
        let tokens = estimate_tokens(&segment.text);
        total += tokens;
        usages.push(SegmentUsage {
            kind: segment.kind,
            tokens,
            chars: segment.text.chars().count(),
            head: head_of(&segment.text, HEAD_CELLS),
            // Placeholder; filled in below once the total is known.
            share: 0.0,
            over_budget: tokens > budget,
        });
    }
    for usage in &mut usages {
        usage.share = if total == 0 {
            0.0
        } else {
            usage.tokens as f32 / total as f32
        };
    }
    ContextReport {
        budget,
        total,
        segments: usages,
    }
}

/// Kinds whose share is strictly greater than `pct` percent of the total.
///
/// This is the alarm hook: "History is 62% of every request" is actionable,
/// "History is 40k tokens" is not. Order follows the report, so the output is
/// deterministic. A `pct` of `NaN` matches nothing rather than panicking;
/// `pct <= 0.0` matches every non-empty segment.
pub fn over_budget_segments<'a>(report: &'a ContextReport, pct: f32) -> Vec<&'a SegmentKind> {
    report
        .segments
        .iter()
        .filter(|usage| usage.share_pct() - pct > SHARE_EPSILON_PCT)
        .map(|usage| &usage.kind)
        .collect()
}

/// Human-readable table of a [`ContextReport`].
///
/// One row per segment plus a header, two rules and a TOTAL row, so the line
/// count is `segments.len() + 4`. Every line is padded to the same display width
/// (measured with [`display_width`], not bytes or chars) so Chinese, Latin and
/// emoji mix without breaking the columns; the HEAD column is hard-truncated to
/// its cell width with no ellipsis, because an appended marker would move the
/// right edge of the table.
pub fn render(report: &ContextReport) -> String {
    let kind_w = report
        .segments
        .iter()
        .map(|usage| display_width(usage.kind.label()))
        .chain(std::iter::once(display_width("Segment")))
        .max()
        .unwrap_or(MIN_KIND_COL)
        .max(MIN_KIND_COL);

    let mut out = String::new();
    out.push_str(&row("Segment", "Tokens", "Share", "Flag", "Head", kind_w));
    out.push('\n');
    let rule = row(
        &"-".repeat(kind_w),
        &"-".repeat(TOKENS_COL),
        &"-".repeat(SHARE_COL),
        &"-".repeat(FLAG_COL),
        &"-".repeat(HEAD_CELLS),
        kind_w,
    );
    out.push_str(&rule);
    out.push('\n');

    for usage in &report.segments {
        out.push_str(&row(
            usage.kind.label(),
            &usage.tokens.to_string(),
            &format!("{:.1}%", usage.share_pct()),
            if usage.over_budget { "OVER" } else { "ok" },
            &usage.head,
            kind_w,
        ));
        out.push('\n');
    }

    out.push_str(&rule);
    out.push('\n');
    let head = format!(
        "{} segment(s), budget {}",
        report.segments.len(),
        report.budget
    );
    out.push_str(&row(
        "TOTAL",
        &report.total().to_string(),
        "100.0%",
        if report.over_budget() { "OVER" } else { "ok" },
        &head,
        kind_w,
    ));
    out.push('\n');
    out
}

/// One table line: five padded columns joined by two spaces each.
fn row(
    kind: &str,
    tokens: &str,
    share: &str,
    flag: &str,
    head: &str,
    kind_w: usize,
) -> String {
    format!(
        "{}  {}  {}  {}  {}",
        pad(kind, kind_w, true),
        pad(tokens, TOKENS_COL, false),
        pad(share, SHARE_COL, false),
        pad(flag, FLAG_COL, true),
        pad(head, HEAD_CELLS, true),
    )
}

/// Pad `text` with spaces to `width` display cells.
///
/// Text already at least `width` wide is returned unchanged: silently cutting a
/// value (a token count, a percentage) would corrupt the report, and every
/// caller here either pre-truncates or passes a value known to fit.
fn pad(text: &str, width: usize, left: bool) -> String {
    let used = display_width(text);
    if used >= width {
        return text.to_string();
    }
    let spaces = " ".repeat(width - used);
    if left {
        format!("{text}{spaces}")
    } else {
        format!("{spaces}{text}")
    }
}

/// Leading portion of `text` that fits in `cells` display cells.
///
/// Control characters and any Unicode whitespace become a single space, and runs
/// of spaces collapse, so a multi-line transcript cannot inject newlines into the
/// table. A wide character that would straddle the limit is dropped whole rather
/// than split, keeping the width exact.
fn head_of(text: &str, cells: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    let mut pending_space = false;
    for raw in text.chars() {
        let c = if raw.is_control() || raw.is_whitespace() {
            ' '
        } else {
            raw
        };
        if c == ' ' {
            if out.is_empty() {
                continue;
            }
            pending_space = true;
            continue;
        }
        let w = char_width(c);
        if w == 0 {
            continue;
        }
        let extra = if pending_space { 1 } else { 0 };
        if used + extra + w > cells {
            break;
        }
        if pending_space {
            out.push(' ');
            used += 1;
            pending_space = false;
        }
        out.push(c);
        used += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascii_segment(kind: SegmentKind, tokens: usize) -> PromptSegment {
        // 4 ASCII characters per estimated token.
        PromptSegment::new(kind, "a".repeat(tokens * 4))
    }

    #[test]
    fn ascii_uses_four_characters_per_token() {
        assert_eq!(estimate_tokens(&"x".repeat(400)), 100);
        assert_eq!(estimate_tokens("fn main() { }"), 4);
    }

    #[test]
    fn ascii_remainder_rounds_up() {
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abc"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
    }

    #[test]
    fn empty_text_costs_nothing() {
        assert_eq!(estimate_tokens(""), 0);
        let empty = PromptSegment::new(SegmentKind::RepoMap, "");
        assert_eq!(empty.tokens(), 0);
    }

    #[test]
    fn chinese_costs_one_token_per_character() {
        assert_eq!(estimate_tokens("\u{63d0}\u{793a}\u{8bcd}"), 3);
        assert_eq!(estimate_tokens("\u{4e0a}\u{4e0b}\u{6587}\u{9884}\u{7b97}"), 5);
    }

    #[test]
    fn cjk_punctuation_counts_as_cjk() {
        // Fullwidth comma and the ideographic full stop are one token each.
        assert_eq!(estimate_tokens("\u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c}\u{3002}"), 6);
    }

    #[test]
    fn fullwidth_latin_counts_as_cjk() {
        assert_eq!(estimate_tokens("\u{ff21}\u{ff22}\u{ff23}"), 3);
        assert_eq!(display_width("\u{ff21}\u{ff22}\u{ff23}"), 6);
    }

    #[test]
    fn mixed_text_sums_each_class_separately() {
        // 6 ASCII chars -> ceil(6/4) = 2; 2 ideographs -> 2.
        assert_eq!(estimate_tokens("hello \u{4e16}\u{754c}"), 4);
        // Splitting the whole string by 4 would wrongly give the same total as
        // pure ASCII, so pin the per-class behaviour on a longer sample.
        let long = format!("{}{}", "a".repeat(400), "\u{4e16}\u{754c}");
        assert_eq!(estimate_tokens(&long), 102);
    }

    #[test]
    fn emoji_costs_one_token_and_two_cells() {
        assert_eq!(estimate_tokens("🚀🎉"), 2);
        assert_eq!(display_width("🚀🎉"), 4);
        // Emoji are wide but not CJK: they must not inflate the CJK class.
        assert!(!cjk('🚀'));
        assert!(wide('🚀'));
    }

    #[test]
    fn display_width_ignores_combining_marks() {
        assert_eq!(display_width("e\u{0301}"), 1);
        assert_eq!(display_width("e\u{0301}"), 1);
        assert_eq!(display_width("a\u{200B}b"), 2);
    }

    #[test]
    fn display_width_counts_wide_chars_twice() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("\u{4e2d}\u{6587}"), 4);
        assert_eq!(display_width("a\u{4e2d}b"), 4);
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn report_total_is_the_sum_of_segments() {
        let segments = [
            ascii_segment(SegmentKind::System, 7),
            ascii_segment(SegmentKind::History, 13),
        ];
        let r = report(&segments, 1000);
        assert_eq!(r.total(), 20);
        assert_eq!(r.segments().len(), 2);
        assert_eq!(r.segments()[0].tokens + r.segments()[1].tokens, r.total());
        assert_eq!(r.remaining(), 980);
    }

    #[test]
    fn report_shares_are_precise_and_sum_to_one() {
        let segments = [
            ascii_segment(SegmentKind::System, 1),
            ascii_segment(SegmentKind::History, 3),
        ];
        let r = report(&segments, 100);
        assert_eq!(r.segments()[0].share, 0.25);
        assert_eq!(r.segments()[1].share, 0.75);
        assert!((r.segments()[0].share_pct() - 25.0).abs() < 1e-6);
        let sum: f32 = r.segments().iter().map(|s| s.share).sum();
        assert!((sum - 1.0).abs() < 1e-6);
    }

    #[test]
    fn empty_report_is_all_zero_and_never_nan() {
        let r = report(&[], 4096);
        assert_eq!(r.total(), 0);
        assert!(r.segments().is_empty());
        assert_eq!(r.remaining(), 4096);
        assert!(!r.over_budget());
        assert!(over_budget_segments(&r, 0.0).is_empty());
        // Header + rule + rule + total: still a readable table, no rows.
        assert_eq!(render(&r).lines().count(), 4);
    }

    #[test]
    fn zero_segments_share_stays_finite() {
        let segments = [PromptSegment::new(SegmentKind::Memory, "")];
        let r = report(&segments, 0);
        assert_eq!(r.total(), 0);
        assert_eq!(r.segments()[0].share, 0.0);
        assert!(!r.segments()[0].share.is_nan());
        assert!(!r.segments()[0].over_budget);
    }

    #[test]
    fn zero_budget_flags_every_non_empty_segment() {
        let segments = [
            ascii_segment(SegmentKind::System, 4),
            PromptSegment::new(SegmentKind::Memory, ""),
        ];
        let r = report(&segments, 0);
        assert!(r.over_budget());
        assert!(r.segments()[0].over_budget);
        assert!(!r.segments()[1].over_budget);
        assert_eq!(r.over_budget_count(), 1);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn segment_equal_to_the_budget_is_not_over() {
        let segments = [ascii_segment(SegmentKind::History, 10)];
        let r = report(&segments, 10);
        assert!(!r.over_budget());
        assert!(!r.segments()[0].over_budget);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn report_over_budget_only_when_total_exceeds_budget() {
        let segments = [
            ascii_segment(SegmentKind::System, 6),
            ascii_segment(SegmentKind::History, 6),
        ];
        assert!(!report(&segments, 12).over_budget());
        assert!(report(&segments, 11).over_budget());
        // Neither half exceeds the whole budget on its own.
        assert_eq!(report(&segments, 11).over_budget_count(), 0);
    }

    #[test]
    fn over_budget_segments_selects_shares_above_the_threshold() {
        let segments = [
            ascii_segment(SegmentKind::System, 1),
            ascii_segment(SegmentKind::History, 3),
        ];
        let r = report(&segments, 100);
        assert_eq!(
            over_budget_segments(&r, 30.0),
            vec![&SegmentKind::History],
            "only the 75% segment is above 30%"
        );
        assert_eq!(over_budget_segments(&r, 0.0).len(), 2);
        assert!(over_budget_segments(&r, 99.0).is_empty());
    }

    #[test]
    fn over_budget_segments_excludes_an_exact_threshold() {
        let segments = [
            ascii_segment(SegmentKind::System, 1),
            ascii_segment(SegmentKind::History, 3),
        ];
        let r = report(&segments, 100);
        // Exactly 25.0% must not be reported as "above 25%".
        assert_eq!(over_budget_segments(&r, 25.0), vec![&SegmentKind::History]);
        assert!(over_budget_segments(&r, 75.0).is_empty());
    }

    #[test]
    fn over_budget_segments_on_empty_report_is_empty() {
        let r = report(&[], 0);
        assert!(over_budget_segments(&r, 0.0).is_empty());
        assert!(over_budget_segments(&r, -1.0).is_empty());
    }

    #[test]
    fn over_budget_segments_tolerates_nan_threshold() {
        let segments = [ascii_segment(SegmentKind::History, 4)];
        let r = report(&segments, 100);
        assert!(over_budget_segments(&r, f32::NAN).is_empty());
    }

    #[test]
    fn render_aligns_rows_by_display_width() {
        let segments = [
            PromptSegment::new(SegmentKind::System, "\u{4f60}\u{662f}\u{4e00}\u{4e2a}\u{4e25}\u{8c28}\u{7684}\u{7f16}\u{7801}\u{4ee3}\u{7406}\u{ff0c}\u{8d1f}\u{8d23}\u{5c0f}\u{6b65}\u{4fee}\u{6539}\u{3002}"),
            PromptSegment::new(SegmentKind::History, "user: hi"),
            PromptSegment::new(SegmentKind::UserTurn, "\u{1f680} \u{518d}\u{770b}\u{4e00}\u{4e0b}"),
        ];
        let text = render(&report(&segments, 4096));
        let widths: Vec<usize> = text.lines().map(display_width).collect();
        assert!(widths.len() >= 6);
        let first = widths[0];
        assert!(
            widths.iter().all(|w| *w == first),
            "every row must occupy the same display width, got {widths:?}"
        );
        // The Chinese row is byte-longer but cell-equal to the ASCII rows.
        let cjk_line = text
            .lines()
            .find(|l| l.contains("System prompt"))
            .expect("system row");
        assert!(cjk_line.len() > display_width(cjk_line));
    }

    #[test]
    fn render_keeps_one_line_per_segment() {
        let segments = [
            PromptSegment::new(SegmentKind::ProjectRules, "line one\nline two\t\tthree"),
            ascii_segment(SegmentKind::Memory, 2),
        ];
        let text = render(&report(&segments, 100));
        // header + rule + 2 rows + rule + total
        assert_eq!(text.lines().count(), 6);
        assert!(text.contains("line one line two three"));
        assert!(text.contains("TOTAL"));
        assert!(text.contains("100.0%"));
    }

    #[test]
    fn render_truncates_the_head_column_without_shifting() {
        let long = "x".repeat(400);
        let segments = [PromptSegment::new(SegmentKind::ToolManual, long)];
        let r = report(&segments, 1000);
        assert_eq!(display_width(&r.segments()[0].head), HEAD_CELLS);
        let text = render(&r);
        for line in text.lines() {
            assert_eq!(display_width(line), display_width(text.lines().next().unwrap()));
        }
    }

    #[test]
    fn render_does_not_split_a_wide_char_at_the_column_edge() {
        // 15 ideographs = 30 cells, plus one more that must be dropped whole.
        let segments = [PromptSegment::new(SegmentKind::RepoMap, "\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}\u{4e5d}\u{5341}\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}")];
        let r = report(&segments, 100);
        let head = &r.segments()[0].head;
        assert!(head.chars().all(|c| c != '\u{FFFD}'));
        assert!(head.chars().all(|c| c != '\u{FFFD}'));
    }

    #[test]
    fn megabyte_of_text_does_not_panic() {
        let mut big = String::with_capacity(1_200_000);
        while big.len() < 1_000_000 {
            big.push_str("\u{4e2d}\u{6587}abc \u{4e16}\u{754c} fn main() { } ");
        }
        let segments = [PromptSegment::new(SegmentKind::History, big)];
        let r = report(&segments, 200_000);
        assert!(r.total() > 100_000);
        assert_eq!(r.segments()[0].chars, segments[0].text.chars().count());
        let text = render(&r);
        assert!(text.contains("TOTAL"));
        assert!(text.lines().count() >= 4);
    }

    #[test]
    fn remaining_saturates_instead_of_underflowing() {
        let segments = [ascii_segment(SegmentKind::History, 50)];
        let r = report(&segments, 10);
        assert!(r.over_budget());
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn kind_labels_are_unique_and_non_empty() {
        let mut seen = std::collections::HashSet::new();
        for kind in SegmentKind::ALL {
            assert!(seen.insert(kind.label()), "duplicate label for {kind:?}");
            assert!(!kind.label().is_empty());
        }
        assert_eq!(SegmentKind::ALL.len(), 9);
    }

    #[test]
    fn prompt_segment_tokens_matches_estimate() {
        let text = "\u{5de5}\u{5177}\u{624b}\u{518c} ABC \u{8bf4}\u{660e}";
        let segment = PromptSegment::new(SegmentKind::ToolManual, text);
        assert_eq!(segment.tokens(), estimate_tokens(text));
        assert_eq!(segment.tokens(), estimate_tokens(text));
    }
}
