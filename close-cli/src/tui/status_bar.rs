//! The footer: the status line, the meta line and the key hints.
//!
//! The footer is the only part of the screen that is always visible, so it
//! has to carry the hierarchy a GUI would carry with size, weight and
//! colour. Three levels, in this order:
//!
//! 1. **the model** -- the loud thing, marked and bold;
//! 2. **the mode and the counters** -- quiet metadata;
//! 3. **the key hints** -- dim, so they never compete with the numbers.
//!
//! The *text* of the status line is a contract: the status bar is asserted
//! by tests and read by scripts, so the words and their order do not change
//! here. Only the *colour* changes. [`tail_text`] and [`tail_spans`] are
//! written from the same numbers so the two can never drift.

use ratatui::style::Modifier;
use ratatui::text::Span;

use crate::style::{self, Style};
use crate::tui::theme;

/// The mode word on the status line.
pub fn mode_word(plan: bool) -> &'static str {
    if plan {
        "plan"
    } else {
        "build"
    }
}

/// v5.3.1: the mode word on the status line with Cruise Mode folded in.
///
/// While Cruise is on, the word is `cruise`: that is the mode the user is
/// in, and the plan/build word would hide it. With Cruise off nothing
/// changes - the status line keeps the words it always had.
#[allow(dead_code)]
pub fn mode_word_for(plan: bool, cruise: bool) -> &'static str {
    mode_word_for_state(plan, cruise, false)
}

/// v5.3.1: the mode word with a paused Cruise chain folded in. A paused chain
/// keeps the mode on but waits for the user, so the footer says so while the
/// reason lives in the transcript and /cruise status.
pub fn mode_word_for_state(plan: bool, cruise: bool, paused: bool) -> &'static str {
    if cruise {
        if paused {
            "cruise paused"
        } else {
            "cruise"
        }
    } else {
        mode_word(plan)
    }
}

/// The status line's tail, as plain text.
///
/// This is the exact string the status bar has always carried: a leading
/// middot, then the mode, the tool count, the token count and the number of
/// running calls, then the model/profile `extra` when there is one, then the
/// turn receipt when there is one.
#[allow(dead_code)] // plain-text twin of `tail_spans`, read by `status_meta_tail` and tests
pub fn tail_text(
    mode: &str,
    tools: usize,
    tokens: u64,
    running: usize,
    extra: &str,
    receipt: &str,
) -> String {
    let mut out = format!(
        " \u{00b7} {mode} \u{00b7} {tools} tools \u{00b7} {} tok \u{00b7} {running} running",
        style::thousands(tokens)
    );
    if !extra.is_empty() {
        out.push_str(" \u{00b7} ");
        out.push_str(extra);
    }
    if !receipt.is_empty() {
        out.push_str(" \u{00b7} ");
        out.push_str(receipt);
    }
    out
}

/// The status line's tail, styled.
///
/// Same words in the same order as [`tail_text`], coloured by how much the
/// user needs them: the mode is quiet, the running count comes alive when
/// something is actually running.
pub fn tail_spans(
    ui: &Style,
    mode: &str,
    tools: usize,
    tokens: u64,
    running: usize,
    extra: &str,
    receipt: &str,
) -> Vec<Span<'static>> {
    let sep = || Span::styled(" \u{00b7} ", theme::dim(ui));
    let mut spans: Vec<Span<'static>> = vec![sep()];
    spans.push(Span::styled(mode.to_string(), theme::value_alt(ui)));
    spans.push(sep());
    spans.push(Span::styled(format!("{tools} tools"), theme::value_alt(ui)));
    spans.push(sep());
    spans.push(Span::styled(
        format!("{} tok", style::thousands(tokens)),
        theme::value_alt(ui),
    ));
    spans.push(sep());
    spans.push(Span::styled(
        format!("{running} running"),
        if running > 0 {
            theme::accent(ui).add_modifier(Modifier::BOLD)
        } else {
            theme::value_alt(ui)
        },
    ));
    if !extra.is_empty() {
        spans.push(sep());
        spans.push(Span::styled(extra.to_string(), theme::dim(ui)));
    }
    if !receipt.is_empty() {
        spans.push(sep());
        spans.push(Span::styled(receipt.to_string(), theme::dim(ui)));
    }
    spans
}

/// The whole meta line: the model, then the tail.
pub fn meta_line(
    ui: &Style,
    model: &str,
    mode: &str,
    tools: usize,
    tokens: u64,
    running: usize,
    extra: &str,
    receipt: &str,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(format!("{} ", theme::DIAMOND), theme::accent(ui)),
        Span::styled(
            model.to_string(),
            theme::ink(ui).add_modifier(Modifier::BOLD),
        ),
    ];
    spans.extend(tail_spans(ui, mode, tools, tokens, running, extra, receipt));
    spans
}

