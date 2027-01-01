//! Output truncation policy — the ONE place that decides how much of a tool
//! result reaches the model context, and how the omission is marked.
//!
//! ## Why this module exists
//!
//! Truncation used to be copied into every tool and into the ReAct loop:
//!
//! * `agent.rs::truncate_tool_message` keeps the first `head` and the last
//!   `tail` characters and splices in
//!   `[... N characters truncated by context compaction ...]`;
//! * `agent.rs` clips a single tool result at `MAX_MODEL_TOOL_RESULT` with a
//!   different sentence;
//! * `journal::maybe_truncate_output` clips to a head+tail LINE sample and
//!   writes the full body to `<data>/truncations/<call_id>.txt`;
//! * `tools/run_shell.rs` and `tools/cargo_exec.rs` each own another
//!   `truncate_output` with their own 2000-line / 50KB threshold.
//!
//! Four implementations, four sentences, four thresholds. The model therefore
//! cannot tell whether a marker means "read further in the file" or "the output
//! was moved to disk", and every new tool re-invents the cut. the reference implementation solves this
//! with one `utils-output-truncation` policy object; this module is the Close
//! equivalent: a pure value type plus a lookup from tool name to budget.
//!
//! ## What this module does and does NOT do
//!
//! * It DOES decide the cut, mark it, and account for every dropped byte.
//! * It does NOT touch the filesystem (persisting the full body stays in
//!   `journal`), does NOT read the clock, the environment or any global, and
//!   has no dependencies outside `std`. Two calls with the same arguments
//!   return the same value on every machine, which is what makes the policy
//!   unit-testable and safe to wire into the live loop later.
//! * It does NOT redact secrets. `journal::redact_secrets` must still run
//!   BEFORE a body is handed to `truncate`, so a secret cannot survive in the
//!   head while its twin is cut out of the tail.
//!
//! ## Bytes, not characters, and never a split code point
//!
//! Every budget here is in BYTES: that is what the provider bills and what the
//! request body is measured in, whereas a CJK character costs three bytes and
//! four for an emoji, so a character budget silently varies by language. Cuts
//! are always moved to a UTF-8 character boundary — the head shrinks to the
//! last boundary at or before the budget and the tail moves forward to the
//! first boundary after it — so the result can never contain a half code point
//! (no panic, no `\u{FFFD}` replacement characters). `omitted_bytes` is
//! computed from the slices actually kept, so the accounting stays exact even
//! when a boundary adjustment moved the cut.
//!
//! ## Wiring it in later (not done here on purpose)
//!
//! The existing call sites keep working; they can be swapped one at a time:
//!
//! ```text
//! // agent.rs::truncate_tool_message(message, head, tail)
//! let p = TruncationPolicy::new(TruncationMode::HeadTail, head, tail, head + tail);
//! let out = output_truncate::truncate(&message.content, &p);
//! if out.truncated {
//!     message.content = format!("{}{}{}", head_part, out.to_legacy_marker(), tail_part);
//! }
//! ```
//!
//! * `agent.rs::truncate_tool_message` — call `truncate` with an explicit
//!   `HeadTail` policy; `to_legacy_marker()` reproduces the old sentence
//!   byte-for-byte for ASCII output, so tests that assert on the marker keep
//!   passing.
//! * `journal::maybe_truncate_output` — replace the `clip()` line sampler with
//!   `summarize_lines(redacted, 50)` and the inline sentence with
//!   `truncate(...).text`, keeping the existing "full body saved to <path>"
//!   prefix so the model still learns where the rest lives.
//! * every tool that calls its own `truncate_output` — `for_tool(name)` instead
//!   of a local constant.
//!
//! What must NOT change when wiring: redaction runs first, and media payloads
//! (base64 image data) are never inlined — see [`TruncationMode::Placeholder`].

use std::borrow::Cow;

/// Bytes in one kibibyte.
///
/// Spelled out so the policy constants read as "8 KiB" instead of an
/// unexplained `8192` the reader has to decode.
const KB: usize = 1024;

/// How a policy cuts a body that exceeds its budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncationMode {
    /// Keep the beginning AND the end, dropping the middle.
    ///
    /// The default for anything where both ends carry information: a command
    /// log opens with what was run and closes with the exit status, a stack
    /// trace opens with the panic and closes with the failing assertion.
    HeadTail,
    /// Keep only the beginning.
    ///
    /// For output whose value is front-loaded — a ranked search hit list, a
    /// file body read from line 1 — where a tail sample of unrelated trailing
    /// lines would only cost tokens.
    HeadOnly,
    /// Keep only the end.
    ///
    /// For error channels: the actionable sentence ("error[E0308]: mismatched
    /// types", "FAILED tests/x.rs:12") lives in the LAST lines, so the tail is
    /// the part that must survive and the head is the cheapest thing to drop.
    TailOnly,
    /// Inline nothing; emit a one-line placeholder with the payload size.
    ///
    /// Base64 image/video payloads must never be sliced: a cut inside the
    /// base64 body silently corrupts the data, and the vision provider reads
    /// it from the attachment rather than from the text transcript.
    Placeholder,
}

