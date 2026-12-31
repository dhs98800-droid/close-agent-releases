//! The help overlay's content.
//!
//! The old help was one long list of twenty-one keys and then one long list
//! of thirty-three commands. Both were correct and neither was readable: the
//! keys were in the order they had been added over two years, and nothing
//! said which of them were about typing, which were about navigation and
//! which were about the panels.
//!
//! This module builds the overlay's lines: the keys in named groups, a short
//! "about this build" block, and the commands in registry order (the order is
//! the order the reader learns them in, and the completion list uses it too).
//!
//! Every row must be true of the binary in this build. A key that does
//! nothing is worse than no row at all.

use ratatui::text::{Line, Span};

use crate::style::Style;
use crate::tui::commands;
use crate::tui::theme;

/// The facts about this build the help screen shows.
#[derive(Clone, Default)]
pub struct About {
    /// The version string.
    pub version: String,
    /// The working directory the agent acts in.
    pub workspace: String,
    /// Where sessions and the ledger live.
    pub data_dir: String,
    /// The model the status bar reports.
    pub model: String,
}

/// The key groups, in the order the reader meets them.
///
/// The order is a reading order: write, look around, open a panel, leave.
/// The keys inside a group are the ones that answer one question.
const KEY_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "Writing",
        &[
            ("i", "type a message (start with / for a command)"),
            ("Enter", "send"),
            ("Alt+Enter", "newline"),
            ("Esc", "leave the composer; while a turn runs, stop it (idle: collapse panels)"),
        ],
    ),
    (
        "Looking around",
        &[
            ("j k", "move through the transcript (arrows, PgUp/PgDn)"),
            (
                "\u{2191} \u{2193} PgUp PgDn",
                "scroll the transcript, Home / End",
            ),
            ("/", "filter the transcript \u{2014} Esc clears the query"),
            ("J K", "scroll a long task list"),
        ],
    ),
    (
        "Folding",
        &[
            ("Space / Enter", "fold or expand every activity block"),
            ("[ ]", "focus the previous / next activity block"),
            ("e", "fold or expand the focused block"),
            ("Tab", "plan / build (plan is read-only)"),
        ],
    ),
    (
        "Panels",
        &[
            (
                "s",
                "conversations \u{2014} open \u{00b7} new \u{00b7} delete",
            ),
            (
                ",",
                "settings \u{2014} model \u{00b7} sandbox \u{00b7} mode",
            ),
            ("?", "this help"),
        ],
    ),
    (
        "Session",
        &[
            ("Ctrl+N", "new conversation"),
            ("Tab (/)", "complete a slash command"),
            ("Ctrl+L", "back to the top of the transcript"),
        ],
    ),
    (
        "Leaving",
        &[
            ("q", "quit"),
            ("Ctrl+C", "stop the running turn and its Atelier mission; again (or idle) quits"),
        ],
    ),
];

/// The width of the key column.
const KEY_W: usize = 17;

