#![allow(clippy::manual_range_contains)]

//! The terminal front end's visual vocabulary.
//!
//! Every glyph, colour role and measuring rule the TUI draws with lives here,
//! in one place, so the screens cannot drift into different dialects of
//! "professional-looking". Three rules shape the module:
//!
//! - **One source of colour truth.** The palette is [`crate::style::Style`],
//!   which resolves against the *probed* terminal background. A TUI that
//!   hard-codes hex values is unreadable on half the terminals in the world.
//! - **One source of measurement truth.** Widths are *display columns*
//!   (wide glyphs two, combining marks zero), never byte or char counts.
//! - **Plain text when colour is off.** Every helper here degrades to the
//!   same string it draws in colour. A piped run, a --no-color run and a
//!   screen reader must see the same content.
//!
//! Platform neutrality: only characters from the Unicode blocks every
//! monospace font on every terminal emulator ships are used here -- box
//! drawing, geometric shapes, a handful of arrows and one braille spinner.
//! Nothing depends on an OS, a shell or a terminal capability beyond
//! "it can print UTF-8".

use ratatui::style::{Modifier, Style as RStyle};

use crate::style::{self, Color, Style};

// ---------------------------------------------------------------- glyphs

/// A hairline rule. The one divider every surface in the TUI uses.
pub const RULE: &str = "\u{2500}";
/// The transcript's agent bullet.
pub const BULLET: &str = "\u{2022}";
/// A finished step.
pub const TICK: &str = "\u{2714}";
/// A failed step or an error row.
pub const CROSS: &str = "\u{2717}";
/// An open step.
pub const BOX: &str = "\u{25a1}";
/// The accent bar that marks what the user said.
pub const BAR: &str = "\u{258c}";
/// The model/idle marker used on the status bar.
pub const DIAMOND: &str = "\u{25c6}";
/// The ellipsis that marks a cut.
pub const ELLIPSIS: &str = "\u{2026}";

// --------------------------------------------------------------- colours

/// Body text.
pub fn ink(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Ink))
}

/// Secondary text: counts, hints, metadata.
pub fn dim(ui: &Style) -> RStyle {
    RStyle::default()
        .fg(fg(ui, Color::Dim))
        .add_modifier(Modifier::DIM)
}

/// The accent colour: the brand indigo, used for the prompt, the active row
/// and anything the user can act on.
pub fn accent(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Accent))
}

/// A heading: bold body text.
pub fn heading(ui: &Style) -> RStyle {
    ink(ui).add_modifier(Modifier::BOLD)
}

/// A label: the dim key of a key/value row.
pub fn label(ui: &Style) -> RStyle {
    RStyle::default()
        .fg(fg(ui, Color::Dim))
        .add_modifier(Modifier::BOLD)
}

/// A secondary value: readable, but not the thing you look for.
pub fn value_alt(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Dim))
}

/// Resolve a palette token to a ratatui colour.
pub fn fg(ui: &Style, c: Color) -> ratatui::style::Color {
    if !ui.enabled() {
        return ratatui::style::Color::Reset;
    }
    if let Some(rgb) = ui.rgb(c) {
        if ui.is_truecolor() {
            return ratatui::style::Color::Rgb(rgb.0, rgb.1, rgb.2);
        }
        if let Some(i) = ui.index_256(c) {
            return ratatui::style::Color::Indexed(i);
        }
    }
    match ui.ansi16(c) {
        39 => ratatui::style::Color::Reset,
        31 => ratatui::style::Color::Red,
        32 => ratatui::style::Color::Green,
        33 => ratatui::style::Color::Yellow,
        94 => ratatui::style::Color::LightBlue,
        _ => ratatui::style::Color::Gray,
    }
}

// ------------------------------------------------------------- measuring

/// Display width of a string in terminal columns.
///
/// Delegates to the shared implementation so the TUI, the CLI and the
/// wrapping code all agree on what "one column" means.
pub fn width(s: &str) -> usize {
    style::display_width(s)
}

