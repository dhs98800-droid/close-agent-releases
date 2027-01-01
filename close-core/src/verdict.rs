//! The termination grammar — ONE source of truth for the completion marker.
//!
//! v1.0.104 audit **C-02 / F-02**: the prompt said "your last line is the
//! marker `[DONE]`", the manual said "`[DONE]` alone on the final line", and
//! the PARSER matched the six characters `[ d o n e ]` **anywhere** in the
//! text with every whitespace removed. The parser was strictly more permissive
//! than the contract, so any prose containing the token settled the turn:
//!
//! * `"the task is [done]"` → settled (the model was *talking about* it)
//! * `"I will now output [DONE] as instructed."` → settled (protocol echo)
//! * `"[D\n\nO\nN\nE]"` → settled (whitespace-insensitive scan)
//!
//! Every one of those is a false positive, and a false positive is silent:
//! the run ends with a transcript that claims success.
//!
//! This module replaces the loose scanner with a **line-anchored grammar**:
//! the verdict is decided by the **last non-empty line** of the reply, which
//! must *end* with the marker — the marker is the last token of the reply and
//! nothing may follow it. Whitespace inside the marker is tolerated (BPE
//! tokenizers pad it); prose *after* the marker and markers on earlier lines
//! are not.
//!
//! The grammar is deliberately anchored to the END of the reply rather than
//! to a line that is *only* the marker. Real models write
//! `"…that's the whole fix.\n[DONE]"` **and** `"…that's the whole fix. [DONE]"`;
//! rejecting the second form costs an extra round trip every single turn and
//! (worse) makes the agent nag a model that already complied. The failures
//! C-02 reports are all of a different shape — the marker buried mid-prose or
//! followed by more text — and those are rejected.
//!
//! The same grammar is quoted verbatim in `prompts.rs::DONE_CONTRACT` and in
//! `close-core/manual.md` §3, and `tests/prompt_parity.rs` asserts that the
//! literal in the prompt is the literal the parser accepts.

/// The canonical completion marker. This exact spelling is what the prompt
/// tells the model to emit and what the parser accepts.
pub const DONE_MARKER: &str = "[DONE]";

/// Terminal marker for "the task cannot be completed" (with a reason).
pub const FAILED_MARKER: &str = "[FAILED]";

/// Terminal marker for "the task is blocked on something external".
pub const BLOCKED_MARKER: &str = "[BLOCKED]";

/// The verdict a turn's final line carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionVerdict {
    /// No terminal marker: the turn is NOT finished.
    None,
    /// The task is complete.
    Done,
    /// The task failed; the reason is in the text above the marker.
    Failed,
    /// The task is blocked; the blocker is in the text above the marker.
    Blocked,
}

impl CompletionVerdict {
    /// `true` for any terminal verdict.
    pub fn is_terminal(self) -> bool {
        !matches!(self, CompletionVerdict::None)
    }

    /// The canonical marker for this verdict.
    pub fn marker(self) -> Option<&'static str> {
        match self {
            CompletionVerdict::None => None,
            CompletionVerdict::Done => Some(DONE_MARKER),
            CompletionVerdict::Failed => Some(FAILED_MARKER),
            CompletionVerdict::Blocked => Some(BLOCKED_MARKER),
        }
    }
}

/// Normalise a single line into its "marker shape": full-width / CJK brackets
/// folded to ASCII, every whitespace character removed, trailing sentence
/// punctuation removed. `"[ D O N E ]."` → `"[done]"`.
fn marker_shape(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for ch in line.chars() {
        if ch.is_whitespace() {
            continue;
        }
        let c = match ch {
            '\u{FF3B}' | '\u{3010}' => '[', // full-width [ / CJK bracket
            '\u{FF3D}' | '\u{3011}' => ']', // full-width ] / CJK bracket
            _ => ch,
        };
        out.push(c.to_ascii_lowercase());
    }
    // Trailing sentence punctuation is allowed after the marker ("[DONE].").
    while out.ends_with('.') || out.ends_with('!') {
        out.pop();
    }
    out
}