/// The key hints.
///
/// The keys are the accent-coloured half and the verbs the dim half, so the
/// eye lands on `?` rather than on a wall of words. The text is unchanged:
/// the same pairs, the same order, the same separators.
pub fn keys_line(ui: &Style, insert: bool) -> Vec<Span<'static>> {
    let pairs: &[(&str, &str)] = if insert {
        &[
            ("Enter", "send"),
            ("Alt+Enter", "newline"),
            ("Esc", "cancel"),
        ]
    } else {
        &[
            ("i", "type"),
            ("?", "help"),
            ("/", "filter"),
            ("[ ]", "block"),
            ("e", "fold"),
            ("Space", "all"),
            ("j k", "scroll"),
            ("s", "sessions"),
            (",", "settings"),
            ("q", "quit"),
        ]
    };
    let mut spans: Vec<Span<'static>> = vec![Span::styled("  ", theme::dim(ui))];
    for (i, (key, what)) in pairs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" \u{00b7} ", theme::dim(ui)));
        }
        spans.push(Span::styled(
            key.to_string(),
            theme::accent(ui).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" ", theme::dim(ui)));
        spans.push(Span::styled(what.to_string(), theme::value_alt(ui)));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status bar's words are a contract; only the colour may change.
    #[test]
    fn the_styled_tail_says_exactly_what_the_plain_tail_says() {
        let ui = crate::style::Style::detect();
        for (mode, tools, tokens, running, extra, receipt) in [
            ("build", 40usize, 1234u64, 0usize, "", ""),
            ("plan", 102, 250000, 3, "", "7m 55s total"),
            (
                "build",
                40,
                1234,
                0,
                "beta @ https://beta.example.test/v1 \u{00b7} ctx 0/222,222 (0%) \u{00b7} reasoning off:max",
                "",
            ),
            (
                "build",
                0,
                0,
                1,
                "provider @ endpoint \u{00b7} ctx 0/1,000 (0%) \u{00b7} reasoning off:none \u{00b7} wire - \u{00b7} temp - \u{00b7} max - \u{00b7} media none",
                "1s total",
            ),
        ] {
            let plain = tail_text(mode, tools, tokens, running, extra, receipt);
            let styled: String = tail_spans(&ui, mode, tools, tokens, running, extra, receipt)
                .iter()
                .map(|s| s.content.as_ref())
                .collect();
            assert_eq!(plain, styled, "the two drifted");
        }
    }

    /// The exact shape the status-bar test pins.
    #[test]
    fn the_meta_line_keeps_the_legacy_words() {
        let ui = crate::style::Style::detect();
        let line: String = meta_line(&ui, "deepseek-chat", "build", 40, 1234, 0, "", "")
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            line.contains("deepseek-chat \u{00b7} build \u{00b7} 40 tools \u{00b7} 1,234 tok \u{00b7} 0 running"),
            "{line}"
        );
    }

    /// The model/profile segment sits between the running count and the turn
    /// receipt, in the same place in the plain text and in the styled bar.
    #[test]
    fn the_extra_segment_sits_between_running_and_receipt() {
        let ui = crate::style::Style::detect();
        let extra = "beta @ https://beta.example.test/v1 \u{00b7} reasoning off:max";
        let plain = tail_text("build", 40, 1234, 0, extra, "7m 55s total");
        assert!(
            plain.contains("0 running \u{00b7} beta @ https://beta.example.test/v1 \u{00b7} reasoning off:max \u{00b7} 7m 55s total"),
            "{plain}"
        );
        let line: String = meta_line(&ui, "beta-model", "build", 40, 1234, 0, extra, "7m 55s total")
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            line.contains("beta-model \u{00b7} build \u{00b7} 40 tools \u{00b7} 1,234 tok \u{00b7} 0 running \u{00b7} beta @ https://beta.example.test/v1 \u{00b7} reasoning off:max \u{00b7} 7m 55s total"),
            "{line}"
        );
    }

    #[test]
    fn the_key_hints_keep_their_words() {
        let ui = crate::style::Style::detect();
        let normal: String = keys_line(&ui, false)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(normal.contains("i type \u{00b7} ? help"), "{normal}");
        assert!(normal.contains("q quit"), "{normal}");
        let insert: String = keys_line(&ui, true)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(
            insert,
            "  Enter send \u{00b7} Alt+Enter newline \u{00b7} Esc cancel"
        );
    }
}
