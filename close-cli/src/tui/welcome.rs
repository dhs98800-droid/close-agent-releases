//! The empty-state screen.
//!
//! A terminal that opens on an empty rectangle reads as a program that has
//! not started yet. The desktop app opens on a welcome card; the terminal
//! opened on nothing at all, and the first thing the user had to do was guess
//! that `i` starts typing.
//!
//! This module draws that card: what the program is, where it is running,
//! what it can do, and the three keys that matter. It is drawn only while the
//! conversation is empty, so it costs nothing once the work starts.
//!
//! The content is deliberately short. A welcome screen that lists every
//! command is a manual, and the user still has to read the manual to find the
//! three keys. The card names the three keys and points at `/help` for the
//! rest.

use ratatui::text::Line;

use crate::style::Style;
use crate::tui::cards::{Card, Row, Tone};
use crate::tui::theme;

/// The welcome card.
///
/// `cwd` is the working directory the agent will act in; `model` is the
/// model the status bar already reports. Both are shown because they are the
/// two facts that change what the user should type next.
pub fn card(
    ui: &Style,
    width: usize,
    model: &str,
    cwd: &str,
    session: &str,
    needs_setup: bool,
) -> Vec<Line<'static>> {
    let mut card = Card::new("Close Agent").badge(format!("v{}", env!("CARGO_PKG_VERSION")));

    card = card.row(Row::Text {
        text: "A terminal agent: it reads, edits and runs commands in the working directory, and asks before anything risky.".to_string(),
        tone: Tone::Muted,
    });

    card = card.row(Row::KeyValue {
        key: "model".to_string(),
        value: if model.is_empty() {
            "loading".to_string()
        } else {
            model.to_string()
        },
        tone: Tone::Accent,
    });
    card = card.row(Row::KeyValue {
        key: "workspace".to_string(),
        value: theme::path_label(cwd),
        tone: Tone::Plain,
    });
    if !session.is_empty() {
        card = card.row(Row::KeyValue {
            key: "conversation".to_string(),
            value: session.to_string(),
            tone: Tone::Plain,
        });
    }

    // v5.3.1: first-run guidance. The desktop app opens a three-step
    // wizard when no model is configured; the terminal has no wizard, so the
    // empty state names the exact command that configures one. Without this
    // the terminal started on the built-in mock provider and the user had
    // no idea why nothing answered.
    if needs_setup {
        card = card.row(Row::Heading("Set up a model first".to_string()));
        for (key, what) in [
            (
                "/models add <name> <base_url> <api_key> <model>",
                "write a model profile into config.toml",
            ),
            ("/models list", "see the profiles you already have"),
        ] {
            card = card.row(Row::Item {
                marker: theme::BOX.to_string(),
                label: key.to_string(),
                value: Some(what.to_string()),
                tone: Tone::Accent,
            });
        }
        card = card.row(Row::Text {
            text: "No model is configured, so this terminal is talking to its built-in mock. Nothing leaves this machine until you add one.".to_string(),
            tone: Tone::Muted,
        });
    }

    card = card.row(Row::Heading("Start here".to_string()));
    for (key, what) in [
        ("i", "type a message and press Enter"),
        ("?", "every key and every command"),
        ("/help", "the same list, as commands"),
    ] {
        card = card.row(Row::Item {
            marker: theme::BOX.to_string(),
            label: key.to_string(),
            value: Some(what.to_string()),
            tone: Tone::Accent,
        });
    }
    card = card.row(Row::Heading("Commands worth knowing".to_string()));
    for (key, what) in [
        ("/sessions", "open a conversation you had before"),
        ("/settings", "model, sandbox, reasoning, effort"),
        ("/automation", "schedules, goals, team tasks, workflows"),
        ("/atelier", "Atelier missions and their ledger"),
        ("/doctor", "check the local install"),
    ] {
        card = card.row(Row::Item {
            marker: theme::BULLET.to_string(),
            label: key.to_string(),
            value: Some(what.to_string()),
            tone: Tone::Plain,
        });
    }

    card = card.footer("Everything above is also a command: press ? for the full key map.");
    card.lines(ui, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_welcome_names_the_three_keys_that_matter() {
        let ui = crate::style::Style::detect();
        let text: String = card(&ui, 80, "m", "/tmp", "", false)
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("i"), "{text}");
        assert!(text.contains("?"), "{text}");
        assert!(text.contains("/help"), "{text}");
    }

    /// The empty-transcript contract: the welcome must not introduce a word
    /// the transcript tests treat as a plan or a receipt.
    #[test]
    fn the_welcome_does_not_smuggle_in_a_plan_or_a_receipt() {
        let ui = crate::style::Style::detect();
        let text: String = card(&ui, 80, "m", "/tmp", "", false)
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("Plan"), "{text}");
        assert!(!text.contains("Ran "), "{text}");
        assert!(!text.contains(" total"), "{text}");
    }

    #[test]
    fn the_welcome_fits_a_narrow_terminal() {
        let ui = crate::style::Style::detect();
        for w in [40usize, 60, 80] {
            for line in card(&ui, w, "m", "/tmp", "", false) {
                let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                assert!(
                    theme::width(&plain) <= w,
                    "the welcome overflowed {w} columns: {plain:?}"
                );
            }
        }
    }
}