/// The last non-empty line of `text` (trimmed), or `""` when there is none.
fn last_non_empty_line(text: &str) -> &str {
    text.lines()
        .rev()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

/// Decide the terminal verdict of a model turn.
///
/// **Grammar (identical in the prompt, the manual and here):**
///
/// * the LAST non-empty line of the reply must be exactly the marker;
/// * whitespace inside/around the marker is tolerated (BPE padding);
/// * trailing text on the same line is NOT tolerated;
/// * a marker anywhere else in the reply is NOT a verdict — it is prose.
///
/// # Examples
///
/// ```
/// use close_core::verdict::{completion_verdict, CompletionVerdict};
///
/// assert_eq!(completion_verdict("all good\n[DONE]"), CompletionVerdict::Done);
/// assert_eq!(completion_verdict("the task is [done]"), CompletionVerdict::None);
/// assert_eq!(completion_verdict("[DONE]\nmore text"), CompletionVerdict::None);
/// ```
pub fn completion_verdict(text: &str) -> CompletionVerdict {
    let last = last_non_empty_line(text);
    if last.is_empty() {
        return CompletionVerdict::None;
    }
    match marker_shape(last).as_str() {
        s if s == DONE_MARKER.to_ascii_lowercase() => CompletionVerdict::Done,
        s if s == FAILED_MARKER.to_ascii_lowercase() => CompletionVerdict::Failed,
        s if s == BLOCKED_MARKER.to_ascii_lowercase() => CompletionVerdict::Blocked,
        _ => CompletionVerdict::None,
    }
}

/// `true` when the reply carries the completion marker.
pub fn has_done_marker(text: &str) -> bool {
    completion_verdict(text) == CompletionVerdict::Done
}

/// `true` when the reply contains a marker token ANYWHERE (a loose scan).
///
/// This is **not** a verdict — it exists so the agent can recognise "the model
/// wrote the marker but in the wrong place" and hand it a precise recovery
/// instruction ("put `[DONE]` alone on the final line") instead of a generic
/// "keep going" nudge.
pub fn contains_marker(text: &str) -> bool {
    const DONE: &str = "[done]";
    const FAILED: &str = "[failed]";
    const BLOCKED: &str = "[blocked]";
    for line in text.lines() {
        let shape = marker_shape(line);
        if shape.contains(DONE) || shape.contains(FAILED) || shape.contains(BLOCKED) {
            return true;
        }
    }
    false
}

/// The byte range of the terminal marker inside `text`, when the last
/// non-empty line is exactly a marker. Used to strip it from the visible
/// answer without touching anything else.
pub fn terminal_marker_span(text: &str) -> Option<(usize, usize)> {
    let last = last_non_empty_line(text);
    if last.is_empty() || completion_verdict(text) == CompletionVerdict::None {
        return None;
    }
    // `last` is a trimmed slice of `text`; find it by scanning the lines.
    // P2-89: take the LAST matching line, not the first. A reply that contains
    // a standalone marker earlier (quoted, or a retried marker) and the real
    // one on the final line used to return the earlier span, so stripping left
    // the terminal marker behind.
    let mut offset = 0usize;
    let mut found = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed == last {
            let start = offset + (line.len() - line.trim_start().len());
            found = Some((start, start + trimmed.len()));
        }
        offset += line.len();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The corpus from the audit's test plan (`TEST-PLAN.md` §1.1). The three
    /// bolded rows are the ones 1.0.104 failed.
    #[test]
    fn marker_corpus_is_decided_by_the_last_line_only() {
        let cases: &[(&str, CompletionVerdict)] = &[
            ("[DONE]", CompletionVerdict::Done),
            ("[done]", CompletionVerdict::Done),
            ("[ DONE ]", CompletionVerdict::Done),
            ("[D O N E]", CompletionVerdict::Done),
            ("\u{3010}DONE\u{3011}", CompletionVerdict::Done),
            ("done\n[DONE]", CompletionVerdict::Done),
            ("text\n[DONE]", CompletionVerdict::Done),
            ("[DONE] ", CompletionVerdict::Done),
            ("[DONE].", CompletionVerdict::Done),
            // --- the three rows 1.0.104 got wrong ---
            ("[DONE]\nmore text", CompletionVerdict::None),
            ("the task is [done]", CompletionVerdict::None),
            ("I will now output [DONE] as instructed.", CompletionVerdict::None),
            // --- more near misses ---
            ("[DONE] but actually not", CompletionVerdict::None),
            ("[D\n\nO\nN\nE]", CompletionVerdict::None),
            ("[done][done]", CompletionVerdict::None),
            ("", CompletionVerdict::None),
            ("\n\n  \n", CompletionVerdict::None),
            ("[FAILED]", CompletionVerdict::Failed),
            ("[BLOCKED]", CompletionVerdict::Blocked),
            ("[FAILED] because the build is broken", CompletionVerdict::None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                completion_verdict(input),
                *expected,
                "marker grammar disagrees for {input:?}"
            );
        }
    }

    #[test]
    fn terminal_marker_span_points_at_the_last_line() {
        let text = "hello\nworld\n[DONE]";
        let (a, b) = terminal_marker_span(text).expect("span");
        assert_eq!(&text[a..b], "[DONE]");
    }

    #[test]
    fn terminal_marker_span_is_absent_for_prose() {
        assert!(terminal_marker_span("the task is [done]").is_none());
        assert!(terminal_marker_span("[DONE]\nmore").is_none());
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-89: with two standalone [DONE] lines the span pointed at the FIRST,
    /// leaving the terminal marker behind after stripping.
    #[test]
    fn p2_89_terminal_marker_span_uses_the_last_marker_line() {
        let text = "first\n[DONE]\ntext\n[DONE]";
        let (a, b) = terminal_marker_span(text).expect("span");
        assert_eq!(&text[a..b], "[DONE]");
        assert_eq!(a, text.rfind("[DONE]").unwrap(), "must point at the final marker");
    }
}