/// Build the overlay's lines.
///
/// `width` is the number of columns the overlay may use. Every line it
/// returns fits inside that width.
pub fn lines(ui: &Style, width: usize, about: &About) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let inner = width.saturating_sub(4).max(20);

    out.push(section(ui, "Keys", width));

    for (group, keys) in KEY_GROUPS {
        out.push(Line::from(vec![
            Span::styled("  ", theme::dim(ui)),
            Span::styled(group.to_string(), theme::heading(ui)),
        ]));
        for (key, what) in keys.iter() {
            let key_text = format!("{:<KEY_W$}", theme::fit_words(key, KEY_W));
            let what_w = inner.saturating_sub(KEY_W);
            out.push(Line::from(vec![
                Span::styled("    ", theme::dim(ui)),
                Span::styled(key_text, theme::accent(ui)),
                Span::styled(theme::fit_words(what, what_w), theme::ink(ui)),
            ]));
        }
    }

    out.push(Line::from(Span::styled(
        theme::rule(width.saturating_sub(2)),
        theme::dim(ui),
    )));
    out.push(section(ui, "About this build", width));
    for (key, value) in [
        ("Version", about.version.as_str()),
        ("Workspace", about.workspace.as_str()),
        ("Data directory", about.data_dir.as_str()),
        ("Model", about.model.as_str()),
    ] {
        let value = if key == "Workspace" || key == "Data directory" {
            theme::path_label(value)
        } else {
            value.to_string()
        };
        if value.is_empty() {
            continue;
        }
        out.push(Line::from(vec![
            Span::styled("    ", theme::dim(ui)),
            Span::styled(format!("{:<KEY_W$}", key), theme::label(ui)),
            Span::styled(
                theme::fit_words(&value, inner.saturating_sub(KEY_W)),
                theme::value_alt(ui),
            ),
        ]));
    }

    out.push(Line::from(Span::styled(
        theme::rule(width.saturating_sub(2)),
        theme::dim(ui),
    )));
    out.push(section(ui, "Diagnostics", width));
    for (key, what) in [
        ("close self-test", "check that the local install runs"),
        (
            "close doctor",
            "config, database, providers, tools, sandbox",
        ),
        ("/doctor", "the same report, from inside this terminal"),
    ] {
        out.push(Line::from(vec![
            Span::styled("    ", theme::dim(ui)),
            Span::styled(format!("{:<KEY_W$}", key), theme::accent(ui)),
            Span::styled(
                theme::fit_words(what, inner.saturating_sub(KEY_W)),
                theme::ink(ui),
            ),
        ]));
    }

    out.push(Line::from(Span::styled(
        theme::rule(width.saturating_sub(2)),
        theme::dim(ui),
    )));
    out.push(section(ui, "Commands", width));

    let usage_w = 24usize.min(inner / 2);
    let summary_w = inner.saturating_sub(usage_w + 2);
    for (usage, summary) in commands::help_rows() {
        out.push(Line::from(vec![
            Span::styled("    ", theme::dim(ui)),
            Span::styled(
                format!("{:<usage_w$}", theme::fit_words(&usage, usage_w)),
                theme::accent(ui),
            ),
            Span::styled(theme::fit_words(&summary, summary_w), theme::ink(ui)),
        ]));
    }

    out
}

/// A section heading with a rule that fills the rest of the row.
///
/// The rule and the heading share the row between them: the heading takes
/// what it needs, the rule takes the rest, and the two never overlap.
fn section(ui: &Style, title: &str, width: usize) -> Line<'static> {
    let mut spans = vec![
        Span::styled("  ", theme::dim(ui)),
        Span::styled(title.to_string(), theme::heading(ui)),
    ];
    let used = 2 + theme::width(title);
    let avail = width.saturating_sub(used + 1);
    spans.push(Span::styled(" ", theme::dim(ui)));
    spans.push(Span::styled(theme::rule(avail), theme::dim(ui)));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_names_both_sections() {
        let ui = crate::style::Style::detect();
        let about = About {
            version: "5.3.0".into(),
            workspace: "/tmp".into(),
            data_dir: "/tmp/data".into(),
            model: "qa-stub".into(),
        };
        let text: String = lines(&ui, 70, &about)
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Keys"), "{text}");
        assert!(text.contains("Commands"), "{text}");
        assert!(text.contains("About this build"), "{text}");
        assert!(text.contains("/compact"), "{text}");
        assert!(text.contains("/changes"), "{text}");
        assert!(text.contains("5.3.0"), "{text}");
    }

    #[test]
    fn the_help_never_overflows_its_width() {
        let ui = crate::style::Style::detect();
        let about = About {
            version: "5.3.0".into(),
            workspace: "/a/very/long/path/that/keeps/going".into(),
            data_dir: "/another/long/path".into(),
            model: "a-model-with-a-long-name".into(),
        };
        for w in [40usize, 66, 80] {
            for line in lines(&ui, w, &about) {
                let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(
                    theme::width(&plain) <= w,
                    "the help overflowed {w} columns: {plain:?}"
                );
            }
        }
    }
}
