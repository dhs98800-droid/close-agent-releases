//! Terminal decoration — every ANSI sequence the *commands* print comes from here.
//!
//! The one exception is `tracing_subscriber` in `main`, which is configured to
//! write to stderr and to colour only when stderr is a terminal; it never
//! touches stdout. Both halves matter: a log line on stdout would break the
//! pipe guarantee below and corrupt `--json`.
//!
//! The rules this implements are in `docs/CLI-STYLE.md`: five primitives (`head`,
//! `row`, `kv`, `status`, `note`), a palette derived from the GUI's CSS
//! variables, and hard width control. Nothing here invents a sixth shape.
//!
//! Colour is decided once, from the environment, and then never re-checked: a
//! `Style` value carries the decision. A non-TTY (a pipe, a file, a test) gets
//! `on = false`, so `close models list > out.txt` still produces zero escape
//! sequences — that invariant is what makes the decoration safe to add to
//! commands people script against.

use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by `--no-color`. A global because the parser prints `--help` before any
/// subcommand runs, so the decision has to exist before dispatch.
static DISABLED: AtomicBool = AtomicBool::new(false);

/// Turn colour off for the rest of the process. Idempotent.
pub fn disable() {
    DISABLED.store(true, Ordering::Relaxed);
}

/// True when colour is off by flag or environment, independent of whether
/// stdout is a terminal.
///
/// `main` needs this *before* parsing: `--help` is printed by the parser, and
/// clap colours `Usage:` and the placeholders itself, so our own switch alone
/// would leave 22 sequences behind `--no-color --help`.
pub fn disabled_by_env(argv: &[String]) -> bool {
    if DISABLED.load(Ordering::Relaxed) || argv.iter().any(|a| a == "--no-color") {
        return true;
    }
    let env = |k: &str| std::env::var(k).ok();
    env("NO_COLOR").is_some_and(|v| !v.is_empty())
        || env("CLICOLOR").is_some_and(|v| v == "0")
        || env("TERM").is_some_and(|v| v == "dumb")
        || env("CLOSE_NO_COLOR").is_some_and(|v| v == "1")
}

/// Palette token.
///
/// With a known background these resolve to RGB; without one they fall back to
/// the terminal's own colours, which are legible by construction. See
/// `Style::sgr`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Color {
    /// Body text.
    Ink,
    /// Counts and secondary text.
    Dim,
    /// Success.
    Ok,
    /// Attention.
    Warn,
    /// Failure.
    Err,
    /// Emphasis, used for the active row and the prompt glyph.
    Accent,
}

impl Color {
    /// Preferred RGB on a light background (the GUI's own values).
    fn rgb_light(self) -> (u8, u8, u8) {
        match self {
            Color::Ink => (0x1d, 0x1d, 0x1f),
            Color::Dim => (0x6e, 0x6e, 0x73),
            Color::Ok => (0x3a, 0x6b, 0x4a),
            Color::Warn => (0x8b, 0x6b, 0x4a),
            Color::Err => (0x8b, 0x3a, 0x3a),
            Color::Accent => (0x4f, 0x46, 0xe5),
        }
    }

    /// Preferred RGB on a dark background.
    fn rgb_dark(self) -> (u8, u8, u8) {
        match self {
            Color::Ink => (0xe8, 0xe8, 0xed),
            Color::Dim => (0x8e, 0x8e, 0x93),
            Color::Ok => (0x7f, 0xbf, 0x8f),
            Color::Warn => (0xc9, 0xa4, 0x6a),
            Color::Err => (0xd9, 0x8a, 0x8a),
            Color::Accent => (0xa5, 0xa0, 0xff),
        }
    }

    /// The standard ANSI colour for this token, used when the background is
    /// unknown. Status colours are always ANSI: a terminal's own green/red are
    /// themed to stay legible, which a hardcoded hex is not.
    fn ansi16(self) -> u8 {
        match self {
            // 39 = default foreground; `Ink` never invents a colour.
            Color::Ink => 39,
            // 2 = faint. The terminal renders it as a fraction of the
            // foreground, so it cannot become unreadable either.
            Color::Dim => 2,
            Color::Ok => 32,
            Color::Warn => 33,
            Color::Err => 31,
            // 94 = bright blue, the nearest standard colour to the brand indigo.
            Color::Accent => 94,
        }
    }
}

/// Status symbols. Every one of them is always followed by words: colour and
/// glyph never carry the meaning alone (colour-blind users, and pipes).
pub const SYM_OK: &str = "✓";
pub const SYM_ERR: &str = "✗";
pub const SYM_WARN: &str = "!";
pub const SYM_IDLE: &str = "·";
/// The prompt glyph. One character, used for every interactive line — the
/// current the reference implementation grammar (`›`), not the older `⏺` bullet.
pub const SYM_PROMPT: &str = "›";
/// The indent that continues a line under a prompt.
pub const SYM_CONT: &str = "▌";

/// The probed background, resolved once per process.
static PROBED_BG: std::sync::OnceLock<Option<(u8, u8, u8)>> = std::sync::OnceLock::new();

