//! Reusable "card" blocks for the terminal front end.
//!
//! A card is a titled, ruled block of information that lives inside the
//! transcript or inside an overlay: the welcome screen, the task-list panel,
//! the settings sheet, the Atelier mission list. Drawing each of those
//! separately is how a screen ends up looking like six different programs,
//! so they all come from here.
//!
//! The shape is deliberately *not* a box. A card is
//!
//! `text
//! ╭─ Title ─────────────────────────────── badge
//! │ row
//! ╰─
//!
//! but drawn without vertical borders: a hairline under the title, a hairline
//! over the footer. Box drawing costs two columns on every row and reads as a
//! 1995 TUI; a rule reads as a header. The left accent bar carries the
//! "this is a card" signal, the same glyph the transcript already uses for
//! the user's own words.
//!
//! Every width is measured in display columns through
//! [`crate::tui::theme::width`], so a CJK label or an emoji in a value cannot
//! push the card past the edge of the terminal.

use ratatui::text::{Line, Span};

use crate::style::Style;
use crate::tui::theme;

/// How loud a row inside a card is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Plain body text.
    Plain,
    /// Secondary text: a hint, a note, a path.
    Muted,
    /// The accent colour: something the user can act on.
    Accent,
}

/// One row of a card.
#[derive(Clone, PartialEq, Eq)]
pub enum Row {
    /// A section heading: a short, loud label on its own line.
    Heading(String),
    /// A key and its value.
    KeyValue {
        /// The key, e.g. `model`.
        key: String,
        /// The value, e.g. `deepseek-chat`.
        value: String,
        /// How loud the value is.
        tone: Tone,
    },
    /// A single line of prose.
    Text {
        /// The text.
        text: String,
        /// How loud it is.
        tone: Tone,
    },
    /// A marked item: a glyph, a label, and an optional trailing value.
    Item {
        /// The glyph drawn in front, e.g. `•`.
        marker: String,
        /// The label.
        label: String,
        /// A trailing value, dimmed.
        value: Option<String>,
        /// How loud the label is.
        tone: Tone,
    },
}

/// A titled block of information.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Card {
    /// The title, drawn on the accent rule.
    pub title: String,
    /// A short badge on the right of the title row.
    pub badge: Option<String>,
    /// The rows, in order.
    pub rows: Vec<Row>,
    /// A closing line under the card.
    pub footer: Option<String>,
}

impl Card {
    /// A card with a title.
    pub fn new(title: impl Into<String>) -> Self {
        Card {
            title: title.into(),
            badge: None,
            rows: Vec::new(),
            footer: None,
        }
    }

    /// Set the right-hand badge.
    pub fn badge(mut self, badge: impl Into<String>) -> Self {
        self.badge = Some(badge.into());
        self
    }

    /// Append a row.
    pub fn row(mut self, row: Row) -> Self {
        self.rows.push(row);
        self
    }

    /// Set the closing line.
    pub fn footer(mut self, footer: impl Into<String>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    /// Draw the card.
    ///
    /// `width` is the number of columns the card may use. The returned lines
    /// never exceed it: long values are cut on a word boundary.
    pub fn lines(&self, ui: &Style, width: usize) -> Vec<Line<'static>> {
        let mut out: Vec<Line<'static>> = Vec::new();
        let inner = width.saturating_sub(4).max(8);

        // Title row: an accent bar, the title, a rule, the badge.
        let title_w = inner.saturating_sub(
            self.badge
                .as_ref()
                .map(|b| theme::width(b) + 2)
                .unwrap_or(0),
        );
        let mut head: Vec<Span<'static>> = vec![
            Span::styled(theme::BAR, theme::accent(ui)),
            Span::styled(" ", theme::dim(ui)),
            Span::styled(theme::fit_words(&self.title, title_w), theme::heading(ui)),
        ];
        if let Some(badge) = &self.badge {
            let used = 2 + theme::width(&self.title) + 2;
            if width > used + theme::width(badge) + 2 {
                head.push(Span::styled(
                    " ".repeat(width.saturating_sub(used + theme::width(badge))),
                    theme::dim(ui),
                ));
                head.push(Span::styled(badge.clone(), theme::value_alt(ui)));
            }
        }
        out.push(Line::from(head));
        out.push(Line::from(Span::styled(
            theme::rule(width.saturating_sub(2)),
            theme::dim(ui),
        )));