/// A byte budget plus the rule for applying it.
///
/// `max_bytes` is the hard cap on the SOURCE bytes a call may keep. `head_bytes`
/// and `tail_bytes` say how those kept bytes are split; the unused one is
/// ignored per [`TruncationMode`].
///
/// The rendered result is `kept source bytes + the omission marker`, and the
/// marker is a short fixed-size sentence (under ~60 bytes), so the returned
/// text may exceed `max_bytes` by that marker. Keeping the budget a pure
/// function of the input is worth more than shaving those bytes off the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TruncationPolicy {
    /// Bytes kept from the start (0 for `TailOnly` / `Placeholder`).
    pub head_bytes: usize,
    /// Bytes kept from the end (0 for `HeadOnly` / `Placeholder`).
    pub tail_bytes: usize,
    /// Hard cap on kept source bytes; a body at or below it passes through.
    pub max_bytes: usize,
    /// How the kept bytes are chosen and marked.
    pub mode: TruncationMode,
}

impl TruncationPolicy {
    /// Build a policy. `const` so the per-tool defaults below are constants
    /// rather than `once_cell`s or per-call allocations.
    pub const fn new(
        mode: TruncationMode,
        head_bytes: usize,
        tail_bytes: usize,
        max_bytes: usize,
    ) -> Self {
        Self {
            head_bytes,
            tail_bytes,
            max_bytes,
            mode,
        }
    }

    /// `head_bytes + tail_bytes` as the policy intends them, clamped to
    /// `max_bytes`.
    ///
    /// A policy whose split over-commits its budget would otherwise return MORE
    /// than `max_bytes` of source. The tail is shaved first: the head is what
    /// the model reads first and is the part a caller most often needs (the
    /// command that ran, the file header), so the head only gives up bytes once
    /// the tail is already gone.
    fn split(&self) -> (usize, usize) {
        // The mode, not the struct fields, decides which side is live. A
        // `TailOnly` policy that still carried `head_bytes = 90` from a copy
        // would otherwise spend its budget on a head the caller never asked
        // for — which is exactly how `mode` could silently do nothing.
        let (mut head, mut tail) = match self.mode {
            TruncationMode::HeadTail => (self.head_bytes, self.tail_bytes),
            TruncationMode::HeadOnly => (self.head_bytes, 0),
            TruncationMode::TailOnly => (0, self.tail_bytes),
            TruncationMode::Placeholder => (0, 0),
        };
        let total = head.saturating_add(tail);
        if total > self.max_bytes {
            let mut excess = total - self.max_bytes;
            let cut = tail.min(excess);
            tail -= cut;
            excess -= cut;
            head = head.saturating_sub(excess);
        }
        (head, tail)
    }
}

/// The result of applying a [`TruncationPolicy`] to one body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Truncated<'a> {
    /// What the caller should hand to the model.
    ///
    /// `Cow::Borrowed` when nothing was cut (zero-copy passthrough),
    /// `Cow::Owned` when a cut or a placeholder was rendered.
    pub text: Cow<'a, str>,
    /// Size of the input in bytes, before any decision.
    pub original_bytes: usize,
    /// Bytes the marker stands for. `0` when `truncated` is false.
    pub omitted_bytes: usize,
    /// Whether anything was dropped (or replaced by a placeholder).
    pub truncated: bool,
}

impl<'a> Truncated<'a> {
    /// Take the text as an owned `String`, cloning only on the passthrough path.
    pub fn into_owned(self) -> String {
        self.text.into_owned()
    }

    /// The text as a string slice, whichever variant it holds.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The marker `agent.rs::truncate_tool_message` used to splice in, rendered
    /// from [`Truncated::omitted_bytes`].
    ///
    /// It exists so the compaction path can be re-pointed at this module
    /// WITHOUT every existing assertion on the old sentence breaking: for ASCII
    /// bodies the string is byte-for-byte what that function produced. Note the
    /// one honest difference — the old code counted characters, this counts
    /// bytes, so on CJK text the number is larger. Bytes are what the provider
    /// budget is spent in, so the number is correct for the decision being made;
    /// the wording is kept only for compatibility.
    pub fn to_legacy_marker(&self) -> String {
        format!(
            "\n[... {} characters truncated by context compaction ...]\n",
            self.omitted_bytes
        )
    }
}

/// Apply `policy` to `text`, cutting on UTF-8 character boundaries.
///
/// Returns the body unchanged (borrowed, no copy, `truncated: false`) when it
/// fits the budget or is empty. Otherwise the kept head and tail are copied
/// into a fresh `String` around an omission marker that states the exact number
/// of dropped bytes, e.g. `[… 12,340 bytes omitted …]`.
///
/// Never panics: every slice index is first moved onto a character boundary, so
/// a body of CJK or emoji is cut between code points rather than inside one.
pub fn truncate<'a>(text: &'a str, policy: &TruncationPolicy) -> Truncated<'a> {
    let original_bytes = text.len();

    // Empty input: nothing to drop, and a placeholder for 0 bytes would be
    // noise, so every mode passes it through untouched.
    if original_bytes == 0 {
        return Truncated {
            text: Cow::Borrowed(text),
            original_bytes,
            omitted_bytes: 0,
            truncated: false,
        };
    }

    if policy.mode == TruncationMode::Placeholder {
        return Truncated {
            text: Cow::Owned(media_placeholder(original_bytes)),
            original_bytes,
            omitted_bytes: original_bytes,
            truncated: true,
        };
    }

    if original_bytes <= policy.max_bytes {
        return Truncated {
            text: Cow::Borrowed(text),
            original_bytes,
            omitted_bytes: 0,
            truncated: false,
        };
    }

    let (head_budget, tail_budget) = policy.split();
    let head_end = floor_boundary(text, head_budget.min(original_bytes));
    let tail_start = if tail_budget == 0 {
        original_bytes
    } else {
        // `max` only matters for a pathological policy that wants to keep more
        // than the body has; it keeps the two slices from overlapping.
        ceil_boundary(text, original_bytes.saturating_sub(tail_budget)).max(head_end)
    };
    let omitted_bytes = original_bytes - head_end - (original_bytes - tail_start);
    let marker = omission_marker(omitted_bytes);

    let mut out = String::with_capacity(head_end + marker.len() + (original_bytes - tail_start));
    out.push_str(&text[..head_end]);
    out.push_str(&marker);
    out.push_str(&text[tail_start..]);

    Truncated {
        text: Cow::Owned(out),
        original_bytes,
        omitted_bytes,
        truncated: true,
    }
}