/// How many colours the terminal can actually show.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    TrueColor,
    Ansi256,
    Ansi16,
}

/// A resolved styling decision.
pub struct Style {
    on: bool,
    level: Level,
    /// The real terminal background, when the probe got an answer.
    bg: Option<(u8, u8, u8)>,
    width: usize,
}

impl Style {
    /// Resolve from the environment, against stdout.
    pub fn detect() -> Self {
        Self::resolve(std::io::stdout().is_terminal())
    }

    pub(crate) fn resolve(tty: bool) -> Self {
        let env = |k: &str| std::env::var(k).ok();
        let no_color = env("NO_COLOR").is_some_and(|v| !v.is_empty());
        let clicolor_off = env("CLICOLOR").is_some_and(|v| v == "0");
        let dumb = env("TERM").is_some_and(|v| v == "dumb");
        // `--no-color` and `CLOSE_NO_COLOR=1` reach the same switch.
        let flag_off = DISABLED.load(Ordering::Relaxed)
            || env("CLOSE_NO_COLOR").is_some_and(|v| v == "1");
        let on = tty && !no_color && !clicolor_off && !dumb && !flag_off;

        // Ask the terminal what its background is. `COLORFGBG` is a fallback
        // for terminals that set it but ignore OSC 11; `CLOSE_THEME` overrides
        // both for anyone who wants to pin it.
        //
        // The answer is cached for the process: `Style::detect()` is called
        // more than once (`--help` is dressed before dispatch, then the
        // command asks again), and an uncached probe would (a) wait the full
        // deadline a second time on a terminal that never answers and (b)
        // hand the two call sites different palettes when the second reply
        // races the deadline. Caching makes the decision once, like the reference implementation.
        let probed = if on && env("CLOSE_THEME").is_none() {
            *PROBED_BG.get_or_init(|| {
                crate::term_probe::default_colors(crate::term_probe::TIMEOUT).and_then(|c| c.bg)
            })
        } else {
            None
        };
        let bg = match env("CLOSE_THEME").as_deref() {
            // A pinned theme still needs a background to measure contrast
            // against, so pin the canonical value for that side.
            Some("dark") => Some((0x1e, 0x1e, 0x1e)),
            Some("light") => Some((0xff, 0xff, 0xff)),
            _ => probed.or_else(|| {
                // `COLORFGBG` is `fg;bg`; a background index below 8 is dark.
                let idx = env("COLORFGBG")
                    .and_then(|v| v.rsplit(';').next().map(str::to_string))
                    .and_then(|v| v.parse::<u8>().ok());
                match idx {
                    Some(i) if i < 8 => Some((0x1e, 0x1e, 0x1e)),
                    Some(_) => Some((0xff, 0xff, 0xff)),
                    None => None,
                }
            }),
        };

        let level = if env("COLORTERM")
            .is_some_and(|v| v.contains("truecolor") || v.contains("24bit"))
        {
            Level::TrueColor
        } else if env("TERM").is_some_and(|v| v.contains("256")) {
            Level::Ansi256
        } else {
            Level::Ansi16
        };

        let width = env("COLUMNS")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|w| *w >= 40)
            .map(|w| w.min(100))
            .unwrap_or(if tty { 100 } else { 80 });