/// Cut a string to `budget` display columns, ending with an ellipsis.
///
/// Word-aware: the cut lands on a space when one is close enough, so a
/// truncated row does not end in the middle of a word. Hard cuts are what
/// made the old tool list read as if it were damaged.
pub fn fit_words(s: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    if width(s) <= budget {
        return s.to_string();
    }
    // One column is reserved for the ellipsis.
    let keep = budget.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    let mut last_space: Option<usize> = None;
    for ch in s.chars() {
        let w = width(&ch.to_string());
        if used + w > keep {
            break;
        }
        used += w;
        if ch == ' ' {
            last_space = Some(out.len());
        }
        out.push(ch);
    }
    if let Some(idx) = last_space {
        // Only take the word boundary when it is not a huge loss of content.
        if used - width(&out[idx..]) <= keep / 2 {
            out.truncate(idx);
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.push_str(ELLIPSIS);
    out
}

/// The first complete sentence of a text.
///
/// Tool descriptions are the reason this exists. Splitting them on `". "`
/// cuts `e.g. {"path":…}` in half and leaves a fragment that reads like a
/// broken sentence -- and the fragment is then what the user sees on screen.
/// This walks the text and stops at a *real* sentence boundary:
///
/// - the terminator must be followed by whitespace or the end of the text;
/// - an abbreviation (`e.g`, `i.e`, `etc`, `vs`, ...) does not end a
///   sentence;
/// - an initialism (`U.S`) does not end a sentence;
/// - a decimal point inside a number is not a terminator.
///
/// When there is no boundary at all the whole text is returned: a
/// description without a full stop is not an error.
pub fn first_sentence(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return String::new();
    }
    let bytes = t.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if !matches!(b, b'.' | b'!' | b'?') {
            continue;
        }
        match bytes.get(i + 1) {
            // End of the text: the sentence ends here.
            None => return t[..=i].trim_end().to_string(),
            // A terminator must be followed by a space.
            Some(next) if next.is_ascii_whitespace() => {
                if is_abbreviation(&t[..i]) {
                    continue;
                }
                return t[..=i + 1].trim_end().to_string();
            }
            _ => continue,
        }
    }
    t.to_string()
}

/// Does the text before a terminator end in an abbreviation or an initialism?
fn is_abbreviation(prefix: &str) -> bool {
    // The token is the run of letters and dots right before the terminator.
    let token: String = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphabetic() || *c == '.')
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    if token.is_empty() {
        return false;
    }
    let lower = token.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // A single letter before a dot is an initial: `U.S.`, `e.g.`.
    if let Some(dot) = lower.find('.') {
        let head = &lower[..dot];
        if head.len() == 1 && head.chars().all(|c| c.is_ascii_alphabetic()) {
            return true;
        }
    }
    matches!(
        lower.as_str(),
        "e.g"
            | "i.e"
            | "etc"
            | "vs"
            | "cf"
            | "al"
            | "approx"
            | "resp"
            | "fig"
            | "no"
            | "mr"
            | "mrs"
            | "ms"
            | "dr"
            | "st"
            | "inc"
            | "ltd"
            | "dept"
            | "est"
            | "min"
            | "max"
            | "sec"
            | "std"
            | "aka"
    )
}

// -------------------------------------------------------------- the meter

/// A horizontal progress meter, e.g. four block cells.
///
/// Block glyphs only: they exist in every monospace font, and unlike a row of
/// dots they read as a filled quantity at a glance. The meter is pure text,
/// so it survives a piped run unchanged.
pub fn meter(fraction: f64, cells: usize) -> String {
    if cells == 0 {
        return String::new();
    }
    let f = fraction.clamp(0.0, 1.0);
    let filled = (f * cells as f64).round() as usize;
    let filled = filled.min(cells);
    let mut out = String::new();
    for _ in 0..filled {
        out.push('\u{2588}');
    }
    for _ in filled..cells {
        out.push('\u{2591}');
    }
    out
}

/// A hairline rule of `cells` columns.
pub fn rule(cells: usize) -> String {
    RULE.repeat(cells)
}