/// The default policy for `name`.
///
/// The numbers differ per tool because the cost of losing the middle is not the
/// same everywhere — the reasons are on each group below. An unknown name gets
/// the conservative general-purpose window rather than an unbounded one: a
/// plugin tool must not be able to flood the context just by not being listed.
pub fn for_tool(name: &str) -> TruncationPolicy {
    match name {
        // Command output. Shell/cargo/python logs are read as "what did it do,
        // and how did it end": the failing line is usually the last thing
        // printed, so both ends get a full 8 KiB and the budget is the sum.
        // 16 KiB already holds a typical `cargo build` summary, and anything
        // larger is better served by re-running with a narrower command.
        "run_shell" | "cargo_exec" | "python_exec" | "smart_test" | "git_diff" | "git_status"
        | "git_restore" | "browser" => COMMAND,

        // File bodies. A read is front-loaded — the model inspects the header,
        // the imports, the first definitions — so the head gets the full 64 KiB
        // (a normal source file) while 4 KiB of tail is enough to show where
        // the file ends and how it is closed. `fetch_page` and the structured
        // readers share the shape: their useful payload is also at the top.
        "read_file" | "read_media" | "smart_read" | "list_dir" | "directory_tree" | "json_query"
        | "fetch_page" | "workspace_open" | "self_evolve" | "use_skill" | "tool_help" => FILE_READ,

        // Search results. Each hit is one short line and the value is a small
        // ranked head — if the first 16 KiB do not contain the hit, the query
        // was too broad and the answer is "narrow it", not "send more bytes".
        // No tail: the last hits of a 5000-line grep are the least relevant.
        "grep_files" | "smart_grep" | "find_symbol" | "find_references" | "glob_files"
        | "web_search" => SEARCH,

        // Error channel. Deliberately `TailOnly`: the sentence that tells the
        // model what went wrong ("error[E0308]", "assertion failed at line 42")
        // is printed LAST, so the tail must never be the part that is cut. The
        // head of a failing run is setup noise and is the cheapest to drop.
        "error" | "stderr" | "tool_error" => ERROR,

        // Media. A placeholder instead of a cut: base64 payloads are not text
        // and slicing them corrupts the data. `head_bytes`/`tail_bytes`/
        // `max_bytes` are unused for this mode and are documented as such on
        // `TruncationMode::Placeholder`.
        "screenshot" | "show_image" => MEDIA,

        // Unknown / third-party tool: head 8 KiB + tail 2 KiB. Enough to see
        // what it produced and how it ended, small enough that a misbehaving
        // plugin cannot crowd out the conversation.
        _ => GENERAL,
    }
}

/// Head 8 KiB + tail 8 KiB: both ends matter for a command log.
const COMMAND: TruncationPolicy =
    TruncationPolicy::new(TruncationMode::HeadTail, 8 * KB, 8 * KB, 16 * KB);

/// Head 64 KiB + tail 4 KiB: a source file is read from the top.
const FILE_READ: TruncationPolicy =
    TruncationPolicy::new(TruncationMode::HeadTail, 64 * KB, 4 * KB, 68 * KB);

/// Head 16 KiB, nothing from the end: ranked hits live at the front.
const SEARCH: TruncationPolicy = TruncationPolicy::new(TruncationMode::HeadOnly, 16 * KB, 0, 16 * KB);

/// Tail 16 KiB, nothing from the front: the diagnosis is the last thing printed.
const ERROR: TruncationPolicy = TruncationPolicy::new(TruncationMode::TailOnly, 0, 16 * KB, 16 * KB);

/// No inline body at all; a placeholder carries the size.
const MEDIA: TruncationPolicy = TruncationPolicy::new(TruncationMode::Placeholder, 0, 0, 0);

/// General-purpose window for a tool this module does not know.
const GENERAL: TruncationPolicy =
    TruncationPolicy::new(TruncationMode::HeadTail, 8 * KB, 2 * KB, 10 * KB);

/// Collapse `text` to its first `max_lines` lines plus a count of what was cut.
///
/// For structured output (grep hits, `cargo test` case lists) the unit that
/// matters is the line, not the byte: 5000 one-word hits fit a byte budget
/// while being useless, and one 5000-byte minified line blows a line budget
/// while being one hit. Splitting the two concerns is why this is a separate
/// function from [`truncate`] rather than a policy mode.
///
/// A body at or under `max_lines` is returned as an owned copy, unchanged.
/// `max_lines == 0` yields only the omission notice. The omitted count is exact
/// (`total lines - max_lines`) so the caller can tell "18 more" from "4000
/// more" and decide whether to re-query with a narrower filter.
pub fn summarize_lines(text: &str, max_lines: usize) -> String {
    let total_lines = text.lines().count();
    if total_lines <= max_lines {
        return text.to_string();
    }

    let mut out = String::new();
    for (i, line) in text.lines().take(max_lines).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!(
        "[… {} more lines omitted …]",
        group_digits(total_lines - max_lines)
    ));
    out
}