        Style { on, level, bg, width }
    }

    /// The background the palette is being resolved against, if known.
    pub fn background(&self) -> Option<(u8, u8, u8)> {
        self.bg
    }

    pub fn width(&self) -> usize {
        self.width
    }

    fn sgr(&self, c: Color) -> String {
        let Some(bg) = self.bg else {
            // No background: never invent one. Status colours come from the
            // terminal's own palette and `Ink` is the default foreground, so
            // every combination is legible in a theme we cannot see.
            return format!("\x1b[{}m", c.ansi16());
        };
        let light = is_light(bg);
        // Ink is the terminal foreground blended only enough to clear contrast;
        // the status colours keep their hue and are nudged until they pass.
        let preferred = if light { c.rgb_light() } else { c.rgb_dark() };
        let (r, g, b) = match c {
            Color::Ink => nearest_readable(preferred, bg, 7.0),
            Color::Dim => nearest_readable(preferred, bg, 4.5),
            _ => nearest_readable(preferred, bg, 4.5),
        };
        match self.level {
            Level::TrueColor => format!("\x1b[38;2;{r};{g};{b}m"),
            Level::Ansi256 => format!("\x1b[38;5;{}m", best_256((r, g, b))),
            Level::Ansi16 => format!("\x1b[{}m", c.ansi16()),
        }
    }

    /// Paint, if colour is on. The reset is always the full one, so nesting a
    /// coloured fragment inside a bold line cannot leak state.
    pub fn paint(&self, c: Color, text: &str) -> String {
        if !self.on || text.is_empty() {
            return text.to_string();
        }
        // `Ink` on an unprobed terminal *is* the default foreground, so emitting
        // `ESC[39m` around it would only add bytes. Every other token changes
        // something.
        if c == Color::Ink && self.bg.is_none() {
            return text.to_string();
        }
        format!("{}{text}\x1b[0m", self.sgr(c))
    }

    pub fn bold(&self, text: &str) -> String {
        if !self.on {
            return text.to_string();
        }
        format!("\x1b[1m{text}\x1b[0m")
    }

    /// Whether any colour may be emitted at all.
    pub fn enabled(&self) -> bool {
        self.on
    }

    /// The contrast-checked RGB for a token, when the palette has a background
    /// to measure against.
    ///
    /// `None` means "no opinion": the caller must fall back to the terminal's
    /// own default rather than invent a colour. This is the same rule `sgr`
    /// follows; the TUI needs it too, so both surfaces share one palette
    /// instead of drifting apart.
    pub fn rgb(&self, c: Color) -> Option<(u8, u8, u8)> {
        let bg = self.bg?;
        let light = is_light(bg);
        let preferred = if light { c.rgb_light() } else { c.rgb_dark() };
        // Body text is held to a higher bar than secondary text: a heading at
        // 4.6:1 reads as grey, which is what made the old palette look washed
        // out even where it passed.
        let want = if c == Color::Ink { 7.0 } else { 4.5 };
        Some(nearest_readable(preferred, bg, want))
    }

    /// True when 24-bit colour is safe to emit.
    pub fn is_truecolor(&self) -> bool {
        self.on && matches!(self.level, Level::TrueColor)
    }

    /// The 256-colour index for a token, when a background is known.
    pub fn index_256(&self, c: Color) -> Option<u8> {
        self.rgb(c).map(best_256)
    }

    /// The 16-colour code for a token — always safe, because the terminal
    /// guarantees a named colour against its own background.
    pub fn ansi16(&self, c: Color) -> u8 {
        c.ansi16()
    }

    pub fn dim(&self, text: &str) -> String {
        self.paint(Color::Dim, text)
    }

    /// Section header: the label, then the count **adjacent** and dim.
    ///
    /// It used to push the count to the right edge, which on a 100-column
    /// terminal left an 80-column hole between `tools` and `40 registered` —
    /// the single most "unfinished" line in the whole CLI. the reference implementation never
    /// right-aligns a count against the window; its headers are
    /// `  Subagents` with the count inline, and its footers are
    /// `  Enter select · Esc back`. Adjacency is what reads as a header
    /// rather than as a table whose middle columns failed to render.
    pub fn head(&self, left: &str, right: &str) -> String {
        let budget = self.width.saturating_sub(display_width(&self.paint(Color::Dim, right)));
        let l = fit(left, budget.saturating_sub(3));
        if right.is_empty() {
            format!("{}\n", self.bold(&self.paint(Color::Ink, &l)))
        } else {
            format!(
                "{} {}\n",
                self.bold(&self.paint(Color::Ink, &l)),
                self.dim(&format!("· {right}"))
            )
        }
    }

    /// A table. Widths come from the content — never a hardcoded `{:<32}`.
    /// The last column is the first one to give way when the line is too wide.
    pub fn table(&self, header: &[&str], rows: &[Vec<String>], right_align: &[usize]) -> String {
        let ncols = header.len();
        let mut widths: Vec<usize> = header.iter().map(|h| display_width(h)).collect();
        for row in rows {
            for (i, cell) in row.iter().take(ncols).enumerate() {
                widths[i] = widths[i].max(display_width(cell));
            }
        }
        // 2 spaces between columns.
        let gaps = 2 * ncols.saturating_sub(1);
        let mut total: usize = widths.iter().sum::<usize>() + gaps;
        // Shrink the tail columns first: the first column is the identifier and
        // stays readable.
        while total > self.width {
            let Some(last) = widths
                .iter()
                .enumerate()
                .filter(|(_, w)| **w > 1)
                .map(|(i, _)| i)
                .next_back()
            else {
                break;
            };
            widths[last] -= 1;
            total -= 1;
        }

        let mut out = String::new();
        let head_cells: Vec<String> = header.iter().map(|h| self.dim(h)).collect();
        out.push_str(&fit(&render_row(&head_cells, &widths, right_align), self.width));
        out.push('\n');
        for row in rows {
            // The last word: even if the per-column widths still add up to more
            // than the terminal (a 40-column window, a CJK-heavy row), the line
            // itself can never exceed it.
            out.push_str(&fit(&render_row(row, &widths, right_align), self.width));
            out.push('\n');
        }
        out
    }

    /// One key/value line. The key column is as wide as the longest key,
    /// capped at 14, so a long key cannot push every value off the screen.
    pub fn kv_block(&self, pairs: &[(&str, String)]) -> String {
        let kw = pairs
            .iter()
            .map(|(k, _)| display_width(k))
            .max()
            .unwrap_or(0)
            .min(14);
        let mut out = String::new();
        for (k, v) in pairs {
            let pad = " ".repeat(kw.saturating_sub(display_width(k)));
            let budget = self.width.saturating_sub(kw + 2);
            out.push_str(&format!("{}  {}\n", self.dim(&format!("{k}{pad}")), fit(v, budget)));
        }
        out
    }

    /// `✓ text` — the symbol is coloured, the text is not.
    pub fn status(&self, sym: &str, c: Color, text: &str) -> String {
        let budget = self.width.saturating_sub(2);
        format!("{} {}\n", self.paint(c, sym), fit(text, budget))
    }

    /// `  hint: …`, indented 2, dim. The one primitive that names a next step.
    ///
    /// Wrapped, not truncated: a hint is meant to be copied, and `close models
    /// add --name … --base-url …` does not fit in 40 columns. Cutting it with
    /// `…` would leave a command that cannot be run.
    pub fn note(&self, text: &str) -> String {
        let budget = self.width.saturating_sub(2).max(8);
        let mut out = String::new();
        for line in wrap(text, budget) {
            out.push_str(&format!("  {}\n", self.dim(&line)));
        }
        out
    }

    /// The prompt line that opens a block: `› name`.
    ///
    /// `›` is what current the reference implementation uses for the same job. The older `⏺` bullet
    /// that this replaced renders as a filled circle in most fonts, which
    /// competes with the text; `›` reads as a caret and sits on the baseline.
    pub fn bullet(&self, name: &str) -> String {
        format!("{} {}\n", self.paint(Color::Accent, SYM_PROMPT), self.bold(name))
    }

    /// `└ detail`, indented under a bullet. the reference TUI's `DETAILS_PREFIX` is the
    /// same two spaces plus `└`, and it is the one continuation glyph that is
    /// present in every monospace font we can rely on.
    pub fn elbow(&self, text: &str) -> String {
        format!("  {} {}\n", self.paint(Color::Dim, "└"), self.dim(text))
    }
}

