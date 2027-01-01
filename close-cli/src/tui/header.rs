//! The header: who this is, which conversation is open, and where.
//!
//! The header used to be three rows of block art and a brand line, which
//! spent four of the twenty rows a small terminal has on decoration and
//! carried no information at all. The shape now adapts to the frame:
//!
//! - a tall, wide frame gets the wordmark, the brand line, the open
//!   conversation on the right of it, and a rule that separates the chrome
//!   from the work;
//! - a normal frame gets the wordmark and the brand line;
//! - a small frame gets the one-line brand, and nothing else.
//!
//! The rule is what makes the top read as a *header* rather than as a
//! leftover. A header without a rule looks like the first message of the
//! conversation, and the eye has to work out where the chrome stops.

use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::style::Style;
use crate::tui::theme;

/// The wordmark, one 4-column cell per letter, three rows tall.
///
/// Cells are padded inside the glyph table rather than joined with separators,
/// so every row is exactly the same width by construction -- a ragged right
/// edge is the one thing that makes block art look broken.
const GLYPHS: [[&str; 3]; 5] = [
    ["█▀▀  ", "█    ", "▀▀▀  "], // c
    ["█    ", "█    ", "▀▀▀  "], // l
    ["█▀▀█ ", "█  █ ", "▀▀▀▀ "], // o
    ["█▀▀  ", "▀▀█  ", "▀▀▀  "], // s
    ["█▀▀  ", "█▀▀  ", "▀▀▀  "], // e
];

/// Width of the wordmark in columns: five cells of four ink columns plus one
/// separator, so the letters never touch.
const WORDMARK_W: usize = 5 * 5;

/// Is there room for the wordmark in this frame?
///
/// It is the only decoration that costs vertical space, so it yields to the
/// transcript: below 12 rows total, or 20 columns, the one-line
/// `>_ Close Agent` is shown instead of a clipped logo. The test is on the
/// WHOLE frame -- asking the 4-row header it was just allocated always
/// answers "no".
pub fn fits_wordmark(frame: Rect) -> bool {
    (frame.width as usize) >= WORDMARK_W && frame.height >= 12
}

/// Is there room for the extra header row (the rule)?
///
/// Only when the frame can spare it. A 20-row terminal cannot: the footer
/// and the transcript already fill it, and the rule would push the first
/// message off the top.
fn fits_rule(frame: Rect) -> bool {
    frame.height >= 24 && (frame.width as usize) >= 72
}

/// How many rows the header takes.
pub fn height(frame: Rect) -> u16 {
    if !fits_wordmark(frame) {
        1
    } else if fits_rule(frame) {
        5
    } else {
        4
    }
}

/// The three rows of `close`.
pub fn wordmark_rows() -> [String; 3] {
    let mut rows: [String; 3] = Default::default();
    for (line, row) in rows.iter_mut().enumerate().take(3) {
        for glyph in GLYPHS.iter() {
            row.push_str(glyph[line]);
        }
        *row = row.trim_end().to_string();
    }
    rows
}

/// The brand line: `>_ Close Agent (v5.3.1)`, with the open conversation on
/// the right when there is room for both.
///
/// The conversation title is the one fact the header can add that the status
/// bar does not already carry, and it is the fact a user with three
/// conversations open needs most.
pub fn brand_line(ui: &Style, width: usize, session: &str) -> Line<'static> {
    let left = format!(">_ Close Agent (v{})", env!("CARGO_PKG_VERSION"));
    let mut spans = vec![
        Span::styled(">_ ", theme::accent(ui).add_modifier(Modifier::BOLD)),
        Span::styled("Close Agent", theme::heading(ui)),
        Span::styled(format!(" (v{})", env!("CARGO_PKG_VERSION")), theme::dim(ui)),
    ];
    let used = theme::width(&left);
    let title = session.trim();
    if !title.is_empty() {
        let badge = theme::fit_words(title, width.saturating_sub(used + 4));
        let badge_w = theme::width(&badge);
        if width > used + badge_w + 3 {
            spans.push(Span::styled(
                " ".repeat(width - used - badge_w),
                theme::dim(ui),
            ));
            spans.push(Span::styled(badge, theme::value_alt(ui)));
        }
    } else if width > used + 2 {
        spans.push(Span::styled(" ".repeat(width - used), theme::dim(ui)));
    }
    Line::from(spans)
}

/// The rule that closes the header.
pub fn rule_line(ui: &Style, width: usize) -> Line<'static> {
    Line::from(Span::styled(theme::rule(width), theme::dim(ui)))
}

/// Draw the whole header into the area it was given.
///
/// The area is always `header::height(frame)` rows tall, so the caller never
/// has to know how the header decided to look.
pub fn render(frame: Rect, area: Rect, ui: &Style, session: &str) -> Vec<Line<'static>> {
    let width = area.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    if fits_wordmark(frame) {
        for row in wordmark_rows() {
            lines.push(Line::from(Span::styled(
                row,
                theme::accent(ui).add_modifier(Modifier::BOLD),
            )));
        }
        lines.push(brand_line(ui, width, session));
        if fits_rule(frame) {
            lines.push(rule_line(ui, width));
        }
    } else {
        lines.push(brand_line(ui, width, session));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wordmark_rows_are_all_the_same_width() {
        let rows = wordmark_rows();
        assert_eq!(rows[0].chars().count(), rows[1].chars().count());
        assert_eq!(rows[1].chars().count(), rows[2].chars().count());
        assert!(rows[0].starts_with("█▀▀"));
        assert!(rows[0].ends_with("█▀▀"));
    }

    #[test]
    fn a_small_frame_gets_the_one_line_brand() {
        assert_eq!(height(Rect::new(0, 0, 80, 8)), 1);
        assert_eq!(height(Rect::new(0, 0, 18, 24)), 1);
    }

    #[test]
    fn a_normal_frame_gets_the_wordmark_and_the_brand() {
        assert_eq!(height(Rect::new(0, 0, 80, 20)), 4);
        assert_eq!(height(Rect::new(0, 0, 80, 23)), 4);
    }

    #[test]
    fn a_tall_frame_gets_the_rule_too() {
        assert_eq!(height(Rect::new(0, 0, 80, 30)), 5);
        assert_eq!(height(Rect::new(0, 0, 60, 30)), 4);
    }

    #[test]
    fn the_header_never_overflows_its_width() {
        let ui = crate::style::Style::detect();
        for (w, h) in [(40u16, 30u16), (60, 30), (80, 20), (80, 30), (120, 40)] {
            let frame = Rect::new(0, 0, w, h);
            let lines = render(
                frame,
                Rect::new(0, 0, w, height(frame)),
                &ui,
                "a conversation with a long name",
            );
            for line in lines {
                let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(
                    theme::width(&plain) <= w as usize,
                    "the header overflowed {w} columns: {plain:?}"
                );
            }
        }
    }
}