/// The policy one finished tool RESULT is truncated with.
///
/// This is the result-level companion of [`for_tool`]. A FAILED call is not
/// truncated by its tool's window but by the error channel, because for a
/// failure the actionable line is the LAST one ("error[E0308]: ...", "FAILED
/// tests/x.rs:12") and must never be the part that is dropped. Everything else
/// keeps the per-tool budget unchanged.
pub fn for_result(tool: &str, failed: bool) -> TruncationPolicy {
    if failed {
        // Reached through the public lookup so the rule and the table cannot
        // drift apart: "tool_error" is the name the error channel is listed
        // under in [`for_tool`].
        for_tool("tool_error")
    } else {
        for_tool(tool)
    }
}

/// The ONE post-processing step between a tool and the model.
///
/// `tool::finalize_tool_output` calls this from
/// `ToolRegistry::execute_with_progress`, i.e. at the single point every
/// built-in, self-evolved and plugin tool result leaves the registry, so a tool
/// no longer needs (or gets) its own copy of the cut.
///
/// It never reformats a body it does not cut: a result at or under its budget
/// is returned byte-for-byte with its allocation intact, which is what keeps
/// the existing per-tool output contracts and their assertions valid. Only a
/// body that is actually over budget gains the omission marker.
///
/// Two bodies are deliberately returned UNCHANGED:
///
/// * a body carrying an inline media payload (`[IMAGE_DATA]`) — base64 is not
///   text and a cut inside it silently corrupts the attachment; `journal`
///   guards the same marker for the same reason;
/// * a tool whose policy is [`TruncationMode::Placeholder`] (`screenshot`,
///   `show_image`). Their text body is a path line plus a ready-to-copy
///   markdown reference, not a payload: replacing it with a size placeholder
///   would delete the one line the model has to paste into its answer. The
///   image itself is attached out of band, so there is nothing in the text to
///   withhold.
/// Does this body carry an inline media PAYLOAD, or does it merely MENTION the
/// marker?
///
/// v3.0.6 (P2): the plain `contains("[IMAGE_DATA]")` test let any result that
/// quoted the marker skip truncation entirely -- a source file, a log line or a
/// test fixture containing the string turned off the budget for a 10 MB body.
/// A payload is a marker followed by a real base64 run; anything else is text
/// and is truncated like everything else.
pub(crate) fn inline_payload_runs(text: &str) -> Vec<(usize, usize)> {
    const MARKER: &str = "[IMAGE_DATA]";
    /// Shorter than this is a mention, not an attachment.
    const MIN_RUN: usize = 256;
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(pos) = text[from..].find(MARKER) {
        let marker_end = from + pos + MARKER.len();
        from = marker_end;
        let candidate = &text[marker_end..];
        let body_offset = match candidate.find("base64,") {
            Some(off) if off < 64 => off + "base64,".len(),
            _ => 0,
        };
        let body = &candidate[body_offset..];
        let run_bytes: usize = body
            .chars()
            .take_while(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '\r' | '\n')
            })
            .map(char::len_utf8)
            .sum();
        if run_bytes >= MIN_RUN {
            let start = marker_end + body_offset;
            out.push((start, start + run_bytes));
            from = start + run_bytes;
        }
    }
    out
}

pub(crate) fn carries_inline_payload(text: &str) -> bool {
    !inline_payload_runs(text).is_empty()
}

pub fn finalize_result(tool: &str, text: String, failed: bool) -> String {
    if carries_inline_payload(&text) {
        return text;
    }
    let policy = for_result(tool, failed);
    if policy.mode == TruncationMode::Placeholder {
        return text;
    }
    // `truncate` passes anything at or under `max_bytes` through borrowed, so
    // making the same comparison here lets an ordinary result keep its
    // allocation instead of being cloned into an owned copy on every call.
    if text.len() <= policy.max_bytes {
        return text;
    }
    truncate(&text, &policy).into_owned()
}

/// The inline marker for a byte cut.
fn omission_marker(omitted_bytes: usize) -> String {
    format!("\n[… {} bytes omitted …]\n", group_digits(omitted_bytes))
}

/// The marker that replaces a media payload.
fn media_placeholder(bytes: usize) -> String {
    format!(
        "[… {} bytes of media output; the payload is attached, not inlined into the context …]",
        group_digits(bytes)
    )
}