fn render_row(cells: &[String], widths: &[usize], right_align: &[usize]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (i, w) in widths.iter().enumerate() {
        let cell = cells.get(i).map(String::as_str).unwrap_or("");
        let cell = fit(cell, *w);
        let cw = display_width(&cell);
        let pad = w.saturating_sub(cw);
        if right_align.contains(&i) {
            parts.push(format!("{}{}", " ".repeat(pad), cell));
        } else {
            parts.push(format!("{}{}", cell, " ".repeat(pad)));
        }
    }
    let mut s = parts.join("  ");
    while s.ends_with(' ') {
        s.pop();
    }
    s
}

    /// Truncate to `w` display columns, marking the cut with `…`.
    pub fn fit(s: &str, w: usize) -> String {
        if display_width(s) <= w {
            return s.to_string();
        }
        if w == 0 {
            return String::new();
        }
        let had_ansi = s.contains('\x1b');
        let mut out = String::new();
        let mut used = 0;
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            // Escape sequences are copied through untouched and cost no columns.
            if c == '\x1b' {
                out.push(c);
                if chars.peek() == Some(&'[') {
                    out.push(chars.next().unwrap());
                    for c2 in chars.by_ref() {
                        out.push(c2);
                        if ('\x40'..='\x7e').contains(&c2) {
                            break;
                        }
                    }
                }
                continue;
            }
            let cw = char_width(c);
            if used + cw > w.saturating_sub(1) {
                break;
            }
            out.push(c);
            used += cw;
        }
        if had_ansi {
            out.push_str("\x1b[0m");
        }
        out.push('…');
        out
    }

/// Greedy word wrap to `width` display columns. Words longer than the width
/// are left whole: breaking a flag or a URL in half is worse than overflowing.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let add = display_width(word) + usize::from(!cur.is_empty());
        if !cur.is_empty() && display_width(&cur) + add > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Greedy wrap to `width` display columns, **character**-wise.
///
/// `wrap` above splits on whitespace, which is wrong for the transcript: a
/// Chinese sentence has no spaces, so it would come back as one 400-column line
/// and the TUI would cut it at the pane edge with no indent. This breaks
/// anywhere, still preferring the last space so Latin text keeps its words
/// together, and it measures with `display_width` so CJK takes two columns.
pub fn wrap_cols(text: &str, width: usize) -> Vec<String> {
    let budget = width.max(4);
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        if raw.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut rest = raw;
        loop {
            let mut w = 0usize;
            let mut cut = rest.len();
            let mut last_space: Option<usize> = None;
            for (i, ch) in rest.char_indices() {
                let cw = display_width(&ch.to_string());
                if w + cw > budget {
                    cut = i;
                    break;
                }
                w += cw;
                if ch == ' ' {
                    last_space = Some(i);
                }
            }
            // A single glyph wider than the budget would otherwise loop forever.
            if cut == 0 {
                cut = rest.chars().next().map_or(0, |c| c.len_utf8());
            }
            // Break at the last space rather than mid-word, when there is one.
            if cut < rest.len() {
                if let Some(sp) = last_space {
                    if sp > 0 && sp <= cut {
                        cut = sp;
                    }
                }
            }
            out.push(rest[..cut].trim_end().to_string());
            let tail = &rest[cut..];
            let tail = tail.strip_prefix(' ').unwrap_or(tail);
            if tail.is_empty() || cut >= rest.len() {
                break;
            }
            rest = tail;
        }
    }
    out
}

