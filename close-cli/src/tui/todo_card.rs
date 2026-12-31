//! The task-list panel.
//!
//! The checklist is the one panel the user watches *while* the model works,
//! so it has to read at a glance: how far along it is, what is happening now,
//! and what is left. The old panel drew a header, a bullet and a tick, and
//! the reader had to count the ticks to know the progress.
//!
//! The panel now carries a meter next to the counts, and the step that is
//! running is the only thing in accent colour. Nothing else changes: the
//! header keeps its exact words (`Task list \u{00b7} N/M complete`) because
//! that string is what the panel's tests, and the eye, expect.

use ratatui::style::Modifier;
use ratatui::text::Span;

use crate::style::Style;
use crate::tui::theme;

/// How many columns the meter may use at most.
///
/// A meter wider than this stops being a glance and starts being a chart.
const METER_MAX: usize = 12;

/// The progress meter for the task list.
///
/// Returns `None` when there is no room for it: a meter that would push the
/// window counter off the edge is worse than no meter.
pub fn meter_span(ui: &Style, done: usize, total: usize, width: usize) -> Option<Span<'static>> {
    if total == 0 {
        return None;
    }
    let cells = METER_MAX.min(width.saturating_sub(8));
    if cells < 4 {
        return None;
    }
    let fraction = done as f64 / total as f64;
    Some(Span::styled(
        format!(" \u{00b7} {}", theme::meter(fraction, cells)),
        theme::accent(ui).add_modifier(Modifier::DIM),
    ))
}

/// The marker and style for one step.
///
/// The running step is the only one in accent colour: the eye finds it
/// without reading the text, which is the whole point of a checklist that
/// updates while you are doing something else.
pub fn step_marker(ui: &Style, status: &str) -> (&'static str, ratatui::style::Style) {
    match status {
        "completed" => (theme::TICK, theme::dim(ui)),
        "in_progress" => (theme::BOX, theme::accent(ui).add_modifier(Modifier::BOLD)),
        "cancelled" => (theme::CROSS, theme::dim(ui)),
        _ => (theme::BOX, theme::dim(ui)),
    }
}

/// The style for a step's text.
pub fn step_text(ui: &Style, status: &str) -> ratatui::style::Style {
    match status {
        "in_progress" => theme::accent(ui),
        "completed" | "cancelled" => theme::dim(ui),
        _ => theme::value_alt(ui),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meter_appears_only_when_it_fits() {
        let ui = crate::style::Style::detect();
        assert!(meter_span(&ui, 1, 4, 80).is_some());
        // No room: no meter, and never a panic.
        assert!(meter_span(&ui, 1, 4, 10).is_none());
        assert!(meter_span(&ui, 0, 0, 80).is_none());
    }

    #[test]
    fn the_meter_reflects_the_finished_fraction() {
        let ui = crate::style::Style::detect();
        let span = meter_span(&ui, 2, 4, 80).unwrap();
        let text: String = span.content.as_ref().to_string();
        // Two of four done: the meter is half filled.
        assert!(text.contains('\u{2588}'), "{text}");
        assert!(text.contains('\u{2591}'), "{text}");
        assert_eq!(
            text.matches('\u{2588}').count(),
            text.matches('\u{2591}').count(),
            "{text}"
        );
    }

    #[test]
    fn the_running_step_is_the_accent_one() {
        let ui = crate::style::Style::detect();
        let (marker, live_marker) = step_marker(&ui, "in_progress");
        assert_eq!(marker, "\u{25a1}");
        let (_, waiting_marker) = step_marker(&ui, "pending");
        // With colour off every foreground is the same, so the difference has
        // to live in the weight: the running step is bold, a waiting one is
        // not.
        assert!(
            live_marker
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD),
            "{live_marker:?}"
        );
        assert!(
            !waiting_marker
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD),
            "{waiting_marker:?}"
        );
    }
}