/// `12340` -> `"12,340"`.
///
/// Grouped digits so an omitted count is readable at a glance:
/// `1048548 bytes omitted` reads as "about a megabyte", `1,048,548` reads as
/// an exact number. Implemented by hand rather than pulled in as a dependency
/// because this module is deliberately `std`-only.
fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The largest index `<= index` that is a character boundary.
///
/// At most three bytes are walked back (the longest UTF-8 sequence is four
/// bytes), so this is O(1) regardless of body size.
fn floor_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The smallest index `>= index` that is a character boundary.
///
/// Walking FORWARD (rather than back) keeps the kept tail at or under its
/// budget: the tail is a lower bound on how much of the end survives, so it may
/// shrink by a partial code point but never grow past the policy.
fn ceil_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A policy that keeps `head` and `tail` of a body whose budget is exactly
    /// their sum — the shape the compaction path needs.
    fn ht(head: usize, tail: usize) -> TruncationPolicy {
        TruncationPolicy::new(TruncationMode::HeadTail, head, tail, head + tail)
    }

    fn ascii(n: usize) -> String {
        (0..n).map(|i| (b'a' + (i % 26) as u8) as char).collect()
    }

    #[test]
    fn short_ascii_passes_through_borrowed() {
        let text = "hello\nworld\n";
        let out = truncate(text, &for_tool("run_shell"));
        assert!(!out.truncated);
        assert_eq!(out.omitted_bytes, 0);
        assert_eq!(out.original_bytes, text.len());
        assert_eq!(out.as_str(), text);
        assert!(
            matches!(out.text, Cow::Borrowed(_)),
            "a body under budget must not be copied"
        );
    }

    #[test]
    fn empty_body_passes_through_for_every_mode() {
        for policy in [
            ht(4, 4),
            TruncationPolicy::new(TruncationMode::HeadOnly, 4, 0, 4),
            TruncationPolicy::new(TruncationMode::TailOnly, 0, 4, 4),
            MEDIA,
        ] {
            let out = truncate("", &policy);
            assert!(!out.truncated);
            assert_eq!(out.original_bytes, 0);
            assert_eq!(out.as_str(), "");
        }
    }

    #[test]
    fn exactly_at_budget_passes_through() {
        let text = ascii(20);
        let out = truncate(&text, &ht(10, 10));
        assert!(!out.truncated, "== max_bytes must not count as over budget");
        assert_eq!(out.as_str(), text);
    }

    #[test]
    fn one_byte_under_budget_passes_through() {
        let text = ascii(19);
        let out = truncate(&text, &ht(10, 10));
        assert!(!out.truncated);
        assert_eq!(out.as_str(), text);
    }

    #[test]
    fn one_byte_over_budget_truncates() {
        let text = ascii(21);
        let out = truncate(&text, &ht(10, 10));
        assert!(out.truncated);
        assert_eq!(out.omitted_bytes, 1);
        assert!(out.as_str().starts_with(&text[..10]), "head must survive");
        assert!(out.as_str().ends_with(&text[11..]), "tail must survive");
        assert!(!out.as_str().contains(&text[10..11]), "the omitted byte is gone");
        assert!(out.as_str().contains("bytes omitted"));
    }

    #[test]
    fn head_tail_keeps_both_ends_of_ascii() {
        let text = ascii(100);
        let out = truncate(&text, &ht(10, 10));
        assert!(out.as_str().starts_with(&text[..10]));
        assert!(out.as_str().ends_with(&text[90..]));
        assert_eq!(out.omitted_bytes, 80);
    }

    #[test]
    fn accounting_is_exact() {
        let text = ascii(5000);
        let out = truncate(&text, &ht(100, 50));
        assert_eq!(out.original_bytes, 5000);
        assert_eq!(out.original_bytes - out.omitted_bytes, 150);
    }

    #[test]
    fn chinese_head_never_splits_a_character() {
        // 3 bytes per character; a 4-byte head budget must keep exactly one.
        let text = "\u{4e00}\u{4e8c}\u{4e09}\u{56db}\u{4e94}\u{516d}\u{4e03}\u{516b}\u{4e5d}\u{5341}";
        let out = truncate(text, &ht(4, 4));
        assert!(out.as_str().starts_with("\u{4e00}"), "kept {:?}", out.as_str());
        assert!(!out.as_str().contains('\u{FFFD}'));
        assert_eq!(out.omitted_bytes, text.len() - 3 - 3);
    }

    #[test]
    fn chinese_and_ascii_mixture_round_trips_cleanly() {
        let text = "fn main() {\n    \u{6253}\u{5370}\u{4e00}\u{6761}\u{5f88}\u{957f}\u{7684}\u{4e2d}\u{6587}\u{65e5}\u{5fd7}\u{7528}\u{4ee5}\u{6491}\u{7206}\u{9884}\u{7b97}\n}\n".repeat(20);
        let out = truncate(&text, &ht(17, 13));
        assert!(out.truncated);
        assert!(!out.as_str().contains('\u{FFFD}'), "no replacement characters");
        // Every kept head byte must be a real prefix of the source; rebuild the
        // expected slices with the same boundary rules instead of trusting the
        // implementation to agree with itself.
        assert!(out.as_str().starts_with(&text[..floor_boundary(&text, 17)]));
        assert!(out.as_str().ends_with(&text[ceil_boundary(&text, text.len() - 13)..]));
    }

    #[test]
    fn emoji_only_body_is_cut_between_code_points() {
        // 4 bytes per emoji over 100 emoji: no budget is a multiple of 4.
        let text = "\u{1F600}".repeat(100);
        for k in 0..40usize {
            let out = truncate(&text, &ht(k, k));
            assert!(out.truncated || text.len() <= 2 * k);
            assert!(out.as_str().starts_with(&text[..(k / 4) * 4]), "head k={k}");
            assert_eq!(out.omitted_bytes, text.len() - 2 * ((k / 4) * 4), "k={k}");
        }
    }

    #[test]
    fn every_head_budget_on_multibyte_text_stays_valid() {
        // Exhaustive sweep: a panic here would be a split code point.
        let text = "\u{6df7}\u{5408}mixed\u{6587}\u{672c}\u{1F680}\u{548c}emoji\u{1F600}".repeat(40);
        for k in 0..=60usize {
            for policy in [
                TruncationPolicy::new(TruncationMode::HeadTail, k, k, 2 * k),
                TruncationPolicy::new(TruncationMode::HeadOnly, k, 0, k),
                TruncationPolicy::new(TruncationMode::TailOnly, 0, k, k),
            ] {
                let out = truncate(&text, &policy);
                assert!(!out.as_str().contains('\u{FFFD}'));
                if !out.truncated {
                    assert_eq!(out.omitted_bytes, 0);
                    continue;
                }
                assert_eq!(
                    out.original_bytes - out.omitted_bytes,
                    out.as_str().len() - omission_marker(out.omitted_bytes).len(),
                    "kept bytes must equal body minus marker (k={k})"
                );
            }
        }
    }

    #[test]
    fn head_only_mode_keeps_the_front() {
        let text = ascii(100);
        let policy = TruncationPolicy::new(TruncationMode::HeadOnly, 10, 90, 10);
        let out = truncate(&text, &policy);
        assert!(out.as_str().starts_with(&text[..10]));
        assert!(!out.as_str().ends_with(&text[90..]), "tail_bytes is unused");
        assert_eq!(out.omitted_bytes, 90);
    }

    #[test]
    fn tail_only_mode_keeps_the_end() {
        let text = ascii(100);
        let policy = TruncationPolicy::new(TruncationMode::TailOnly, 90, 10, 10);
        let out = truncate(&text, &policy);
        assert!(out.as_str().ends_with(&text[90..]));
        assert_eq!(out.omitted_bytes, 90);
    }

    #[test]
    fn single_long_line_is_cut_without_a_newline_in_sight() {
        // Well past the 16 KiB search budget: one line, no newline to lean on.
        let text = "x".repeat(100_000);
        let out = truncate(&text, &for_tool("grep_files"));
        assert!(out.truncated);
        assert_eq!(out.as_str().len(), 16 * KB + omission_marker(out.omitted_bytes).len());
        assert_eq!(out.omitted_bytes, 100_000 - 16 * KB);
    }

    #[test]
    fn marker_groups_digits_and_names_the_byte_count() {
        let text = ascii(12_400);
        let out = truncate(&text, &ht(100, 100));
        assert_eq!(out.omitted_bytes, 12_200);
        assert!(out.as_str().contains("[… 12,200 bytes omitted …]"), "{}", out.as_str());
    }

    #[test]
    fn over_committed_split_shaves_the_tail_first() {
        // head+tail (200) > max (60): the tail is cut to zero, then the head.
        let policy = TruncationPolicy::new(TruncationMode::HeadTail, 100, 100, 60);
        assert_eq!(policy.split(), (60, 0));
        let policy = TruncationPolicy::new(TruncationMode::HeadTail, 100, 100, 150);
        assert_eq!(policy.split(), (100, 50));
        let text = ascii(1000);
        let out = truncate(&text, &TruncationPolicy::new(TruncationMode::HeadTail, 100, 100, 60));
        assert_eq!(out.omitted_bytes, 940);
    }

    #[test]
    fn zero_budget_keeps_only_the_marker() {
        let text = ascii(50);
        let out = truncate(&text, &TruncationPolicy::new(TruncationMode::HeadOnly, 10, 0, 0));
        assert!(out.truncated);
        assert_eq!(out.omitted_bytes, 50);
        assert_eq!(out.as_str(), omission_marker(50));
    }

    #[test]
    fn media_gets_a_placeholder_and_never_a_slice() {
        let payload = format!("[IMAGE_DATA]{}", "QUJD".repeat(1000));
        let out = truncate(&payload, &for_tool("show_image"));
        assert!(out.truncated);
        assert!(!out.as_str().contains("QUJD"), "base64 must not leak into text");
        assert!(out.as_str().contains("media output"));
        assert_eq!(out.omitted_bytes, payload.len());
    }

    #[test]
    fn screenshot_is_media_too() {
        assert_eq!(for_tool("screenshot").mode, TruncationMode::Placeholder);
        assert_eq!(for_tool("show_image").mode, TruncationMode::Placeholder);
    }

    #[test]
    fn command_tools_get_8k_head_and_8k_tail() {
        for name in ["run_shell", "cargo_exec", "python_exec", "smart_test", "git_diff"] {
            let p = for_tool(name);
            assert_eq!(p.mode, TruncationMode::HeadTail, "{name}");
            assert_eq!(p.head_bytes, 8 * KB, "{name}");
            assert_eq!(p.tail_bytes, 8 * KB, "{name}");
            assert_eq!(p.max_bytes, 16 * KB, "{name}");
        }
    }

    #[test]
    fn file_reads_get_64k_head_and_4k_tail() {
        for name in ["read_file", "smart_read", "fetch_page", "directory_tree"] {
            let p = for_tool(name);
            assert_eq!(p.mode, TruncationMode::HeadTail, "{name}");
            assert_eq!(p.head_bytes, 64 * KB, "{name}");
            assert_eq!(p.tail_bytes, 4 * KB, "{name}");
            assert_eq!(p.max_bytes, 68 * KB, "{name}");
        }
    }

    #[test]
    fn searches_get_a_small_head_only_window() {
        for name in ["grep_files", "find_symbol", "glob_files", "web_search"] {
            let p = for_tool(name);
            assert_eq!(p.mode, TruncationMode::HeadOnly, "{name}");
            assert_eq!(p.head_bytes, 16 * KB, "{name}");
            assert_eq!(p.tail_bytes, 0, "{name}");
            assert_eq!(p.max_bytes, 16 * KB, "{name}");
        }
    }

    #[test]
    fn errors_are_never_truncated_at_the_tail() {
        let p = for_tool("error");
        assert_eq!(p.mode, TruncationMode::TailOnly);
        assert_eq!(p.head_bytes, 0, "the head is what an error can lose");
        assert!(p.tail_bytes >= 16 * KB);

        let body = format!("{}error: the build failed at link time\n", "note: setup\n".repeat(4000));
        let out = truncate(&body, &p);
        assert!(out.truncated);
        assert!(
            out.as_str().ends_with("error: the build failed at link time\n"),
            "the diagnosis must survive: {:?}",
            &out.as_str()[out.as_str().len().saturating_sub(80)..]
        );
    }

    #[test]
    fn unknown_tools_get_a_bounded_default() {
        let p = for_tool("some_plugin_tool");
        assert_eq!(p.mode, TruncationMode::HeadTail);
        assert_eq!(p.max_bytes, 10 * KB);
        assert!(p.head_bytes + p.tail_bytes <= p.max_bytes);
    }

    #[test]
    fn every_policy_keeps_its_split_within_its_budget() {
        for name in [
            "run_shell", "read_file", "grep_files", "error", "screenshot", "unknown_thing",
        ] {
            let p = for_tool(name);
            let (head, tail) = p.split();
            assert!(head + tail <= p.max_bytes, "{name} over-commits its budget");
        }
    }

    #[test]
    fn legacy_marker_matches_the_old_compaction_sentence() {
        let text = ascii(100);
        let out = truncate(&text, &ht(10, 10));
        assert_eq!(
            out.to_legacy_marker(),
            "\n[... 80 characters truncated by context compaction ...]\n"
        );
    }

    #[test]
    fn legacy_marker_of_an_untouched_body_says_nothing_was_dropped() {
        let out = truncate("short", &ht(10, 10));
        assert!(out.to_legacy_marker().contains("[... 0 characters"));
    }

    #[test]
    fn summarize_lines_under_the_limit_is_unchanged() {
        let text = "a\nb\nc\n";
        assert_eq!(summarize_lines(text, 10), text);
        assert_eq!(summarize_lines(text, 3), text, "== limit must not be cut");
    }

    #[test]
    fn summarize_lines_keeps_the_head_and_counts_the_rest() {
        let text = (0..1000).map(|i| format!("hit-{i}\n")).collect::<String>();
        let out = summarize_lines(&text, 5);
        assert!(out.starts_with("hit-0\nhit-1\nhit-2\nhit-3\nhit-4\n"));
        assert!(out.contains("[… 995 more lines omitted …]"), "{out}");
        assert!(!out.contains("hit-5\n"), "no tail lines may sneak in");
    }

    #[test]
    fn summarize_lines_zero_keeps_only_the_notice() {
        let out = summarize_lines("a\nb\nc", 0);
        assert_eq!(out, "[… 3 more lines omitted …]");
    }

    #[test]
    fn summarize_lines_handles_empty_input() {
        assert_eq!(summarize_lines("", 5), "");
        assert_eq!(summarize_lines("", 0), "");
    }

    #[test]
    fn one_megabyte_body_is_cut_quickly_and_correctly() {
        let text = "lorem ipsum dolor sit amet \u{4e2d}\u{6587}\u{65e5}\u{5fd7} \u{1F600}\n".repeat(24_000);
        assert!(text.len() > 1_000_000, "fixture must exceed 1 MB (got {})", text.len());
        let start = std::time::Instant::now();
        let out = truncate(&text, &for_tool("run_shell"));
        let elapsed = start.elapsed();
        assert!(out.truncated);
        assert_eq!(out.original_bytes, text.len());
        // Boundary alignment may legitimately keep up to 3 bytes fewer than the
        // budget (a cut never lands inside a code point), so the exact count is
        // checked against the slices actually kept rather than the raw budget.
        let kept = out.original_bytes - out.omitted_bytes;
        assert_eq!(kept, out.as_str().len() - omission_marker(out.omitted_bytes).len());
        assert!(kept <= 16 * KB, "kept {kept} bytes, budget was 16 KiB");
        assert!(kept >= 16 * KB - 6, "boundary loss must stay under a code point: {kept}");
        assert!(out.as_str().starts_with(&text[..floor_boundary(&text, 8 * KB)]));
        assert!(!out.as_str().contains('\u{FFFD}'));
        // Generous bound: the work is two small slices plus a marker, so this
        // only trips if someone reintroduces a per-character scan.
        assert!(elapsed.as_millis() < 200, "truncation took {elapsed:?}");
    }

    // === the registry wiring: finalize_result ==============================

    /// A body whose every line is identifiable, so an assertion on the retained
    /// head is about the policy and not about repeated filler.
    fn numbered_lines(n: usize) -> String {
        (0..n).map(|i| format!("line-{i}\n")).collect()
    }

    #[test]
    fn finalize_result_cuts_a_verbose_tool_output_at_its_policy() {
        // A write/read-class tool ("read_file", FILE_READ: 64 KiB head + 4 KiB
        // tail). 40k numbered lines is far past that budget, so the cut must
        // come from the module, head intact, and the marker must say so.
        let text = numbered_lines(40_000);
        let out = finalize_result("read_file", text.clone(), false);
        assert_ne!(out, text, "an oversized body must be cut");
        assert!(out.len() < text.len());
        assert!(out.starts_with("line-0\nline-1\n"), "the head must survive");
        assert!(out.ends_with(&text[text.len() - 200..]), "the tail must survive");
        assert!(out.contains("bytes omitted"), "the cut must be marked");
    }

    #[test]
    fn finalize_result_never_cuts_the_tail_of_a_failure() {
        // The head of a failing run is setup noise; the LAST line is the
        // diagnosis. A failed result must therefore keep its tail even when the
        // tool that produced it is a command tool with a head+tail window.
        let mut body = String::from("Error: build failed\n");
        body.push_str(&"warning: unused variable x\n".repeat(4_000));
        body.push_str("error[E0308]: mismatched types at src/main.rs:42\n");
        let out = finalize_result("cargo_exec", body.clone(), true);
        assert!(
            out.ends_with("error[E0308]: mismatched types at src/main.rs:42\n"),
            "the diagnosis must survive: {:?}",
            &out[out.len().saturating_sub(80)..]
        );
        assert!(!out.contains("Error: build failed"), "the head is what may be lost");
        assert!(out.len() < body.len(), "the head was cut, so the body shrank");
    }


    /// v3.0.6 (P2): a body that merely MENTIONS the marker used to skip the
    /// budget entirely, so a large result flowed into the transcript whole.
    #[test]
    fn mentioning_the_image_marker_does_not_disable_the_budget() {
        let text = "[IMAGE_DATA] is the marker for attachments\n".repeat(20_000);
        let out = finalize_result("read_file", text.clone(), false);
        assert!(
            out.len() < text.len(),
            "a mention is text and must be truncated like any other text"
        );
        assert!(out.contains("…]"), "a cut is marked: {}", &out[..40]);
        // A real payload is still left alone.
        let payload = format!("[IMAGE_DATA]data:image/png;base64,{}[/IMAGE_DATA]", "QUJD".repeat(40_000));
        assert_eq!(
            finalize_result("screenshot", payload.clone(), false),
            payload,
            "an attachment must not be cut"
        );
    }
    #[test]
    fn finalize_result_gives_an_unknown_tool_the_bounded_default() {
        let text = "x".repeat(30_000);
        let out = finalize_result("some_plugin_tool", text.clone(), false);
        let expected = truncate(&text, &for_tool("some_plugin_tool"));
        assert_eq!(out, expected.as_str(), "the general window must be the one used");
        assert!(
            out.len() < 11 * KB,
            "8 KiB head + 2 KiB tail + marker is the whole budget, got {}",
            out.len()
        );
        assert!(out.starts_with(&text[..8 * KB]));
    }

    #[test]
    fn finalize_result_returns_an_under_budget_body_unchanged() {
        let text = "path: /tmp/\u{4e2d}\u{6587}.txt\nsize: 12\n";
        assert_eq!(
            finalize_result("read_file", text.to_string(), false),
            text,
            "a body at or under budget must not gain a marker"
        );
        // A short failure is untouched too — the error channel only changes
        // WHICH bytes are kept, never adds a marker to a body it fits.
        let err = "Error: file not found: /tmp/\u{4e2d}\u{6587}.txt\n";
        assert_eq!(finalize_result("read_file", err.to_string(), true), err);
    }

    #[test]
    fn finalize_result_cuts_multibyte_text_on_character_boundaries() {
        let text = "\u{65e5}\u{5fd7}\u{5f00}\u{59cb}\u{ff0c}\u{8fd9}\u{4e00}\u{884c}\u{4f1a}\u{88ab}\u{4fdd}\u{7559}\n".repeat(20_000);
        let out = finalize_result("read_file", text.clone(), false);
        assert!(out.len() < text.len());
        assert!(!out.contains('\u{FFFD}'), "no half code point may survive");
        let marker_at = out.find("\n[…").expect("a cut must be marked");
        let head = &out[..marker_at];
        assert!(text.starts_with(head), "the kept head must be a real prefix");
        let marker_end = out.rfind("…]\n").expect("marker end") + "…]\n".len();
        let tail = &out[marker_end..];
        assert!(text.ends_with(tail), "the kept tail must be a real suffix");
    }

    #[test]
    fn finalize_result_never_slices_a_media_payload() {
        // Base64 between IMAGE_DATA markers is an attachment, not context: a
        // cut at any boundary would corrupt it, so it passes through whole.
        let payload = format!("[IMAGE_DATA]{}\n", "QUJD".repeat(40_000));
        assert_eq!(finalize_result("read_file", payload.clone(), false), payload);
    }

    #[test]
    fn finalize_result_keeps_a_media_tools_text_reply() {
        // show_image / screenshot are Placeholder tools, but their TEXT is a
        // path plus a markdown line the model must copy. A placeholder would
        // delete it, so their body is never replaced — even a long caption.
        let reply = format!(
            "saved_path: /tmp/a.png\nimage: ![a](/tmp/a.png)\n{}",
            "caption line\n".repeat(2_000)
        );
        assert_eq!(finalize_result("show_image", reply.clone(), false), reply);
    }
}