/// Display columns of a string. ANSI escapes are invisible, and CJK characters
/// take two columns.
pub fn display_width(s: &str) -> usize {
    let mut w = 0;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip CSI … final byte.
            if chars.peek() == Some(&'[') {
                chars.next();
                for c2 in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c2) {
                        break;
                    }
                }
            }
            continue;
        }
        w += char_width(c);
    }
    w
}

/// The slice of `s` that occupies display columns `[from, from + width)`.
///
/// Built for the composer, which has to show the tail of a line wider than the
/// box: without a window the caret sat pinned on the last column and everything
/// typed past the edge was invisible. A wide glyph straddling either edge is
/// dropped rather than half-drawn — a half glyph is exactly what makes a line
/// look like it was copied from the row above it.
pub fn cols_window(s: &str, from: usize, width: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    let mut used = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c2 in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c2) {
                        break;
                    }
                }
            }
            continue;
        }
        let w = char_width(c);
        if col < from {
            col += w;
            continue;
        }
        if used + w > width {
            break;
        }
        out.push(c);
        used += w;
        col += w;
    }
    out
}

/// Columns one glyph occupies in a terminal cell grid (the unit Windows
/// consoles, macOS Terminal and Linux ttys all report through crossterm).
///
/// v4.3.1: emoji take two columns; combining marks, variation selectors and
/// zero-width joiners take none; control bytes take none and a tab counts as
/// four columns (renderers expand it with `expand_tabs` first).
fn char_width(c: char) -> usize {
    let cp = c as u32;
    if c == '\t' {
        return 4;
    }
    if cp < 0x20 || (0x7F..=0x9F).contains(&cp) {
        return 0;
    }
    // Combining marks / variation selectors / joiners / skin-tone modifiers.
    let zero = matches!(cp,
        0x0300..=0x036F
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200B..=0x200F
        | 0x202A..=0x202E
        | 0x2060..=0x2064
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0xFEFF
        | 0x1F3FB..=0x1F3FF
        | 0xE0100..=0xE01EF);
    if zero {
        return 0;
    }
    // Ranges terminals draw in two columns: CJK, Hangul, Kana, fullwidth forms,
    // and the emoji / pictograph blocks.
    let wide = matches!(cp,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F000..=0x1FAFF);
    if wide {
        2
    } else {
        1
    }
}

/// Expand tabs to spaces on a four-column grid, resetting at newlines.
pub fn expand_tabs(s: &str, tab: usize) -> String {
    if !s.contains('\t') {
        return s.to_string();
    }
    let tab = tab.max(1);
    let mut out = String::with_capacity(s.len());
    let mut col = 0usize;
    for ch in s.chars() {
        if ch == '\n' {
            out.push(ch);
            col = 0;
        } else if ch == '\t' {
            let n = tab - (col % tab);
            for _ in 0..n {
                out.push(' ');
            }
            col += n;
        } else {
            out.push(ch);
            col += char_width(ch);
        }
    }
    out
}