        for row in &self.rows {
            match row {
                Row::Heading(text) => {
                    out.push(Line::from(vec![
                        Span::styled("  ", theme::dim(ui)),
                        Span::styled(text.clone(), theme::heading(ui)),
                    ]));
                }
                Row::KeyValue { key, value, tone } => {
                    let key_w = 16usize.min(inner / 3);
                    out.push(Line::from(vec![
                        Span::styled("    ", theme::dim(ui)),
                        Span::styled(
                            format!("{:<key_w$}", theme::fit_words(key, key_w)),
                            theme::label(ui),
                        ),
                        Span::styled(
                            theme::fit_words(value, inner.saturating_sub(key_w + 2)),
                            tone_style(ui, *tone),
                        ),
                    ]));
                }
                Row::Text { text, tone } => {
                    // The continuation line is indented two columns deeper
                    // than the first, so the wrap width has to leave room for
                    // the deeper indent: otherwise the second line of a
                    // paragraph runs one column past the edge.
                    for (i, chunk) in wrap(text, inner.saturating_sub(2)).into_iter().enumerate() {
                        let lead = if i == 0 { "    " } else { "      " };
                        out.push(Line::from(vec![
                            Span::styled(lead, theme::dim(ui)),
                            Span::styled(chunk, tone_style(ui, *tone)),
                        ]));
                    }
                }
                Row::Item {
                    marker,
                    label,
                    value,
                    tone,
                } => {
                    // The label and the value share the row. When the row is
                    // narrow the label keeps the first half and the value
                    // takes the rest; neither is allowed to run past the
                    // edge, because an overflowing row pushes the card's
                    // right-hand column off the screen.
                    let marker_w = theme::width(marker) + 1;
                    let avail = inner.saturating_sub(marker_w);
                    let label_w = theme::width(label).min(avail / 2).max(1);
                    let value_w = avail.saturating_sub(label_w + 2);
                    let mut spans = vec![
                        Span::styled("    ", theme::dim(ui)),
                        Span::styled(format!("{marker} "), theme::dim(ui)),
                        Span::styled(theme::fit_words(label, label_w), tone_style(ui, *tone)),
                    ];
                    if let Some(v) = value {
                        spans.push(Span::styled("  ", theme::dim(ui)));
                        spans.push(Span::styled(
                            theme::fit_words(v, value_w),
                            theme::value_alt(ui),
                        ));
                    }
                    out.push(Line::from(spans));
                }
            }
        }

        if let Some(footer) = &self.footer {
            out.push(Line::from(Span::styled(
                theme::rule(width.saturating_sub(2)),
                theme::dim(ui),
            )));
            for (i, chunk) in wrap(footer, inner.saturating_sub(2))
                .into_iter()
                .enumerate()
            {
                let lead = if i == 0 { "  " } else { "    " };
                out.push(Line::from(vec![
                    Span::styled(lead, theme::dim(ui)),
                    Span::styled(chunk, theme::dim(ui)),
                ]));
            }
        }
        out
    }
}

/// The style for a tone.
fn tone_style(ui: &Style, tone: Tone) -> ratatui::style::Style {
    match tone {
        Tone::Plain => theme::ink(ui),
        Tone::Muted => theme::dim(ui),
        Tone::Accent => theme::accent(ui),
    }
}

/// Wrap a paragraph into lines of at most `width` display columns.
///
/// The shared wrapping helper lives in the style module; this is the card's
/// thin wrapper so the card does not depend on the CLI's own wrap settings.
fn wrap(text: &str, width: usize) -> Vec<String> {
    crate::style::wrap_cols(text, width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn plain(ui: &Style, width: usize) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(width as u16, 40)).unwrap();
        t.draw(|f| {
            let card = Card::new("Title")
                .badge("v1")
                .row(Row::Heading("Section".into()))
                .row(Row::KeyValue {
                    key: "model".into(),
                    value: "deepseek-chat".into(),
                    tone: Tone::Plain,
                })
                .row(Row::Text {
                    text: "a sentence that is quite long and must wrap somewhere sensible".into(),
                    tone: Tone::Muted,
                })
                .footer("footer");
            f.render_widget(
                ratatui::widgets::Paragraph::new(card.lines(ui, width)),
                f.area(),
            );
        })
        .unwrap();
        let buf = t.backend().buffer();
        (0..40)
            .map(|y| {
                let mut line = String::new();
                for x in 0..width as u16 {
                    line.push_str(buf[(x, y)].symbol());
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn a_card_never_exceeds_its_width() {
        let ui = crate::style::Style::detect();
        for w in [40usize, 60, 80] {
            for line in plain(&ui, w) {
                assert!(
                    theme::width(&line) <= w,
                    "a {w}-column card overflowed: {line:?}"
                );
            }
        }
    }

    #[test]
    fn a_card_has_a_title_a_rule_and_a_footer() {
        let ui = crate::style::Style::detect();
        let lines = plain(&ui, 60);
        assert!(lines[0].contains("Title"), "{lines:?}");
        assert!(lines[0].contains("v1"), "{lines:?}");
        assert!(lines[1].contains("\u{2500}"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("Section")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("deepseek-chat")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("footer")), "{lines:?}");
    }
}