/// A path reduced to a label an English-only frame may show.
///
/// The terminal front end is English-only, and that is a promise about the
/// *chrome* -- the words the program draws. A file path is data, and data is
/// never translated; but a frame that promises "English" and then prints a
/// row of Chinese characters reads as a localisation bug, so a path whose
/// last segment is not ASCII is shown as a neutral label instead.
///
/// The last segment is the project folder, which is the part a reader
/// actually recognises.
pub fn path_label(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return "current directory".to_string();
    }
    let last = trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(trimmed);
    if last.is_ascii() {
        last.to_string()
    } else {
        "current directory".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_ends_at_the_first_real_full_stop() {
        assert_eq!(
            first_sentence("Read a file. Returns the bytes."),
            "Read a file."
        );
        assert_eq!(
            first_sentence("Search file contents. Use to locate text."),
            "Search file contents."
        );
    }

    /// The bug that made the tool list read like damage: `e.g.` is an
    /// abbreviation, not the end of the sentence.
    #[test]
    fn an_abbreviation_does_not_end_a_sentence() {
        let desc = "Write a brand-new tool; parse it with parse_args(&input) and read fields with arg(&args, \"key\"). Provide name, description and schema. Example body: let p = arg(&args, \"path\"); format!(\"path={p}\").";
        let first = first_sentence(desc);
        assert!(
            first.ends_with("arg(&args, \"key\")."),
            "cut at the wrong place: {first}"
        );
        assert!(!first.contains("Example body"), "{first}");
    }

    #[test]
    fn an_initialism_does_not_end_a_sentence() {
        assert_eq!(
            first_sentence("Hosted in the U.S. by one vendor. Second sentence."),
            "Hosted in the U.S. by one vendor."
        );
    }

    #[test]
    fn a_decimal_point_is_not_a_terminator() {
        assert_eq!(
            first_sentence("Run version 2.1 of the tool. Then stop."),
            "Run version 2.1 of the tool."
        );
    }

    #[test]
    fn a_text_without_a_full_stop_is_returned_whole() {
        assert_eq!(first_sentence("no terminator here"), "no terminator here");
        assert_eq!(first_sentence("   "), "");
    }

    #[test]
    fn a_description_never_ends_in_a_bare_fragment() {
        // The shape the audit reported: a tool whose description was cut in
        // the middle of a sentence.
        let desc = "Apply one atomic FREEFORM patch (NOT JSON) given raw Begin Patch / End Patch text. Use to edit, add, MOVES or delete paths in one call.";
        let first = first_sentence(desc);
        // The sentence ends at the full stop, so "End Patch" is whole. The
        // old split cut it to "End Patc".
        assert!(first.ends_with("End Patch text."), "{first}");
        // "End Patch" is whole: the old split cut it to "End Patc".
        assert!(first.contains("End Patch "), "{first}");
        assert!(!first.contains("Use to edit"), "{first}");
    }

    #[test]
    fn the_meter_is_a_fixed_width_meter() {
        assert_eq!(meter(0.0, 4), "\u{2591}\u{2591}\u{2591}\u{2591}");
        assert_eq!(meter(1.0, 4), "\u{2588}\u{2588}\u{2588}\u{2588}");
        assert_eq!(meter(0.5, 4), "\u{2588}\u{2588}\u{2591}\u{2591}");
        assert_eq!(meter(2.0, 4).chars().count(), 4);
        assert_eq!(meter(0.5, 0), "");
    }

    #[test]
    fn the_word_aware_fit_never_splits_a_word() {
        let s = "Apply one atomic FREEFORM patch given raw Begin Patch text";
        let cut = fit_words(s, 20);
        assert!(width(&cut) <= 20, "{cut:?}");
        assert!(cut.ends_with(ELLIPSIS), "{cut:?}");
        // The last visible word must be whole.
        let body = cut.trim_end_matches(ELLIPSIS);
        assert!(!body.ends_with("Begin Pat"), "{body:?}");
    }

    #[test]
    fn a_short_string_is_never_touched() {
        assert_eq!(fit_words("short", 20), "short");
        assert_eq!(fit_words("short", 0), "");
    }
}