/// Clip a plain (ANSI-free) string to `width` display columns, appending `…`
/// only when something was cut. Tabs are expanded; CJK and emoji count two;
/// zero-width marks count none. Used by tool rows and payload lines so the
/// ellipsis moves with the terminal width on every platform.
pub fn clip_ellipsis(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let s = expand_tabs(s, 4);
    if display_width(&s) <= width {
        return s;
    }
    if width == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = char_width(ch);
        if used + cw > width - 1 {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Relative luminance, per WCAG 2.1.
fn luminance(rgb: (u8, u8, u8)) -> f64 {
    fn channel(c: u8) -> f64 {
        let c = f64::from(c) / 255.0;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb.0) + 0.7152 * channel(rgb.1) + 0.0722 * channel(rgb.2)
}

/// WCAG contrast ratio between two colours, 1.0 (identical) … 21.0.
pub fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Is this background light? 0.5 luminance is the usual dividing line, but a
/// mid-grey terminal background is genuinely ambiguous; treat anything under
/// 0.4 as dark, which is what the eye does.
pub fn is_light(rgb: (u8, u8, u8)) -> bool {
    luminance(rgb) >= 0.4
}

/// Move `preferred` toward the opposite end of the grey axis until it clears
/// `want` against `bg`, stopping at the extreme. Returns the first candidate
/// that passes, or the extreme if none does.
///
/// This is the guard that makes a hand-picked hex safe: the palette keeps its
/// hue, and only loses saturation/brightness when the terminal makes it
/// unreadable.
fn nearest_readable(preferred: (u8, u8, u8), bg: (u8, u8, u8), want: f64) -> (u8, u8, u8) {
    if contrast(preferred, bg) >= want {
        return preferred;
    }
    // Search toward both poles, shallowest step first. Searching only toward
    // "away from the background's brightness" fails on a mid-grey background:
    // there, white tops out at 3.95 and only black clears 4.5. Trying both
    // directions and taking the smallest step that passes keeps the palette's
    // hue whenever either direction can, and still lands somewhere readable
    // when neither can.
    let poles = [(0u8, 0u8, 0u8), (255u8, 255u8, 255u8)];
    let mut best = preferred;
    let mut best_contrast = contrast(preferred, bg);
    for step in 1..=10 {
        let keep = 1.0 - f64::from(step) / 10.0;
        for target in poles {
            let mixed = (
                (f64::from(preferred.0) * keep + f64::from(target.0) * (1.0 - keep)).round() as u8,
                (f64::from(preferred.1) * keep + f64::from(target.1) * (1.0 - keep)).round() as u8,
                (f64::from(preferred.2) * keep + f64::from(target.2) * (1.0 - keep)).round() as u8,
            );
            let got = contrast(mixed, bg);
            if got >= want {
                return mixed;
            }
            if got > best_contrast {
                best = mixed;
                best_contrast = got;
            }
        }
    }
    best
}

/// Nearest xterm-256 entry, by squared RGB distance over the 6×6×6 cube plus
/// the grey ramp. Good enough for text: the alternative is a 240-entry table.
fn best_256(rgb: (u8, u8, u8)) -> u8 {
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let mut best = (u8::MAX, u32::MAX);
    for (ri, r) in CUBE.iter().enumerate() {
        for (gi, g) in CUBE.iter().enumerate() {
            for (bi, b) in CUBE.iter().enumerate() {
                let d = sq(rgb.0, *r) + sq(rgb.1, *g) + sq(rgb.2, *b);
                if d < best.1 {
                    best = (16 + (36 * ri + 6 * gi + bi) as u8, d);
                }
            }
        }
    }
    // The 24-step grey ramp often beats the cube for near-greys, and most
    // secondary text is a near-grey.
    for i in 0..24u8 {
        let v = 8 + i * 10;
        let d = sq(rgb.0, v) + sq(rgb.1, v) + sq(rgb.2, v);
        if d < best.1 {
            best = (232 + i, d);
        }
    }
    best.0
}

fn sq(a: u8, b: u8) -> u32 {
    let d = i32::from(a) - i32::from(b);
    (d * d) as u32
}

/// Group digits with thin commas: `520126937` → `520,126,937`. Terminal tables
/// are read by eye, and a 9-digit run is unreadable.
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The full-line wordmark used by `--help` and by a bare `close` with stdin
/// redirected. Two lines, no box: a box is the thing this style forbids, and a
/// wordmark is not a table.
/// One brand line, the reference TUI's grammar: `>_ Close Agent (v1.1.10)`.
///
/// The `>_` is the accent, the name is bold, the version is dim. No second
/// line, no rule: a tagline under a wordmark is the thing that made this look
/// like a 1990s installer.
pub fn wordmark(s: &Style, version: &str) -> String {
    format!(
        "{} {}{}\n",
        s.paint(Color::Accent, ">_"),
        s.bold("Close Agent"),
        s.dim(&format!(" (v{version})"))
    )
}

/// Dress the root help: a wordmark above `Usage:`, worked examples below the
/// flags. Everything is attached to the clap command at runtime, so a
/// non-TTY keeps the plain help that tools parse.
pub fn decorate_help(cmd: &mut clap::Command, s: &Style) {
    // No trailing newline: clap inserts the blank line before `Usage:` itself,
    // and a second one here reads as a hole.
    let banner = wordmark(s, env!("CARGO_PKG_VERSION")).trim_end().to_string();
    // No leading blank line: clap already separates `after_help` from the
    // options list, and adding one more leaves a two-line hole.
    //
    // v4.0.2: doctor + completions took the help from 64 to 66 lines. The
    // 62-line budget is kept without dropping the worked examples: at 80+
    // columns the three examples share one line; narrower windows get one
    // short command per line so nothing overflows 40/60 columns.
    let mut after = String::new();
    let examples = [
        "close models list",
        "close ask \"why is the build red\"",
        "close tools",
    ];
    if s.width() >= 80 {
        after.push_str(&format!(
            "{}  {}\n",
            s.dim("examples"),
            examples.join("  ·  ")
        ));
    } else {
        after.push_str(&format!("{}\n", s.dim("examples")));
        for cmdline in examples {
            after.push_str(&format!("  {cmdline}\n"));
        }
    }
    *cmd = cmd
        .clone()
        // The wordmark already carries the tagline; clap's `about` would repeat it.
        .about(None::<&str>)
        // Without this clap measures nothing on a pipe and wraps at 100, which
        // is how `--help` ended up 92 columns wide in an 80-column window.
        .term_width(s.width())
        // v4.2.0: keep the root help inside the 62-line budget after three
        // visible command groups were added. The default template pads the
        // banner and the about line with two empty lines; this template keeps
        // the wordmark, Usage, Commands, Options and examples and drops only
        // that padding.
        .help_template("{before-help}{usage-heading} {usage}\n\n{all-args}")
        // v4.2.0: examples sit under the wordmark so the root help stays inside
        // the 62-line budget after three visible command groups were added.
        .before_help(if after.is_empty() {
            banner
        } else {
            format!("{banner}\n{after}")
        });

}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> Style {
        Style { on: false, level: Level::TrueColor, bg: Some((0xff, 0xff, 0xff)), width: 80 }
    }

    fn on(bg: Option<(u8, u8, u8)>, level: Level) -> Style {
        Style { on: true, level, bg, width: 80 }
    }

    /// Every `38;2;r;g;b` a style emits, in order.
    fn emitted(s: &Style) -> Vec<(u8, u8, u8)> {
        let mut out = Vec::new();
        for c in [Color::Ink, Color::Dim, Color::Ok, Color::Warn, Color::Err, Color::Accent] {
            let sgr = s.sgr(c);
            if let Some(rest) = sgr.strip_prefix("\x1b[38;2;") {
                let nums: Vec<u8> = rest
                    .trim_end_matches('m')
                    .split(';')
                    .filter_map(|n| n.parse().ok())
                    .collect();
                out.push((nums[0], nums[1], nums[2]));
            }
        }
        out
    }

    /// The load-bearing guarantee of v1.1.10: on a background we could measure,
    /// no token is allowed to be unreadable. Before this, a dark terminal
    /// without `COLORFGBG` got `#1d1d1f` body text — 1.01:1.
    #[test]
    fn every_token_clears_wcag_on_the_backgrounds_people_actually_use() {
        let backgrounds = [
            ("Terminal.app dark", (0x1e, 0x1e, 0x1e)),
            ("pure black", (0, 0, 0)),
            ("Solarized dark", (0x00, 0x2b, 0x36)),
            ("white", (0xff, 0xff, 0xff)),
            ("Solarized light", (0xfd, 0xf6, 0xe3)),
            // The nasty one: a mid grey where neither a dark nor a light
            // palette is obviously right.
            ("mid grey", (0x80, 0x80, 0x80)),
            ("dark grey", (0x3a, 0x3a, 0x3a)),
        ];
        for (name, bg) in backgrounds {
            let s = on(Some(bg), Level::TrueColor);
            for c in [Color::Ink, Color::Dim, Color::Ok, Color::Warn, Color::Err, Color::Accent] {
                let sgr = s.sgr(c);
                let rest = sgr.strip_prefix("\x1b[38;2;").expect("truecolor emits rgb");
                let nums: Vec<u8> = rest
                    .trim_end_matches('m')
                    .split(';')
                    .filter_map(|n| n.parse().ok())
                    .collect();
                let rgb = (nums[0], nums[1], nums[2]);
                let got = contrast(rgb, bg);
                assert!(
                    got >= 4.5,
                    "{name} {rgb:?} on {bg:?} is {got:.2} — below the 4.5 floor"
                );
            }
        }
    }

    /// Without a probe answer we must not invent a colour: the terminal's own
    /// palette is legible by construction, a guessed hex is not.
    #[test]
    fn an_unknown_background_falls_back_to_terminal_colours() {
        let s = on(None, Level::TrueColor);
        for c in [Color::Ink, Color::Dim, Color::Ok, Color::Warn, Color::Err, Color::Accent] {
            let sgr = s.sgr(c);
            assert!(
                !sgr.contains("38;2;"),
                "no RGB may be emitted without a measured background: {sgr:?}"
            );
        }
        // Ink is the default foreground, and painting it would be a no-op.
        assert_eq!(s.paint(Color::Ink, "x"), "x");
    }

    /// A 256-colour terminal keeps the measured palette, quantised — it must
    /// not fall all the way back to eight ANSI colours, which was the old
    /// TrueColor-or-nothing cliff.
    #[test]
    fn a_256_colour_terminal_keeps_the_palette() {
        let s = on(Some((0x1e, 0x1e, 0x1e)), Level::Ansi256);
        for c in [Color::Ink, Color::Dim, Color::Accent] {
            let sgr = s.sgr(c);
            assert!(
                sgr.starts_with("\x1b[38;5;"),
                "expected an indexed colour, got {sgr:?}"
            );
        }
    }

    /// The 256-colour mapping must pick something close: the returned index,
    /// rendered back as RGB, should be near the requested colour.
    #[test]
    fn the_256_colour_mapping_is_close() {
        for want in [(0xe8u8, 0xe8u8, 0xedu8), (0x8eu8, 0x8eu8, 0x93u8), (0xa5u8, 0xa0u8, 0xffu8)] {
            let idx = best_256(want);
            let back = xterm_rgb(idx);
            let d = f64::from(sq(want.0, back.0) + sq(want.1, back.1) + sq(want.2, back.2)).sqrt();
            assert!(d < 40.0, "index {idx} for {want:?} landed {d:.0} away at {back:?}");
        }
    }

    /// The inverse of `best_256`, for the test above only.
    fn xterm_rgb(idx: u8) -> (u8, u8, u8) {
        const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
        if idx >= 232 {
            let v = 8 + (idx - 232) * 10;
            return (v, v, v);
        }
        let i = idx - 16;
        (CUBE[(i / 36) as usize], CUBE[((i % 36) / 6) as usize], CUBE[(i % 6) as usize])
    }

    #[test]
    fn plain_style_never_emits_escape_sequences() {
        let s = plain();
        let out = format!(
            "{}{}{}{}",
            s.head("models list", "6 profiles"),
            s.table(&["NAME", "WIRE"], &[vec!["a".into(), "openai".into()]], &[]),
            s.status(SYM_OK, Color::Ok, "ok"),
            s.note("hint: close models list"),
        );
        assert!(!out.contains('\x1b'), "plain style leaked ANSI: {out:?}");
    }

    #[test]
    fn header_keeps_the_count_next_to_the_label() {
        // A count pushed to the window edge leaves a hole the width of the
        // terminal; the header must stay left.
        let s = plain();
        let body = s.head("models list", "6 profiles");
        let line = body.lines().next().unwrap();
        assert_eq!(line, "models list · 6 profiles");
        assert!(
            display_width(line) < 40,
            "the header must not stretch to the window: {line:?}"
        );
    }

    #[test]
    fn table_widths_come_from_content_and_never_overflow_the_terminal() {
        let s = plain();
        let rows = vec![vec![
            "a-very-long-model-profile-name".to_string(),
            "openai".to_string(),
            "https://a-very-long-host.example.com/v1".to_string(),
        ]];
        let out = s.table(&["NAME", "WIRE", "BASE URL"], &rows, &[]);
        for line in out.lines() {
            assert!(
                display_width(line) <= 80,
                "line wider than the terminal: {line:?} = {}",
                display_width(line)
            );
        }
    }

    #[test]
    fn truncation_marks_the_cut_and_respects_double_width_characters() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abc", 4), "abc");
        // 6 CJK chars = 12 columns; at 5 columns we can fit 2 (4 cols) + …
        assert_eq!(fit("\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}", 5), "\u{6a21}\u{578b}\u{2026}");
        assert_eq!(display_width("\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}"), 12);
    }

    #[test]
    fn ansi_does_not_count_towards_the_width() {
        let painted = "\x1b[32m✓\x1b[0m";
        assert_eq!(display_width(painted), 1);
    }

    #[test]
    fn right_alignment_pads_on_the_left() {
        let s = plain();
        let out = s.table(
            &["NAME", "TOKENS"],
            &[vec!["abc".into(), "7".into()], vec!["d".into(), "12345".into()]],
            &[1],
        );
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[1].ends_with("     7"), "{:?}", lines[1]);
        assert!(lines[2].ends_with(" 12345"), "{:?}", lines[2]);
    }
}

#[cfg(test)]
mod v431_width_tests {
    use super::*;

    #[test]
    fn wide_emoji_zero_width_and_tabs_are_measured_in_cells() {
        assert_eq!(display_width("\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}"), 12);
        assert_eq!(display_width("😀"), 2, "emoji takes two terminal cells");
        assert_eq!(display_width("a😀b"), 4);
        // Combining acute accent adds no column.
        assert_eq!(display_width("e\u{0301}"), 1);
        // ZWJ / ZWSP are zero width.
        assert_eq!(display_width("a\u{200D}b"), 2);
        assert_eq!(display_width("a\u{200B}b"), 2);
        // A tab counts as four columns and expands on a four-column grid.
        assert_eq!(display_width("a\tb"), 6);
        assert_eq!(expand_tabs("a\tb", 4), "a   b");
        assert_eq!(expand_tabs("ab\tc", 4), "ab  c");
    }

    #[test]
    fn clip_ellipsis_cuts_by_display_columns_not_chars() {
        assert_eq!(clip_ellipsis("abcdefghij", 6), "abcde…");
        assert_eq!(clip_ellipsis("abc", 6), "abc");
        assert_eq!(clip_ellipsis("abcdef", 0), "");
        assert_eq!(clip_ellipsis("abcdef", 1), "…");
        // 7 CJK chars = 14 columns; at 7 columns 3 chars (6 cols) + … = 7.
        let cut = clip_ellipsis("\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}\u{6a21}", 7);
        assert_eq!(cut, "\u{6a21}\u{578b}\u{540d}\u{2026}");
        assert_eq!(display_width(&cut), 7);
        // Emoji: 2 columns each; at 5 columns two emoji (4 cols) + ….
        let emoji = clip_ellipsis("😀😀😀😀", 5);
        assert_eq!(emoji, "😀😀…");
        assert_eq!(display_width(&emoji), 5);
        // Tabs are expanded before clipping so no raw tab reaches the cell grid.
        let tabbed = clip_ellipsis("a\tb", 4);
        assert!(!tabbed.contains('\t'));
        assert!(display_width(&tabbed) <= 4);
    }
}

