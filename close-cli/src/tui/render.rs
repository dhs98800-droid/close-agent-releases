//! reference-style transcript.
//!
//! The rules are taken from `the reference implementation`'s `the reference TUI`, not invented:
//!
//! - **No boxes.** A frame of `┌─┐` borders costs twelve columns and reads as a
//!   TUI from 1995. the reference implementation has none on the transcript; the only rules it draws
//!   are `─` lines inside a centred overlay.
//! - **One gutter, two columns** (`ui_consts::LIVE_PREFIX_COLS = 2`):
//!   `▌ ` marks what the user said, `• ` what the agent said or did,
//!   `  └ ` the detail under a tool call.
//! - **Type, not colour, carries the hierarchy**: the bullet is dim, the tool
//!   verb is bold, the payload is dim. Colour is used only for accent, success
//!   and failure.
//! - **The footer names its own keys**, `· `-separated, exactly like the reference TUI's
//!   `  Tab to queue message · Esc to interrupt`.
//!
//! Colour comes from `style::Style`, i.e. from the *probed* terminal background,
//! so the TUI and the one-shot commands cannot drift into different palettes.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color as RColor, Modifier, Style as RStyle};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;

use crate::style::{self, Color, Style};
use crate::tui::app::{App, MessageRole, Mode, ModelInfo, TimelineItem, ToolLogEntry};
// v3.0 R6-C: the row text lives in the library, so the cross-front-end test can
// call the very function this renderer draws.
pub use close_cli::tool_row::{
    classify_tool, receipt_for, row_icon, tool_row_text, turn_receipt_text, ToolKind,
};
use close_cli::tool_row::{
    receipt_for_lang, tool_row_text_lang, tool_row_text_lang_width, turn_receipt_text_lang,
};

/// the reference TUI's braille dot-spinner (`chatwidget/status_surfaces.rs`).
/// Four quarter-circles, in the order that reads as one disc turning. Braille
/// was the reference TUI's choice; a quarter-circle says "work in progress" without looking
/// like a progress bar flicker, and it is the one glyph set this product owns.
const SPINNER: [&str; 4] = ["◔", "◑", "◕", "◐"];

/// Left gutter width, i.e. `▌ ` and `• `.
const GUTTER: usize = 2;

/// Render the whole app.
pub fn render_app(f: &mut Frame, app: &mut App) {
    let footer = footer_height(app);
    // v5.3.0: the header decides its own height. The wordmark sits above the
    // brand line, never instead of it: the one-line `>_ Close Agent (v…)` is
    // still the thing you grep for, and a tall frame also gets the rule that
    // separates the chrome from the work.
    let header = crate::tui::header::height(f.area());
    // The checklist sits above the composer, which is where the app floats its
    // todo panel: progress must be readable *while* the model works, not only
    // after the turn scrolls past.
    //
    // v5.3.0: two shapes, like the older terminal. Folded, the panel is a
    // four-row window that follows the step the model is working on; expanded,
    // it lists every step. No separate summary strip duplicates the count.
    let checklist = todo_height(app);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header),
            Constraint::Min(3),
            Constraint::Length(checklist),
            Constraint::Length(footer),
        ])
        .split(f.area());

    render_brand(f, chunks[0], app);
    render_transcript(f, chunks[1], app);
    if checklist > 0 {
        render_todos(f, chunks[2], app);
    }
    render_footer(f, chunks[3], app);

    match app.mode {
        Mode::Help => render_help(f, app),
        Mode::Sessions => render_picker(f, app),
        Mode::Settings => render_settings(f, app),
        Mode::Automation => render_automation(f, app),
        Mode::Panels => render_panels(f, app),
        Mode::Ask => render_ask(f, app),
        Mode::Approval => render_approval(f, app),
        _ => {}
    }
}

/// Rows the checklist needs: one header plus the visible steps. Folded shows
/// up to four steps (the window follows the live step); expanded shows the
/// whole list. Zero when there is no list, so an ordinary conversation keeps
/// every row it had.
pub fn todo_height(app: &App) -> u16 {
    if app.todos.is_empty() {
        return 0;
    }
    let rows = if app.plan_expanded {
        app.todos.len()
    } else {
        app.todos.len().min(TODO_ROWS_COLLAPSED)
    };
    (1 + rows) as u16
}

/// Steps visible at once while the list is folded. Four is a recent window,
/// not a wall; the tail is reached by following progress or scrolling.
const TODO_ROWS_COLLAPSED: usize = 4;

/// Folded steps visible at once — also what `scroll_todos` clamps against.
pub fn todo_rows_visible() -> usize {
    TODO_ROWS_COLLAPSED
}

/// The `todo_write` checklist, in the reference TUI's task-list shape:
///
/// ```text
/// • Task list · 2/5 complete · 1-4/5 · Enter/e to expand
///   └ □ the step being worked on
///     □ a step still waiting
///     ✔ a finished step
/// ```
///
/// The list keeps the model's order. Folded, the panel is a four-row window
/// whose offset follows the live step (the app recomputes `todo_scroll` on
/// every update); expanded, it lists every step and the header offers the
/// collapse key instead.
fn render_todos(f: &mut Frame, area: Rect, app: &App) {
    let ui = &app.ui;
    let done = app
        .todos
        .iter()
        .filter(|t| t.status == "completed")
        .count();
    let total = app.todos.len();
    let rows = if app.plan_expanded {
        total
    } else {
        total.min(TODO_ROWS_COLLAPSED)
    };
    let max_first = total.saturating_sub(rows);
    let first = app.todo_scroll.min(max_first);
    let last = (first + rows).min(total);

    let mut head = vec![
        Span::styled("• ", dim(ui)),
        Span::styled("Task list", bold_ink(ui)),
        Span::styled(format!(" · {done}/{total} complete"), dim(ui)),
    ];
    if rows < total {
        head.push(Span::styled(
            format!(" · {}-{last}/{total}", first + 1),
            dim(ui),
        ));
    }
    // v5.3.0: the meter answers "how far along is this" without counting
    // ticks. The header's words are unchanged — only the meter is new.
    if let Some(meter) = crate::tui::todo_card::meter_span(ui, done, total, area.width as usize) {
        head.push(meter);
    }
    // Folded or expanded is part of the header: the list keeps the model's
    // order, and the hint at the end of the row names the key that flips it.
    head.push(Span::styled(
        close_cli::i18n::t(
            app.lang,
            if app.plan_expanded {
                "tui.plan.collapse"
            } else {
                "tui.plan.expand"
            },
        ),
        dim(ui),
    ));
    let mut lines = vec![Line::from(head)];

    for (i, item) in app.todos[first..last].iter().enumerate() {
        let (marker, marker_style) =
            crate::tui::todo_card::step_marker(ui, item.status.as_str());
        let text_style = crate::tui::todo_card::step_text(ui, item.status.as_str());
        let prefix = if i == 0 && first == 0 { "  └ " } else { "    " };
        let room = (area.width as usize).saturating_sub(6);
        lines.push(Line::from(vec![
            Span::styled(prefix, dim(ui)),
            Span::styled(format!("{marker} "), marker_style),
            Span::styled(style::fit(&item.content, room), text_style),
        ]));
    }
    f.render_widget(Paragraph::new(lines), area);
}

// ------------------------------------------------------- plan · receipts · diff

/// Compatibility alias for older callers: the plan panel and the task list are
/// one surface now, so its height is `todo_height`.
pub fn plan_height(app: &App) -> u16 {
    todo_height(app)
}

/// How one transcript row is drawn after the / filter.
#[derive(PartialEq, Eq)]
enum Row {
    /// Drawn as a message, a block head or a single tool/reasoning row.
    Shown,
    /// Removed by the / filter.
    Hidden,
}

/// Apply the / filter to every timeline item in one pass. Fold decisions now
/// live on the turn's ActivityBlock (see `render_transcript`).
fn row_plan(app: &App, timeline: &[TimelineItem<'_>]) -> Vec<Row> {
    let query = app.filter.to_lowercase();
    timeline
        .iter()
        .map(|item| {
            if matches_query(item, &query) {
                Row::Shown
            } else {
                Row::Hidden
            }
        })
        .collect()
}

/// Case-insensitive match over a message body, a tool's name/arguments, a
/// reasoning block or a narration note.
fn matches_query(item: &TimelineItem<'_>, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    match item {
        TimelineItem::Msg(m) => m.content.to_lowercase().contains(query),
        TimelineItem::Tool(t) => {
            t.tool.to_lowercase().contains(query) || t.args.to_lowercase().contains(query)
        }
        TimelineItem::Reasoning(r) => r.text.to_lowercase().contains(query),
        TimelineItem::Narration(n) => n.to_lowercase().contains(query),
    }
}

// ToolKind / classify_tool / receipt_for / turn_receipt_text moved to
// `close_cli::tool_row` (v3.0 R6-C): the library exposes them so a test can
// render the same fixture the GUI does. They are re-exported above.

/// Hard cap on a diff body. A 4000-line patch would push the conversation off
/// the screen; the tail is counted instead.
pub const DIFF_MAX_LINES: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Added,
    Removed,
    Context,
}

/// Which palette token a line takes. +++ / --- are hunk headers, not added or
/// removed text, so they stay context (dim) rather than claiming a colour.
pub fn diff_kind(line: &str) -> DiffKind {
    if line.starts_with("+++") || line.starts_with("---") {
        return DiffKind::Context;
    }
    if line.starts_with('+') {
        DiffKind::Added
    } else if line.starts_with('-') {
        DiffKind::Removed
    } else {
        DiffKind::Context
    }
}

/// Split a tool payload into coloured, wrapped rows.
///
/// The kind is decided on the *source* line before wrapping, so a continuation
/// row keeps its line's colour instead of being re-classified from a wrapped
/// fragment.
pub fn diff_rows(text: &str, width: usize) -> Vec<(DiffKind, String)> {
    diff_rows_lang(close_cli::i18n::Lang::En, text, width)
}

/// Language-accepting diff rows; the terminal is English-only, so every
/// locale resolves to the English remainder note.
pub fn diff_rows_lang(lang: close_cli::i18n::Lang, text: &str, width: usize) -> Vec<(DiffKind, String)> {
    let src: Vec<&str> = text.lines().collect();
    let mut out: Vec<(DiffKind, String)> = Vec::new();
    for (i, raw) in src.iter().enumerate() {
        let kind = diff_kind(raw);
        for seg in style::wrap_cols(raw, width) {
            // The last row is reserved for the remainder note, so the body can
            // never exceed the cap.
            if out.len() + 1 >= DIFF_MAX_LINES {
                out.push((DiffKind::Context, close_cli::i18n::tf(lang, "tui.diff.more", &[("n", &(src.len() - i).to_string())])));
                return out;
            }
            out.push((kind, seg));
        }
    }
    out
}

/// The model/profile part of the status bar: provider + endpoint, context
/// window usage and percentage, reasoning depth, wire API, sampling and media
/// capabilities. Rendered only after the worker reported a snapshot, so a bare
/// App in older tests keeps the compact bar.
fn model_info_segment(info: &ModelInfo) -> String {
    format!(
        "{} @ {} · ctx {}/{} ({}%) · reasoning {}:{} · wire {} · temp {} · max {} · media {}",
        if info.provider.is_empty() { "-" } else { info.provider.as_str() },
        if info.endpoint.is_empty() { "-" } else { info.endpoint.as_str() },
        style::thousands(info.context_used),
        style::thousands(info.context_window as u64),
        info.percent(),
        if info.reasoning { "on" } else { "off" },
        info.effort.as_deref().unwrap_or("none"),
        if info.wire_api.is_empty() { "-" } else { info.wire_api.as_str() },
        info.temperature.map(|t| format!("{t:.2}")).unwrap_or_else(|| "-".into()),
        info.max_tokens.map(|n| style::thousands(n as u64)).unwrap_or_else(|| "-".into()),
        if info.media.is_empty() { "none" } else { info.media.as_str() },
    )
}

/// The provider/profile segment for the status bar, when the worker has
/// reported a snapshot (a provider or a context window), else empty. Shared by
/// the plain text and the styled footer so the two show the same fields.
fn model_info_tail(app: &App) -> String {
    match app.model_info.as_ref() {
        Some(info) if !info.provider.is_empty() || info.context_window > 0 => {
            model_info_segment(info)
        }
        _ => String::new(),
    }
}

/// The worktree segment for the status bar: the name of the worktree THIS
/// conversation's tools resolve their paths against, or empty when the
/// session is in its own checkout. The name is the worktree's directory name
/// (the same word /worktree enter <name> took).
fn worktree_tail(app: &App) -> String {
    let session = app.session_id.as_deref().unwrap_or("");
    match close_core::session_worktree::current(session) {
        Some(wt) => match wt.path.file_name() {
            Some(name) => format!("wt:{}", name.to_string_lossy()),
            None => String::new(),
        },
        None => String::new(),
    }
}

/// The numbers on the status bar, without the model name.
pub fn status_meta_tail(app: &App) -> String {
    // v5.3.0: one builder for the status line's words. The styled bar and the
    // plain text the tests read are produced from the same numbers in the
    // same order, so the two can never drift apart.
    let receipt = turn_receipt_text_lang(app.lang, app.turn_ms);
    let mut extra = model_info_tail(app);
    // v5.3.1: when the conversation is inside a user-visible git worktree the
    // status bar says so, because every path the session touches now lives in
    // a different directory than the terminal's cwd suggests.
    let worktree = worktree_tail(app);
    if !worktree.is_empty() {
        if extra.is_empty() {
            extra = worktree;
        } else {
            extra.push_str(" \u{00b7} ");
            extra.push_str(&worktree);
        }
    }
    crate::tui::status_bar::tail_text(
        crate::tui::status_bar::mode_word_for_state(
            app.plan_mode,
            app.cruise_on(),
            app.cruise_paused,
        ),
        app.tool_count,
        app.token_count,
        app.running_tools(),
        &extra,
        &receipt,
    )
}

/// The status bar as text, model first. A function so a test can assert the
/// values without a terminal.
#[cfg(test)]
pub fn status_meta(app: &App) -> String {
    format!("{}{}", app.model_name, status_meta_tail(app))
}


#[cfg(test)]
mod v2_tests {
    use super::*;
    use crate::tui::app::TodoItem;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app() -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        App::new(tx, ev, crate::style::Style::detect())
    }

    fn frame_of(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_app(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| {
                let mut line = String::new();
                let mut skip = false;
                for x in 0..w {
                    if skip {
                        skip = false;
                        continue;
                    }
                    let sym = buf[(x, y)].symbol();
                    line.push_str(sym);
                    if crate::style::display_width(sym) >= 2 {
                        skip = true;
                    }
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    fn todos() -> Vec<TodoItem> {
        vec![
            TodoItem { content: "done thing".into(), status: "completed".into() },
            TodoItem { content: "live thing".into(), status: "in_progress".into() },
            TodoItem { content: "waiting thing".into(), status: "pending".into() },
        ]
    }

    /// The reported shape: one sentence for the whole run, one count per class.
    #[test]
    fn the_receipt_counts_each_kind_and_the_total_time() {
        let calls = [
            ("run_shell", 3000u64),
            ("cargo_exec", 2000),
            ("read_file", 4000),
            ("glob_files", 1000),
            ("read_file", 2000),
        ];
        // glob_files is a search, exactly as the GUI's summaryCat classifies it,
        // so the same five calls produce the same sentence on both screens.
        // R24-D: the files a run looked at come BEFORE the commands it ran,
        // and the class reads "viewed" (view).
        assert_eq!(receipt_for(&calls), "viewed 2 files, ran 2 commands, 1 searches");
    }

    /// A zero-count class is a template, not a report.
    #[test]
    fn a_receipt_omits_categories_it_did_not_use() {
        assert_eq!(
            receipt_for(&[("web_search", 500), ("some_future_tool", 500)]),
            "1 searches, 1 other"
        );
        assert_eq!(receipt_for(&[("read_file", 400)]), "viewed 1 files");
        assert_eq!(receipt_for(&[]), "", "nothing happened, nothing to say");
    }

    /// The turn's own receipt is the bar's, in English.
    #[test]
    fn the_turn_receipt_speaks_minutes_and_seconds() {
        assert_eq!(turn_receipt_text(0), "");
        assert_eq!(turn_receipt_text(1_200), "1s total");
        assert_eq!(turn_receipt_text(475_000), "7m 55s total");
    }

    /// v5.3.0 (restored older two-shape task list): folded, the task list is a
    /// four-row window that keeps its steps on screen; expanded, it lists every
    /// step and offers the collapse key. There is no separate summary strip.
    #[test]
    fn the_plan_strip_is_one_line_until_expanded() {
        let mut a = app();
        a.todos = todos();
        assert_eq!(plan_height(&a), 1 + 3, "one header row plus the three steps");
        let f = frame_of(&mut a, 80, 24);
        let all = f.join("\n");
        assert!(all.contains("Task list · 1/3 complete"), "{all}");
        assert!(all.contains("Enter/e to expand"), "{all}");
        assert!(all.contains("live thing"), "a folded list still shows its steps: {all}");
        assert!(all.contains("done thing"), "a folded list still shows its steps: {all}");
        assert!(!all.contains("Plan 1/3"), "no separate summary strip: {all}");

        a.plan_expanded = true;
        assert_eq!(plan_height(&a), 1 + 3, "expanded is the header plus every step");
        let f = frame_of(&mut a, 80, 24);
        let all = f.join("\n");
        assert!(all.contains("Task list · 1/3 complete"), "{all}");
        assert!(all.contains("Enter/e to collapse"), "{all}");
        assert!(all.contains("live thing"), "the steps expand: {all}");
    }

    /// v5.3.0 (restored): a long list folded is a four-row window that shows
    /// the first four steps and counts the range; expanded, the panel lists all
    /// fifteen steps rather than hiding the tail.
    #[test]
    fn a_long_plan_caps_the_strip_body_at_eight_rows() {
        let mut a = app();
        a.todos = (1..=15)
            .map(|i| TodoItem {
                content: format!("step {i}"),
                status: if i == 1 { "in_progress".into() } else { "pending".into() },
            })
            .collect();
        assert_eq!(plan_height(&a), 1 + todo_rows_visible() as u16);
        let folded = frame_of(&mut a, 80, 30).join("\n");
        assert!(folded.contains("Task list · 0/15 complete"), "{folded}");
        assert!(folded.contains("1-4/15"), "folded header shows the window: {folded}");
        assert!(folded.contains("step 4"), "{folded}");
        assert!(!folded.contains("step 5"), "step 5 is below the fold: {folded}");

        a.plan_expanded = true;
        assert_eq!(plan_height(&a), 1 + 15, "expanded shows every step");
        let f = frame_of(&mut a, 80, 40);
        assert!(f.iter().any(|l| l.contains("Task list · 0/15 complete")), "{f:?}");
        assert!(!f.iter().any(|l| l.contains("1-4/15")), "no window count when all steps show: {f:?}");
        assert!(f.iter().any(|l| l.trim().ends_with("step 1")), "{f:?}");
        assert!(f.iter().any(|l| l.trim().ends_with("step 15")), "expanded lists the tail: {f:?}");
        assert!(f.iter().any(|l| l.contains("Enter/e to collapse")), "{f:?}");
    }

    /// v5.3.0 (restored): Space (fold all) folds the task list back to its
    /// four-row window; Enter/e opens the full list again, and it stays open
    /// until folded.
    #[test]
    fn the_plan_folds_with_everything_and_stays_open_after_expanding() {
        let mut a = app();
        a.todos = (1..=10)
            .map(|i| TodoItem {
                content: format!("step {i}"),
                status: if i == 1 { "in_progress".into() } else { "pending".into() },
            })
            .collect();
        let folded = frame_of(&mut a, 80, 24).join("\n");
        assert!(folded.contains("1-4/10"), "{folded}");
        assert!(folded.contains("step 1"), "{folded}");
        assert!(!folded.contains("step 10"), "folded hides the tail: {folded}");

        a.toggle_plan();
        assert!(a.plan_expanded);
        let open = frame_of(&mut a, 80, 24).join("\n");
        assert!(open.contains("step 10"), "the full list is open: {open}");
        let again = frame_of(&mut a, 80, 24).join("\n");
        assert!(again.contains("step 10"), "expanded list stays visible: {again}");

        a.toggle_receipts();
        assert!(a.plan_expanded, "expanding receipts leaves the task list open");
        a.toggle_receipts();
        assert!(!a.plan_expanded, "folding everything folds the task list too");
        let folded_again = frame_of(&mut a, 80, 24).join("\n");
        assert!(!folded_again.contains("step 10"), "{folded_again}");
        assert!(folded_again.contains("1-4/10"), "{folded_again}");
    }

    /// No plan, no strip, and no receipt for a transcript that has nothing.
    #[test]
    fn an_empty_transcript_has_no_plan_strip_and_no_receipt() {
        let mut a = app();
        assert_eq!(plan_height(&a), 0);
        let f = frame_of(&mut a, 80, 20);
        let all = f.join("\n");
        assert!(!all.contains("Plan"), "{all}");
        assert!(!all.contains("Ran "), "{all}");
        assert!(!all.contains(" total"), "{all}");
    }

    /// `+`/`-` are the diff; `+++`/`---` are hunk headers and stay context.
    #[test]
    fn plus_and_minus_lines_are_a_diff_and_headers_are_not() {
        assert_eq!(diff_kind("+ added"), DiffKind::Added);
        assert_eq!(diff_kind("- removed"), DiffKind::Removed);
        assert_eq!(diff_kind("+++ b/src/lib.rs"), DiffKind::Context);
        assert_eq!(diff_kind("--- a/src/lib.rs"), DiffKind::Context);
        assert_eq!(diff_kind(" unchanged"), DiffKind::Context);
        assert_eq!(diff_kind(""), DiffKind::Context);
    }

    /// One patch must not swallow the frame: the cap holds and the tail is
    /// reported instead of silently missing.
    #[test]
    fn the_diff_body_stops_at_sixty_rows() {
        let text = (0..200)
            .map(|i| format!("+ line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let rows = diff_rows(&text, 60);
        assert!(rows.len() <= DIFF_MAX_LINES, "{} rows", rows.len());
        let last = rows.last().unwrap();
        assert_eq!(last.0, DiffKind::Context);
        assert!(last.1.contains("more lines"), "the tail must be counted: {:?}", last.1);
        assert!(rows[..rows.len() - 1].iter().all(|(k, _)| *k == DiffKind::Added));
    }

    /// Wide lines are wrapped, and the colour stays with the source line: a
    /// continuation row must not be re-classified from its first glyph.
    #[test]
    fn a_wrapped_diff_line_keeps_its_colour() {
        let long = format!("+{}", "x".repeat(40));
        let rows = diff_rows(&long, 10);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|(k, _)| *k == DiffKind::Added));
    }

    /// The three numbers the status bar exists to show.
    #[test]
    fn the_status_bar_reports_model_tokens_and_running_tools() {
        let mut a = app();
        a.model_name = "deepseek-chat".into();
        a.tool_count = 40;
        a.token_count = 1234;
        assert_eq!(
            status_meta(&a),
            "deepseek-chat · build · 40 tools · 1,234 tok · 0 running"
        );
        a.plan_mode = true;
        assert_eq!(
            status_meta(&a),
            "deepseek-chat · plan · 40 tools · 1,234 tok · 0 running"
        );
    }

    /// v5.3.0 (merge guard): the status bar ON SCREEN, not only the string
    /// helper, carries every model/profile field — provider, endpoint,
    /// context window usage, reasoning, wire API, sampling and media — and
    /// drops the previous model's values after a switch. A frame-level test so
    /// the styled footer cannot silently lose the model segment again.
    #[test]
    fn the_rendered_status_bar_shows_every_model_info_field() {
        let mut a = app();
        a.model_name = "beta-model".into();
        a.tool_count = 40;
        a.token_count = 1234;
        a.model_info = Some(ModelInfo {
            model: "beta-model".into(),
            provider: "beta".into(),
            endpoint: "https://beta.example.test/v1".into(),
            context_window: 222_222,
            context_used: 111_111,
            reasoning: false,
            effort: Some("max".into()),
            wire_api: "anthropic".into(),
            max_tokens: Some(8192),
            temperature: Some(0.2),
            media: "audio".into(),
        });
        let f = frame_of(&mut a, 240, 30);
        let all = f.join("\n");
        let bar = status_meta(&a);
        for needle in [
            "beta-model",
            "beta @ https://beta.example.test/v1",
            "ctx 111,111/222,222 (50%)",
            "reasoning off:max",
            "wire anthropic",
            "temp 0.20",
            "max 8,192",
            "media audio",
        ] {
            assert!(bar.contains(needle), "status_meta missing {needle:?}: {bar}");
            assert!(
                all.contains(needle),
                "the rendered frame missing {needle:?}:\n{all}"
            );
        }
        assert!(
            all.contains(&bar),
            "the rendered status line must carry the whole contract text\nbar: {bar}\nframe:\n{all}"
        );

        // Switching to another model replaces the whole segment: no field of
        // the previous model survives on the screen.
        a.model_name = "alpha-model".into();
        a.model_info = Some(ModelInfo {
            model: "alpha-model".into(),
            provider: "alpha".into(),
            endpoint: "https://alpha.example.test/v1".into(),
            context_window: 111_111,
            context_used: 0,
            reasoning: true,
            effort: Some("low".into()),
            wire_api: "openai".into(),
            max_tokens: Some(4096),
            temperature: Some(0.7),
            media: "vision".into(),
        });
        let f = frame_of(&mut a, 240, 30);
        let all = f.join("\n");
        for needle in [
            "alpha-model",
            "alpha @ https://alpha.example.test/v1",
            "ctx 0/111,111 (0%)",
            "reasoning on:low",
            "wire openai",
            "temp 0.70",
            "max 4,096",
            "media vision",
        ] {
            assert!(
                all.contains(needle),
                "the rendered frame missing {needle:?}:\n{all}"
            );
        }
        for stale in [
            "beta-model",
            "beta @ ",
            "222,222",
            "reasoning off:max",
            "wire anthropic",
            "max 8,192",
            "media audio",
        ] {
            assert!(
                !all.contains(stale),
                "the frame kept old model value {stale:?}:\n{all}"
            );
        }
    }

    /// A run of calls folds to one line; a single call is already one line.
    #[test]
    fn three_tool_calls_fold_into_one_receipt() {
        let mut a = app();
        a.push_tool_for_test("run_shell", r#"{"cmd":"cargo test"}"#, true, 3000);
        a.push_tool_for_test("read_file", r#"{"path":"notes.txt"}"#, true, 2000);
        a.push_tool_for_test("read_file", r#"{"path":"other.txt"}"#, true, 1000);
        let f = frame_of(&mut a, 160, 24);
        let receipt = f
            .iter()
            .find(|l| l.contains("Ran 1 command"))
            .unwrap_or_else(|| panic!("no receipt: {f:?}"));
        assert!(receipt.contains("Read 2 files"), "{receipt}");
        assert!(receipt.contains("e expand"), "{receipt}");
        // R6: the run header carries no duration; the bar does.
        assert!(!receipt.contains(" total"), "{receipt}");
        assert!(
            !f.iter().any(|l| l.contains("Read file notes.txt")),
            "the calls are folded, not listed: {f:?}"
        );

        a.receipt_expanded = true;
        let f = frame_of(&mut a, 160, 24);
        assert!(f.iter().any(|l| l.contains("Read file notes.txt")), "{f:?}");
        assert!(f.iter().any(|l| l.contains("Read file other.txt")), "{f:?}");
    }

    /// v5.2.1: the model's plan is folded into the activity summary as a
    /// count and expands into its own Plan section. The raw JSON payload never
    /// sits in the transcript, folded or expanded.
    #[test]
    fn a_todo_plan_folds_into_the_summary_and_expands_into_its_own_section() {
        let mut a = app();
        // Two calls put the turn into folded block mode (the default fold).
        a.push_tool_for_test("read_file", r#"{"path":"notes.txt"}"#, true, 5);
        a.push_tool_for_test(
            "todo_write",
            r#"{"items":[{"content":"first step","status":"in_progress"},{"content":"second step","status":"pending"}]}"#,
            true,
            10,
        );
        let f = frame_of(&mut a, 120, 24);
        let all = f.join("\n");
        assert!(all.contains("Planned 2 steps"), "folded summary counts the plan: {all}");
        assert!(!all.contains("first step"), "folded plan hides its steps: {all}");
        assert!(!all.contains("\"items\""), "raw plan JSON is never dumped: {all}");

        a.receipt_expanded = true;
        let f = frame_of(&mut a, 120, 24);
        let all = f.join("\n");
        assert!(all.contains("Plan · 2"), "expanded block groups the plan: {all}");
        assert!(
            all.contains("first step") && all.contains("second step"),
            "expanded plan lists every step: {all}"
        );
        assert!(!all.contains("\"items\""), "expanded plan is steps, not JSON: {all}");
    }

    /// One call must not grow a fold: it already reads as one line.
    #[test]
    fn a_single_tool_call_keeps_its_own_line() {
        let mut a = app();
        a.push_tool_for_test("read_file", r#"{"path":"notes.txt"}"#, true, 12);
        let f = frame_of(&mut a, 80, 20);
        assert!(f.iter().any(|l| l == "↳ Read file notes.txt"), "{f:?}");
        assert!(!f.join("\n").contains("Ran"), "{f:?}");
    }

    /// 80 columns with every element on screen at once: the frame must not
    /// panic, and no row may run past the edge.
    #[test]
    fn an_eighty_column_terminal_renders_every_element() {
        let mut a = app();
        a.todos = todos();
        a.plan_expanded = true;
        a.filter = "x".into();
        a.mode = Mode::Filter;
        a.push_tool_for_test("run_shell", r#"{"cmd":"ls"}"#, true, 1000);
        a.push_tool_for_test("read_file", r#"{"path":"a.txt"}"#, false, 2000);
        let f = frame_of(&mut a, 80, 24);
        for (y, row) in f.iter().enumerate() {
            assert!(
                crate::style::display_width(row) <= 80,
                "row {y} is wider than 80: {row:?}"
            );
        }
    }

    /// The same frame on a wide terminal: the receipt stays a single row.
    #[test]
    fn a_wide_terminal_keeps_the_receipt_on_one_line() {
        let mut a = app();
        a.push_msg_for_test(MessageRole::User, "go");
        for name in ["a.txt", "b.txt", "c.txt"] {
            a.push_tool_for_test("read_file", &format!(r#"{{"path":"{name}"}}"#), true, 500);
        }
        let f = frame_of(&mut a, 200, 24);
        let hits: Vec<&String> = f.iter().filter(|l| l.contains("Read 3 files")).collect();
        assert_eq!(hits.len(), 1, "one row, one receipt: {f:?}");
    }

    /// Chinese takes two columns; the task list must still fit an 80-column
    /// frame, measured the way the terminal measures it.
    #[test]
    fn a_chinese_plan_stays_inside_the_frame_width() {
        let mut a = app();
        a.todos = vec![
            TodoItem { content: "\u{8bfb}\u{53d6}\u{4e00}\u{4e0b}\u{8bbe}\u{8ba1}\u{6587}\u{6863}\u{5e76}\u{6574}\u{7406}\u{8981}\u{70b9}".into(), status: "in_progress".into() },
            TodoItem { content: "\u{6539}\u{5199}\u{6e32}\u{67d3}\u{5c42}\u{7684}\u{8ba1}\u{5212}\u{6761}".into(), status: "pending".into() },
        ];
        a.plan_expanded = true;
        let f = frame_of(&mut a, 80, 24);
        assert!(f.iter().any(|l| l.contains("Task list · 0/2 complete")), "{f:?}");
        for (y, row) in f.iter().enumerate() {
            assert!(
                crate::style::display_width(row) <= 80,
                "row {y} overflows: {row:?} = {}",
                crate::style::display_width(row)
            );
        }
    }

    /// Colour degradation: `--no-color`, `NO_COLOR`, `CLICOLOR=0` and
    /// `TERM=dumb` all reach the same predicate (see style.rs), and the TUI
    /// paints through `Style`, so a disabled palette emits nothing at all.
    #[test]
    fn no_colour_degrades_every_token_to_reset() {
        assert!(crate::style::disabled_by_env(&[
            "close".to_string(),
            "--no-color".to_string(),
        ]));
        // Resolve the non-tty branch explicitly: `cargo test -- --nocapture`
        // on a terminal used to flip Style::detect() to colour-on and fail here.
        let ui = crate::style::Style::resolve(false);
        assert!(!ui.enabled());
        for (i, token) in [
            crate::style::Color::Ok,
            crate::style::Color::Err,
            crate::style::Color::Accent,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(fg(&ui, token), RColor::Reset, "token {i} must degrade");
            assert_eq!(ui.paint(token, "+x"), "+x", "no escape may leak");
        }
    }

    /// A patch field is real, escaped JSON: it must reach the screen as lines,
    /// otherwise the +/- colouring would never fire for an actual edit.
    #[test]
    fn a_patch_payload_renders_real_diff_lines() {
        let args = r#"{"path":"a.rs","diff":"@@ -1,2 +1,2 @@\n-fn old() {}\n+fn new() {}\n let keep = 1;"}"#;
        let body = diff_body(args).expect("the patch is found");
        assert!(body.contains('\n'), "escapes are decoded: {body:?}");
        assert_eq!(diff_body(r#"{"path":"a.rs","limit":40}"#), None);

        let mut a = app();
        a.push_tool_for_test("apply_patch", args, true, 7);
        let f = frame_of(&mut a, 80, 20);
        let all = f.join("\n");
        assert!(all.contains("-fn old() {}"), "{all}");
        assert!(all.contains("+fn new() {}"), "{all}");
    }

    /// A diff payload is drawn with the palette's success/failure tokens, not
    /// a new colour: the `+` row is green and the `-` row is red.
    #[test]
    fn a_diff_payload_uses_the_existing_success_and_failure_tokens() {
        // Deterministic: the disabled palette does not depend on whether the
        // test runner's stdout happens to be a terminal.
        let ui = crate::style::Style::resolve(false);
        assert_eq!(fg(&ui, crate::style::Color::Ok), RColor::Reset);
        assert_eq!(fg(&ui, crate::style::Color::Err), RColor::Reset);
        let rows = diff_rows("+new\n-old\n ctx", 40);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, DiffKind::Added);
        assert_eq!(rows[1].0, DiffKind::Removed);
        assert_eq!(rows[2].0, DiffKind::Context);
    }
}

/// The pending ask_user question.
///
/// Same shape as the reference TUI's overlay: an indexed header, the question, then either
/// numbered options with a `›` cursor or a single free-text line.
fn render_ask(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    let Some(card) = app.ask.as_ref() else { return };
    let area = ask_area(f.area(), app);
    f.render_widget(Clear, area);

    let width = area.width as usize;
    let mut lines = vec![Line::from(vec![
        Span::styled(close_cli::i18n::t(app.lang, "tui.ask.header"), bold_ink(ui)),
        Span::styled(close_cli::i18n::t(app.lang, "tui.ask.unanswered"), dim(ui)),
    ])];
    for l in style::wrap_cols(&card.question, width.saturating_sub(2)) {
        lines.push(Line::from(Span::styled(format!(" {l}"), ink(ui))));
    }
    lines.push(Line::from(""));

    if card.options.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(" › ", accent(ui)),
            Span::styled(close_cli::i18n::t(app.lang, "tui.ask.type"), dim(ui)),
        ]));
    } else {
        for (i, opt) in card.options.iter().enumerate() {
            let selected = i == card.sel;
            let marker = if selected { "› " } else { "  " };
            let body = style::fit(&format!("{}. {}", i + 1, opt), width.saturating_sub(4));
            lines.push(Line::from(vec![
                Span::styled(format!(" {marker}"), if selected { accent(ui) } else { dim(ui) }),
                Span::styled(body, if selected { ink(ui) } else { dim(ui) }),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        // Free text is read with the terminal cooked (read_cooked_line), so Esc
        // is not a key there — Ctrl-C is the interrupt that path honours.
        close_cli::i18n::t(
            app.lang,
            if card.options.is_empty() { "tui.ask.hint.free" } else { "tui.ask.hint.options" },
        ),
        dim(ui),
    )));
    f.render_widget(Paragraph::new(lines), area);
}

/// Where the caret belongs while a free-text answer is being typed.
pub fn ask_cursor(app: &App, screen: Rect) -> (u16, u16) {
    let Some(card) = app.ask.as_ref() else {
        return composer_cursor(app, screen);
    };
    let area = ask_area(screen, app);
    let q = style::wrap_cols(&card.question, (area.width as usize).saturating_sub(2)).len();
    // header + wrapped question + one blank line, then the `› ` prefix.
    let y = area.y + 1 + q as u16 + 1;
    (area.x + 3, y)
}

/// Height grows with the wrapped question and the option count, so a long
/// question is never cut and a five-option list is never squeezed.
fn ask_area(screen: Rect, app: &App) -> Rect {
    let Some(card) = app.ask.as_ref() else { return centered(screen, 70, 40) };
    let w = ((screen.width as usize * 70) / 100).max(20);
    let q = style::wrap_cols(&card.question, w.saturating_sub(2)).len();
    let body = if card.options.is_empty() { 1 } else { card.options.len() };
    let h = (1 + q + 1 + body + 2) as u16;
    let h = h.min(screen.height.saturating_sub(1)).max(5);
    let x = screen.x + (screen.width.saturating_sub(w as u16)) / 2;
    let y = screen.y + (screen.height.saturating_sub(h)) / 3;
    Rect::new(x, y, w as u16, h)
}

/// A high-risk call waiting for a decision.
///
/// The tool is already blocked inside `approval::request`; this card is the
/// only thing that can release it, and `Esc` denies rather than closing the
/// card (a dismissed card would sit out the 10-minute timeout while the model
/// looks like it is still working).
fn render_approval(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    let Some(view) = app.approval.as_ref() else { return };
    let area = centered(f.area(), 76, 44);
    f.render_widget(Clear, area);

    let width = area.width as usize;
    let rule = "─".repeat(width);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(close_cli::i18n::t(app.lang, "tui.approval.title"), bold_ink(ui)),
            match &view.risk_class {
                Some(r) => Span::styled(format!("  ·  {r}"), err(ui)),
                None => Span::styled("", dim(ui)),
            },
        ]),
        Line::from(Span::styled(rule.clone(), dim(ui))),
    ];
    lines.push(Line::from(vec![
        Span::styled(close_cli::i18n::t(app.lang, "tui.approval.tool"), dim(ui)),
        Span::styled(view.tool.clone(), ink(ui)),
    ]));
    for l in style::wrap_cols(&view.args_summary, width.saturating_sub(9)) {
        lines.push(Line::from(vec![
            Span::styled("        ", dim(ui)),
            Span::styled(l, dim(ui)),
        ]));
    }
    // v5.3.1 (T07): the one-sentence risk explanation, so the decision is an
    // informed one. The sentence explains what the call can cost; it never
    // answers for the user.
    if let Some(risk) = view.risk_class.as_deref() {
        let explanation = close_core::safety::risk_explanation(risk);
        for l in style::wrap_cols(explanation, width.saturating_sub(9)) {
            lines.push(Line::from(vec![
                Span::styled("        ", dim(ui)),
                Span::styled(l, err(ui)),
            ]));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(rule, dim(ui))));
    lines.push(Line::from(Span::styled(
        close_cli::i18n::t(app.lang, "tui.approval.hint"),
        dim(ui),
    )));
    f.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------- theme

/// The palette as ratatui colours, resolved from the probed background.
///
/// Three cases, and they must not be conflated:
/// - no colour at all (`--no-color`, pipe) → everything is `Reset`;
/// - colour but no known background → the terminal's own 16 named colours, which
///   are legible against whatever background the user actually has;
/// - known background → RGB held to the same contrast floor as `style.rs`.
fn fg(ui: &Style, c: Color) -> RColor {
    if !ui.enabled() {
        return RColor::Reset;
    }
    if let Some(rgb) = ui.rgb(c) {
        if ui.is_truecolor() {
            return RColor::Rgb(rgb.0, rgb.1, rgb.2);
        }
        if let Some(i) = ui.index_256(c) {
            return RColor::Indexed(i);
        }
    }
    match ui.ansi16(c) {
        39 => RColor::Reset,
        31 => RColor::Red,
        32 => RColor::Green,
        33 => RColor::Yellow,
        94 => RColor::LightBlue,
        _ => RColor::Gray,
    }
}

fn ink(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Ink))
}
fn dim(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Dim)).add_modifier(Modifier::DIM)
}
fn accent(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Accent))
}
fn ok(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Ok))
}
fn err(ui: &Style) -> RStyle {
    RStyle::default().fg(fg(ui, Color::Err))
}
fn bold_ink(ui: &Style) -> RStyle {
    ink(ui).add_modifier(Modifier::BOLD)
}

// ---------------------------------------------------------------- brand

// v5.3.0: the wordmark, the brand line and the header's height now live in
// `tui::header`. They were here before, split across the renderer and the
// layout code, and the two could disagree about how many rows the header
// took.

/// The header: wordmark, brand line, the open conversation and the rule.
///
/// v5.3.0: the drawing lives in `tui::header`, which also decides how many
/// rows the header takes. Keeping the decision and the drawing together is
/// what stops the layout from allocating four rows and the header from
/// drawing three.
fn render_brand(f: &mut Frame, area: Rect, app: &App) {
    let ui = &app.ui;
    let lines = crate::tui::header::render(f.area(), area, ui, &app.session_title);
    f.render_widget(Paragraph::new(lines), area);
}

// ------------------------------------------------------------ transcript

/// Index of the activity block an item belongs to (the last block whose
/// started_seq is <= the item's seq).
fn block_of_seq(blocks: &[crate::tui::activity::ActivityBlock], seq: u64) -> Option<usize> {
    let mut found = None;
    for (i, b) in blocks.iter().enumerate() {
        if b.started_seq <= seq {
            found = Some(i);
        } else {
            break;
        }
    }
    found
}

fn block_is_open(app: &App, b: &crate::tui::activity::ActivityBlock) -> bool {
    app.receipt_expanded || !b.fold.folded
}

/// One Thinking block: label + the dim ∴ body.
fn push_reasoning(
    lines: &mut Vec<Line<'static>>,
    r: &crate::tui::app::ReasoningLogEntry,
    ui: &Style,
    w: usize,
) {
    if r.text.trim().is_empty() {
        return;
    }
    if !lines.is_empty() {
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(Span::styled("Thinking", dim(ui))));
    push_block(lines, &r.text, "∴ ", "  ", w, dim(ui), dim(ui));
}

/// One tool row plus its wrapped payload, shared by the normal transcript and
/// the expanded activity sections.
fn push_tool(
    lines: &mut Vec<Line<'static>>,
    app: &App,
    t: &ToolLogEntry,
    ui: &Style,
    w: usize,
) {
    let icon = row_icon(&t.tool);
    let budget = w.saturating_sub(style::display_width(icon) + 1);
    // T08: tool arguments and results can echo a credential (a curl header,
    // an env dump); the row draws the masked copy unless revealed.
    let args_shown = app.shown(&t.args);
    let result_shown = t.result.as_deref().map(|r| app.shown(r));
    let text = tool_row_text_lang_width(
        app.lang.tool_table(),
        &t.tool,
        &args_shown,
        t.ok,
        result_shown.as_deref(),
        budget,
    );
    let text = fit_row(&text, budget);
    let (verb, rest) = match text.split_once(' ') {
        Some((v, r)) => (v.to_string(), r.to_string()),
        None => (text.clone(), String::new()),
    };
    let mut head = vec![
        Span::styled(format!("{icon} "), dim(ui)),
        // v5.3.0: the verb is the bold half and the payload the quiet one.
        // `docs/CLI-STYLE.md` has always said so; the renderer did the
        // opposite, so every tool row read as one flat grey line.
        Span::styled(verb, bold_ink(ui)),
    ];
    if !rest.is_empty() {
        head.push(Span::styled(
            format!(" {rest}"),
            if t.ok { dim(ui) } else { err(ui) },
        ));
    }
    lines.push(Line::from(head));
    // v5.2.1: a plan is rendered by the folded summary or the Plan section;
    // dumping the raw JSON args here kept the plan spread out in the flow.
    let body = if t.tool.eq_ignore_ascii_case("todo_write") {
        String::new()
    } else {
        diff_body(&args_shown)
            .unwrap_or_else(|| tool_payload_width(&args_shown, w.saturating_sub(4).max(8)))
    };
    if !body.trim().is_empty() {
        for (i, (kind, seg)) in diff_rows_lang(app.lang, &body, w.saturating_sub(4).max(8))
            .into_iter()
            .enumerate()
        {
            let lead = if i == 0 { "  └ " } else { "    " };
            let body_style = match kind {
                DiffKind::Added => ok(ui),
                DiffKind::Removed => err(ui),
                DiffKind::Context => dim(ui),
            };
            lines.push(Line::from(vec![
                Span::styled(lead, dim(ui)),
                Span::styled(seg, body_style),
            ]));
        }
    }
}

/// One item inside a contiguous activity segment.
#[derive(Clone, Copy)]
enum SegItem<'a> {
    Tool(&'a ToolLogEntry),
    Think(&'a crate::tui::app::ReasoningLogEntry),
}

/// A contiguous run of tool/reasoning rows in one turn's activity block.
/// v5.1.0: segments are what keep prose, thinking and tool blocks in true
/// arrival order — each run is drawn where it happened instead of every tool
/// of the turn being hoisted to the first tool's position (which pushed text
/// written between two tool calls below the whole tool list).
struct Seg {
    bi: usize,
    items: Vec<usize>,
    shown_start: Option<usize>,
}

/// Display-only block for one segment: its own counts, the turn's fold choice,
/// and (on the turn's last segment only) the turn status and live activity.
fn segment_display_block(
    turn: &crate::tui::activity::ActivityBlock,
    timeline: &[TimelineItem<'_>],
    seg: &Seg,
    status_for_seg: bool,
    live_for_seg: Option<&crate::tui::activity::LiveActivity>,
) -> crate::tui::activity::ActivityBlock {
    let mut b = crate::tui::activity::ActivityBlock::new(&turn.session_id, turn.started_seq);
    b.key = turn.key.clone();
    b.fold = turn.fold;
    b.status = if status_for_seg {
        turn.status
    } else {
        crate::tui::activity::TurnStatus::Completed
    };
    for &idx in &seg.items {
        match &timeline[idx] {
            TimelineItem::Tool(t) => b.tool_finished(&t.tool, &t.args, t.ok, t.result.as_deref()),
            TimelineItem::Reasoning(r) => {
                if !r.text.trim().is_empty() {
                    b.record_think_seg();
                }
            }
            _ => {}
        }
    }
    b.live = live_for_seg.cloned();
    b
}

/// Expanded body of one segment, in true arrival order. Consecutive items of
/// the same class share a heading (Edits · N / Reads · N / Commands · N /
/// Thinking · N); a class change starts a new heading, so thinking never jumps
/// over a tool call that preceded it.
fn emit_tool_batch(
    lines: &mut Vec<Line<'static>>,
    app: &App,
    batch: &[&ToolLogEntry],
    ui: &Style,
    w: usize,
) {
    // v5.2.1: the model's plan is its own section (Plan · N plus the steps),
    // not raw tool args in the conversation flow. The last todo_write in this
    // run is the current plan; earlier updates are superseded by it.
    let (plans, others): (Vec<&ToolLogEntry>, Vec<&ToolLogEntry>) = batch
        .iter()
        .copied()
        .partition(|t| {
            t.tool.eq_ignore_ascii_case("todo_write")
                && crate::tui::activity::plan_items(&t.args).is_some()
        });
    if let Some(last) = plans.last() {
        if let Some(items) = crate::tui::activity::plan_items(&last.args) {
            lines.push(Line::from(Span::styled(
                format!(
                    "  └ {} · {}",
                    crate::tui::activity::act_text("act.section.plan", &[]),
                    items.len()
                ),
                dim(ui),
            )));
            let room = w.saturating_sub(6).max(8);
            for (status, content) in items {
                let (marker, mstyle) = match status.as_str() {
                    "completed" => ("✔ ", dim(ui)),
                    "in_progress" => ("□ ", accent(ui)),
                    "cancelled" => ("✗ ", dim(ui)),
                    _ => ("□ ", dim(ui)),
                };
                lines.push(Line::from(vec![
                    Span::styled("    ", dim(ui)),
                    Span::styled(marker, mstyle),
                    Span::styled(style::fit(&content, room), mstyle),
                ]));
            }
        }
    }
    let batch: &[&ToolLogEntry] = &others;
    // One contiguous run of tool calls (no thinking/text between them) keeps
    // the compact fixed class order of the folded summary; only thinking
    // entries split batches, so thinking and tools stay in true arrival order.
    let mut stats = crate::tui::activity::ActivityBlock::new("", 0);
    for t in batch {
        stats.tool_finished(&t.tool, &t.args, t.ok, t.result.as_deref());
    }
    for cls in crate::tui::activity::Class::ORDER {
        let cat: Vec<&ToolLogEntry> = batch
            .iter()
            .copied()
            .filter(|t| crate::tui::activity::classify(&t.tool) == cls)
            .collect();
        if cat.is_empty() {
            continue;
        }
        let n = match cls {
            crate::tui::activity::Class::Edit => stats.stats.files_edited.len().max(cat.len()),
            crate::tui::activity::Class::Read => stats.stats.files_read.len().max(cat.len()),
            _ => cat.len(),
        };
        lines.push(Line::from(Span::styled(
            format!(
                "  └ {} · {}",
                crate::tui::activity::act_text(cls.section_key(), &[]),
                n
            ),
            dim(ui),
        )));
        match cls {
            crate::tui::activity::Class::Edit => {
                for (path, st) in &stats.stats.files_edited {
                    lines.push(Line::from(Span::styled(
                        format!("    {}", crate::tui::activity::file_edit_line(path, st)),
                        ink(ui),
                    )));
                }
            }
            crate::tui::activity::Class::Read => {
                for path in &stats.stats.files_read {
                    lines.push(Line::from(Span::styled(
                        format!("    {}", path.trim()),
                        ink(ui),
                    )));
                }
            }
            _ => {}
        }
        for t in cat {
            if !lines.is_empty() {
                lines.push(Line::raw(""));
            }
            push_tool(lines, app, t, ui, w);
        }
    }
}

fn push_segment_sections(
    lines: &mut Vec<Line<'static>>,
    app: &App,
    turn: &crate::tui::activity::ActivityBlock,
    timeline: &[TimelineItem<'_>],
    seg: &Seg,
    is_last_seg: bool,
    ui: &Style,
    w: usize,
) {
    let items: Vec<SegItem<'_>> = seg
        .items
        .iter()
        .filter_map(|&idx| match &timeline[idx] {
            TimelineItem::Tool(t) => Some(SegItem::Tool(t)),
            TimelineItem::Reasoning(r) if !r.text.trim().is_empty() => Some(SegItem::Think(r)),
            _ => None,
        })
        .collect();
    let mut k = 0usize;
    while k < items.len() {
        if matches!(items[k], SegItem::Think(_)) {
            let start = k;
            while k < items.len() && matches!(items[k], SegItem::Think(_)) {
                k += 1;
            }
            let run = &items[start..k];
            lines.push(Line::from(Span::styled(
                format!(
                    "  └ {} · {}",
                    crate::tui::activity::act_text("act.section.think", &[]),
                    run.len()
                ),
                dim(ui),
            )));
            for item in run {
                if let SegItem::Think(r) = item {
                    push_reasoning(lines, r, ui, w);
                }
            }
        } else {
            let mut batch: Vec<&ToolLogEntry> = Vec::new();
            while k < items.len() {
                if let SegItem::Tool(t) = items[k] {
                    batch.push(t);
                    k += 1;
                } else {
                    break;
                }
            }
            emit_tool_batch(lines, app, &batch, ui, w);
        }
    }
    if is_last_seg && !turn.stats.modules.is_empty() {
        lines.push(Line::from(Span::styled(
            format!(
                "  └ {}",
                crate::tui::activity::act_text(
                    "act.section.modules",
                    &[("n", &turn.stats.modules.len().to_string())]
                )
            ),
            dim(ui),
        )));
        for (m, n) in &turn.stats.modules {
            lines.push(Line::from(Span::styled(
                format!("    {}", crate::tui::activity::module_line(m, *n)),
                ink(ui),
            )));
        }
    }
}

fn render_transcript(f: &mut Frame, area: Rect, app: &mut App) {
    let ui = &app.ui;
    let w = area.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    // The / filter hides non-matching rows; fold decisions live on each turn's
    // ActivityBlock. v5.1.0: a block is drawn as one segment per contiguous
    // Tool/Reasoning run, at that run's true timeline position.
    let timeline = app.timeline();

    // v5.3.0: an empty conversation used to open on an empty rectangle, which
    // reads as a program that has not started. The welcome card names what
    // this is, where it is, and the three keys that matter.
    // ...but not behind an open panel: an overlay is a centred rectangle and
    // the card would show around its edges, which reads as a rendering fault
    // rather than as a dialog over a page.
    if timeline.is_empty()
        && app.streaming.is_empty()
        && app.activity_blocks.is_empty()
        && app.reasoning_log.is_empty()
        && !matches!(
            app.mode,
            Mode::Help
                | Mode::Sessions
                | Mode::Settings
                | Mode::Automation
                | Mode::Panels
                | Mode::Ask
                | Mode::Approval
        )
    {
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let mut lines = crate::tui::welcome::card(
            ui,
            w,
            &app.model_name,
            &cwd,
            &app.session_title,
            app.needs_setup,
        );
        // Clip to the area ourselves. A Paragraph writes past the bottom of
        // its area when the text is taller than the box, and the welcome card
        // is taller than a short transcript: the tail of the card landed on
        // the plan strip and the status row below it.
        lines.truncate(area.height as usize);
        f.render_widget(Paragraph::new(lines), area);
        return;
    }

    let rows = row_plan(app, &timeline);
    let item_block = |it: &TimelineItem<'_>| -> Option<usize> {
        match it {
            TimelineItem::Tool(t) => block_of_seq(&app.activity_blocks, t.seq),
            TimelineItem::Reasoning(r) => block_of_seq(&app.activity_blocks, r.seq),
            _ => None,
        }
    };
    let mut segs: Vec<Seg> = Vec::new();
    let mut seg_of_item: Vec<Option<usize>> = vec![None; timeline.len()];
    let mut i = 0usize;
    while i < timeline.len() {
        let Some(bi) = item_block(&timeline[i]) else {
            i += 1;
            continue;
        };
        if !app
            .activity_blocks
            .get(bi)
            .map(|b| b.is_block_mode())
            .unwrap_or(false)
        {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut items = Vec::new();
        while j < timeline.len() {
            match item_block(&timeline[j]) {
                Some(b2) if b2 == bi => {
                    items.push(j);
                    j += 1;
                }
                _ => break,
            }
        }
        let shown_start = items.iter().copied().find(|&k| rows[k] == Row::Shown);
        let si = segs.len();
        for &k in &items {
            seg_of_item[k] = Some(si);
        }
        segs.push(Seg { bi, items, shown_start });
        i = j;
    }
    let last_seg_for_block = |bi: usize| -> Option<usize> {
        segs.iter()
            .enumerate()
            .filter(|(_, s)| s.bi == bi)
            .map(|(si, _)| si)
            .max()
    };
    let seg_ends_at_tail = |si: usize| -> bool {
        segs.get(si)
            .and_then(|s| s.items.last().copied())
            .map(|last| last + 1 == timeline.len())
            .unwrap_or(false)
    };
    let block_has_activity = |bi: usize| -> bool {
        segs.iter().any(|s| s.bi == bi)
            || app
                .tool_log
                .iter()
                .any(|t| block_of_seq(&app.activity_blocks, t.seq) == Some(bi))
            || app
                .reasoning_log
                .iter()
                .any(|r| block_of_seq(&app.activity_blocks, r.seq) == Some(bi))
    };

    for (idx, item) in timeline.iter().enumerate() {
        if rows[idx] == Row::Hidden {
            continue;
        }
        if let Some(si) = seg_of_item[idx] {
            let seg = &segs[si];
            if seg.shown_start != Some(idx) {
                continue;
            }
            let bi = seg.bi;
            let turn = app.activity_blocks[bi].clone();
            let is_last_seg = last_seg_for_block(bi) == Some(si);
            let tail = seg_ends_at_tail(si);
            let live_here = if is_last_seg && tail {
                turn.live.as_ref()
            } else {
                None
            };
            let display = segment_display_block(&turn, &timeline, seg, is_last_seg, live_here);
            if !lines.is_empty() {
                lines.push(Line::raw(""));
            }
            let open = block_is_open(app, &turn);
            let focused = app.focused_block == Some(bi);
            let lead = if focused { "❯ " } else { "• " };
            let hint = if open { " · e collapse" } else { " · e expand" };
            let summary = display.summary();
            let head_style = if focused {
                bold_ink(ui).add_modifier(Modifier::REVERSED)
            } else {
                bold_ink(ui)
            };
            lines.push(Line::from(vec![
                Span::styled(lead, accent(ui)),
                Span::styled(summary, head_style),
                Span::styled(hint, dim(ui)),
            ]));
            if open {
                push_segment_sections(&mut lines, app, &turn, &timeline, seg, is_last_seg, ui, w);
            }
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        match item {
            TimelineItem::Msg(m) => match m.role {
                MessageRole::User => {
                    let content = app.shown(&m.content);
                    push_block(&mut lines, &content, "▌ ", "  ", w, accent(ui), ink(ui))
                }
                MessageRole::Assistant => {
                    let content = app.shown(&m.content);
                    push_block(&mut lines, &content, "• ", "  ", w, dim(ui), ink(ui))
                }
                MessageRole::System => {
                    // v5.3.0: only a failure is drawn as a failure.
                    //
                    // Every system message used to get the red cross, so
                    // /doctor, /usage, /config, /history and /workspace —
                    // every command the user ran — printed as if the program
                    // had errored. A note is a note: the elbow glyph in the
                    // quiet half of the palette, which is what a command's
                    // answer is.
                    if let Some(text) = m.content.strip_prefix("Error: ") {
                        let text = app.shown(text);
                        push_block(&mut lines, &text, "✗ ", "  ", w, err(ui), ink(ui));
                    } else {
                        let content = app.shown(&m.content);
                        push_block(&mut lines, &content, "└ ", "  ", w, dim(ui), ink(ui));
                    }
                }
            },
            TimelineItem::Reasoning(r) => push_reasoning(&mut lines, r, ui, w),
            TimelineItem::Tool(t) => push_tool(&mut lines, app, t, ui, w),
            TimelineItem::Narration(n) => {
                // v5.0.0: a quiet model side note, distinct from tool rows.
                let content = app.shown(n);
                push_block(&mut lines, &content, "  ✎ Note: ", "            ", w, dim(ui), dim(ui));
            }
        }
    }

    // Trailing live head: a tool/thinking step that just started AFTER text
    // already on screen has no timeline row yet. Draw it at the tail (below the
    // text, never above it) instead of hoisting the live summary to an older
    // activity segment.
    if let Some(bi) = app.activity_blocks.len().checked_sub(1) {
        let turn = app.activity_blocks[bi].clone();
        if let Some(live) = turn.live.as_ref() {
            let answer_live = live.kind == "answer";
            if !answer_live && turn.is_block_mode() && block_has_activity(bi) {
                let already_at_tail = segs
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.bi == bi)
                    .max_by_key(|(_, s)| s.items.last().copied().unwrap_or(0))
                    .map(|(si, _)| seg_ends_at_tail(si))
                    .unwrap_or(false);
                if !already_at_tail {
                    let mut display = crate::tui::activity::ActivityBlock::new(
                        &turn.session_id,
                        turn.started_seq,
                    );
                    display.key = turn.key.clone();
                    display.fold = turn.fold;
                    display.status = turn.status;
                    display.live = Some(live.clone());
                    if !lines.is_empty() {
                        lines.push(Line::raw(""));
                    }
                    let open = block_is_open(app, &turn);
                    let focused = app.focused_block == Some(bi);
                    let lead = if focused { "❯ " } else { "• " };
                    let hint = if open { " · e collapse" } else { " · e expand" };
                    let summary = display.summary();
                    let head_style = if focused {
                        bold_ink(ui).add_modifier(Modifier::REVERSED)
                    } else {
                        bold_ink(ui)
                    };
                    lines.push(Line::from(vec![
                        Span::styled(lead, accent(ui)),
                        Span::styled(summary, head_style),
                        Span::styled(hint, dim(ui)),
                    ]));
                }
            }
        }
    }

    // The live reply is a block too; it just is not committed yet.
    // (v4.3.1: reasoning now lives in the timeline above, next to the tool
    // call each step triggered, instead of one block at the tail.)
    if app.streaming_active && !app.streaming.is_empty() {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        let streaming = app.shown(&app.streaming);
        push_block(&mut lines, &streaming, "• ", "  ", w, dim(ui), ink(ui));
    }

    // Scroll: `chat_scroll` counts lines up from the tail. Saturate instead of
    // truncating: casting a transcript longer than u16::MAX wrapped to 0 and
    // showed the top of the conversation as if it were the tail.
    let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let mut offset = total
        .saturating_sub(area.height)
        .saturating_sub(if app.follow_tail { 0 } else { app.chat_scroll });
    // ratatui's Paragraph adds the line index to `area.top()` in u16; with the
    // transcript below row 0 a saturated offset can push that add past
    // u16::MAX (debug overflow / release wrap). Clamp the window to the last
    // u16 coordinate that still has a row on screen.
    let max_offset = u16::MAX
        .saturating_sub(area.top())
        .saturating_sub(area.height.saturating_sub(1));
    offset = offset.min(max_offset);

    f.render_widget(Paragraph::new(lines).scroll((offset, 0)), area);
}

/// Trim a row to the terminal width, at the tail. Width is display columns
/// (CJK/emoji two, zero-width marks none, tab expanded), identical on every OS.
pub fn fit_row(text: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    style::clip_ellipsis(text, budget)
}

/// Emit a wrapped block with a first-line prefix and a continuation prefix.
fn push_block(
    out: &mut Vec<Line<'static>>,
    text: &str,
    first: &str,
    cont: &str,
    width: usize,
    prefix_style: RStyle,
    body_style: RStyle,
) {
    let budget = width.saturating_sub(style::display_width(first)).max(8);
    for (i, seg) in style::wrap_cols(text, budget).into_iter().enumerate() {
        let lead = if i == 0 { first } else { cont };
        out.push(Line::from(vec![
            Span::styled(lead.to_string(), prefix_style),
            Span::styled(seg, body_style),
        ]));
    }
}



/// The payload the elbow shows: the non-subject arguments, one `k=v` per line.
/// The patch a call carries, when it carries one.
///
/// `tool_payload` flattens a flat object into `key: value` lines and keeps the
/// first line only, which is right for `limit: 40` and wrong for a patch: the
/// +/- lines are the point. `serde_json` already decodes the escapes, so the
/// diff arrives here as real lines instead of a literal \n.
pub fn diff_body(args: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(args.trim()).ok()?;
    let obj = v.as_object()?;
    for key in ["diff", "patch", "unified_diff", "new_content", "content"] {
        if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
            if s.lines().any(|l| l.starts_with('+') || l.starts_with('-')) {
                return Some(s.to_string());
            }
        }
    }
    None
}

#[cfg_attr(not(test), allow(dead_code))]
fn tool_payload(args: &str) -> String {
    tool_payload_width(args, 100)
}

/// v4.3.1: payload values are clipped to the available body columns, so the
/// ellipsis moves with the terminal width like the tool row itself.
fn tool_payload_width(args: &str, width: usize) -> String {
    let t = args.trim();
    if t.is_empty() || t == "{}" {
        return String::new();
    }
    // Anything that is not a flat object is shown verbatim.
    if !(t.starts_with('{') && t.ends_with('}')) {
        return t.to_string();
    }
    let mut out = Vec::new();
    for (k, v) in flat_pairs(t) {
        if matches!(k.as_str(), "path" | "file_path" | "query" | "url" | "command" | "cmd") {
            continue;
        }
        if v.is_empty() || v == "null" {
            continue;
        }
        let prefix = format!("{k}: ");
        let room = width.saturating_sub(style::display_width(&prefix)).max(4);
        out.push(format!("{}{}", prefix, first_line_cols(&v, room)));
    }
    out.join("\n")
}

/// Minimal `"key": value` reader — enough to show a call, not a JSON parser.
fn flat_pairs(t: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes: Vec<char> = t.chars().collect();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != '"' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != '"' {
            if bytes[j] == '\\' {
                j += 1;
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let key: String = bytes[start..j].iter().collect();
        i = j + 1;
        while i < bytes.len() && (bytes[i] == ' ' || bytes[i] == ':') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == '"' {
            let vs = i + 1;
            let mut k = vs;
            while k < bytes.len() && bytes[k] != '"' {
                if bytes[k] == '\\' {
                    k += 1;
                }
                k += 1;
            }
            let val: String = bytes[vs..k.min(bytes.len())].iter().collect();
            out.push((key, val));
            i = k + 1;
        } else {
            let vs = i;
            while i < bytes.len() && bytes[i] != ',' && bytes[i] != '}' {
                i += 1;
            }
            let val: String = bytes[vs..i].iter().collect();
            out.push((key, val.trim().to_string()));
        }
    }
    out
}

fn json_string_field(t: &str, key: &str) -> Option<String> {
    flat_pairs(t)
        .into_iter()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| first_line(&v, 80))
}

fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}

/// v4.3.1: first line clipped by display columns (CJK/emoji/tab aware).
fn first_line_cols(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("");
    style::clip_ellipsis(line, max)
}

// ---------------------------------------------------------------- footer

/// How many rows the draft occupies: one per line, capped so a pasted document
/// cannot push the transcript off screen.
fn composer_height(app: &App) -> u16 {
    if app.mode != Mode::Insert {
        return 1;
    }
    (app.input.split('\n').count().max(1)).min(COMPOSER_ROWS) as u16
}

/// Draft lines the composer shows at once.
const COMPOSER_ROWS: usize = 6;

/// `(first visible line, first visible column)` of the composer.
///
/// There is no caret movement in this composer — you always type at the end —
/// so "follow the caret" reduces to "keep the last line and its tail in view".
/// Both windows were missing: a draft taller than six lines kept showing lines
/// 1-6 while you typed on line 9, and a line wider than the box was clipped at
/// the right edge, so everything past it was invisible and the caret sat frozen
/// on the last column.
fn composer_window(app: &App, width: usize) -> (usize, usize) {
    let lines: Vec<&str> = app.input.split('\n').collect();
    let caret_line = lines.len().saturating_sub(1);
    let first_line = caret_line.saturating_sub(COMPOSER_ROWS - 1);
    let avail = width.saturating_sub(2).max(1); // `› ` is two columns
    let caret_col = style::display_width(lines[caret_line]);
    let shift = caret_col.saturating_sub(avail.saturating_sub(1));
    (first_line, shift)
}

/// The footer is `[working] + draft + status + meta + keys`.
fn footer_height(app: &App) -> u16 {
    composer_height(app) + 3 + u16::from(app.turn_started.is_some())
}

fn render_footer(f: &mut Frame, area: Rect, app: &App) {
    let ui = &app.ui;
    // Clear first: after cooked-mode input the terminal echoed the typed line
    // itself, so those cells are not in ratatui's buffer and a shorter redraw
    // would leave the tail of the old text behind.
    f.render_widget(Clear, area);

    let mut constraints: Vec<Constraint> = Vec::new();
    if app.turn_started.is_some() {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(composer_height(app)));
    constraints.push(Constraint::Length(1)); // status
    constraints.push(Constraint::Length(1)); // meta
    constraints.push(Constraint::Length(1)); // keys
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    let mut y = 0usize;

    // Working line: spinner · label · elapsed. No "esc to interrupt", because
    // this TUI cannot interrupt a turn — a hint that does nothing is worse than
    // no hint.
    if let Some(started) = app.turn_started {
        let frame = SPINNER[app.spin % SPINNER.len()];
        let secs = started.elapsed().as_secs();
        let label = close_cli::i18n::t(app.lang, if app.streaming_active { "tui.status.responding" } else { "tui.status.working" });
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{frame} "), accent(ui)),
                Span::styled(label.to_string(), ink(ui)),
                Span::styled(format!(" ({secs}s)"), dim(ui)),
            ])),
            rows[y],
        );
        y += 1;
    }

    // Composer: `› ` then the draft. In Normal mode the draft is empty and the
    // line shows the idle prompt with a one-word affordance.
    if app.mode == Mode::Insert {
        let width = rows[y].width as usize;
        let avail = width.saturating_sub(2).max(1);
        let (first_line, shift) = composer_window(app, width);
        let all: Vec<&str> = app.input.split('\n').collect();
        let mut draft: Vec<Line> = Vec::new();
        for (i, text) in all.iter().enumerate().skip(first_line).take(COMPOSER_ROWS) {
            // The `›` belongs to the first line of the DRAFT, not to the first
            // line of the window: once the box scrolls, every visible line is a
            // continuation and must be indented like one.
            let glyph = if i == 0 { "› " } else { "  " };
            let gs = if i == 0 { accent(ui).add_modifier(Modifier::BOLD) } else { dim(ui) };
            draft.push(Line::from(vec![
                Span::styled(glyph, gs),
                Span::styled(style::cols_window(text, shift, avail), ink(ui)),
            ]));
        }
        // Clear first: the box changes height as lines are added and removed,
        // and a cell that no longer gets written must not keep old text.
        f.render_widget(Clear, rows[y]);
        f.render_widget(Paragraph::new(draft), rows[y]);
    } else {
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("› ", dim(ui)),
                Span::styled(close_cli::i18n::t(app.lang, "tui.ready.hint"), dim(ui)),
            ])),
            rows[y],
        );
    }
    // `y` indexes the LAYOUT AREAS, not terminal rows: the composer is one
    // area however many rows it spans. Advancing by its height walked off the
    // end of `rows` and panicked on the first `⏎` in the composer.
    y += 1;

    // Blank separator, as in the reference TUI's composer — or the last status line.
    //
    // `App::status` was written by every command and rendered nowhere, so
    // `Cancelled`, `Session saved: …`, `Plan mode …` and `Nothing to undo`
    // were all invisible: the commands looked like they did nothing.
    let status = app.status.trim();
    if app.mode == Mode::Filter {
        // A filter you cannot see is indistinguishable from messages that
        // vanished, so the query owns the status row while it is open.
        let shown = if app.filter.is_empty() {
            "…".to_string()
        } else {
            app.filter.clone()
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("  / ", accent(ui)),
                Span::styled(
                    style::fit(&shown, area.width.saturating_sub(14) as usize),
                    ink(ui),
                ),
                Span::styled(close_cli::i18n::t(app.lang, "tui.footer.filter.clear"), dim(ui)),
            ])),
            rows[y],
        );
    } else if let Some(notice) = app.notice.as_deref() {
        // A sticky failure (the session database could not be opened) outranks
        // the transient status line, which the next `Ready` event wipes.
        // v5.3.0: it is marked, so a red line in the middle of the frame is
        // recognisable as an error and not as another dim status word.
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("  \u{26a0} ", err(ui)),
                Span::styled(
                    style::fit(notice.trim(), area.width.saturating_sub(4) as usize),
                    err(ui),
                ),
            ])),
            rows[y],
        );
    } else if let Some(toast) = app.toast_text() {
        // v5.3.1: a failure the user must SEE. The desktop app shows it as a
        // red toast under the input box; the terminal wrote it into the dim
        // status line, where the next event wiped it.
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("  \u{26a0} ", err(ui)),
                Span::styled(
                    style::fit(toast.trim(), area.width.saturating_sub(4) as usize),
                    err(ui),
                ),
            ])),
            rows[y],
        );
    } else if let Some(hint) = app.slash_suggestion() {
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("  ", dim(ui)),
                Span::styled(
                    style::fit(&hint, area.width.saturating_sub(2) as usize),
                    accent(ui),
                ),
            ])),
            rows[y],
        );
    } else if status.is_empty() || status == "Starting..." {
        f.render_widget(Paragraph::new(Line::raw("")), rows[y]);
    } else {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                style::fit(&format!("  {status}"), area.width as usize),
                dim(ui),
            ))),
            rows[y],
        );
    }
    y += 1;

    // Status bar: model · mode · tools · tokens · running. The words are a
    // contract (`status_meta_tail` builds the same text for the tests); the
    // v5.3.0 change is the hierarchy — the model is loud, the counters are
    // quiet, and a running tool count comes alive.
    f.render_widget(
        Paragraph::new(Line::from(crate::tui::status_bar::meta_line(
            ui,
            &app.model_name,
            crate::tui::status_bar::mode_word_for_state(
                app.plan_mode,
                app.cruise_on(),
                app.cruise_paused,
            ),
            app.tool_count,
            app.token_count,
            app.running_tools(),
            &model_info_tail(app),
            &close_cli::tool_row::turn_receipt_text_lang(app.lang, app.turn_ms),
        ))),
        rows[y],
    );
    y += 1;

    // Keys: only what actually works, `·`-separated. The key names are the
    // accent half and the verbs the dim half, so the eye lands on `?`
    // instead of on a wall of words.
    f.render_widget(
        Paragraph::new(Line::from(crate::tui::status_bar::keys_line(
            ui,
            app.mode == Mode::Insert,
        ))),
        rows[y],
    );
}

/// Where the terminal's own cursor belongs while the composer owns the draft.
///
/// Insert mode keeps raw mode and the app draws the draft itself (see
/// `run_event_loop`), so the terminal cursor is only the caret: it has to sit
/// on the character the next keystroke will land on, not at the end of the key
/// hints, and it is what an IME anchors its candidate window to. Parking it on
/// the footer instead produced `q quit<draft text>` on the last row before
/// v1.1.10.
pub fn composer_cursor(app: &App, area: Rect) -> (u16, u16) {
    let footer = footer_height(app);
    let top = area.height.saturating_sub(footer);
    let first_row = top + u16::from(app.turn_started.is_some());
    let width = area.width as usize;
    let avail = width.saturating_sub(2).max(1);
    let lines: Vec<&str> = app.input.split('\n').collect();
    let caret_line = lines.len().saturating_sub(1);
    let (first_line, shift) = composer_window(app, width);
    let caret_col = style::display_width(lines[caret_line]).saturating_sub(shift);
    // `› ` is two columns wide; continuation rows use two blanks. The caret
    // stays on the last visible column when the tail runs past the edge.
    let x = 2 + caret_col.min(avail.saturating_sub(1));
    (
        (x as u16).min(area.width.saturating_sub(1)),
        ((first_row + (caret_line - first_line) as u16)).min(area.height.saturating_sub(1)),
    )
}

// ------------------------------------------------------------------ help

fn render_help(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    // v5.3.0: the help owns the transcript band -- below the header, above
    // the composer -- instead of a centred rect over the whole frame. A
    // 72x88% rect overlapped the wordmark and the composer, and the chrome
    // outside its edges showed through between the help rows (the QA frame
    // had "Keys" cut into the logo). Clearing the whole band hides the
    // transcript cleanly and leaves the header and the status bar legible.
    let frame = f.area();
    let top = crate::tui::header::height(frame).min(frame.height.saturating_sub(1));
    let footer = footer_height(app);
    let bottom = frame
        .height
        .saturating_sub(footer)
        .max(top + 1)
        .min(frame.height);
    let area = Rect {
        x: 0,
        y: top,
        width: frame.width,
        height: bottom.saturating_sub(top),
    };
    f.render_widget(Clear, area);

    // v5.3.0: the content lives in `tui::help`. The keys are grouped by
    // what they do, and the overlay carries the two blocks the desktop help
    // screen has and the terminal never did: what this build is, and how to
    // diagnose it.
    let about = crate::tui::help::About {
        version: env!("CARGO_PKG_VERSION").to_string(),
        workspace: std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        data_dir: close_core::paths::data_root().display().to_string(),
        model: app.model_name.clone(),
    };
    let lines = crate::tui::help::lines(ui, area.width as usize, &about);

    // Scrollable body + a fixed footer hint. Scrolling is clamped to the real
    // line count, so End lands on the last page instead of a blank panel.
    let body_h = area.height.saturating_sub(1).max(1) as usize;
    let max_scroll = lines.len().saturating_sub(body_h);
    let scroll = app.help_scroll.min(max_scroll) as u16;
    let body = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height.saturating_sub(1).max(1),
    };
    f.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
    let hint = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "  Esc / ? close · j k scroll · PgUp PgDn page · Home / End",
            dim(ui),
        ))),
        hint,
    );
}

/// A centred rect, clamped so a small terminal still gets a whole panel.
// ---------------------------------------------------------------- overlays

/// The session list: the terminal's version of the app's sidebar.
///
/// Same order as the sidebar (`pinned DESC, updated_at DESC`, straight from
/// `Db::list_sessions`), same titles. The selection marker is `›`, the glyph the
/// transcript already uses for "this is where you are".
fn render_picker(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    let area = centered(f.area(), 74, 66);
    f.render_widget(Clear, area);

    let rule = "─".repeat(area.width as usize);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(close_cli::i18n::t(app.lang, "tui.picker.title"), bold_ink(ui)),
            Span::styled(
                // An empty list is 0/0. It used to read 1/0 — "the first of
                // zero conversations" — because the cursor was clamped up to 1
                // by the same expression that keeps it inside a full list.
                if app.picker.rows.is_empty() {
                    "  ·  0/0".to_string()
                } else {
                    format!(
                        "  ·  {}/{}",
                        (app.picker.sel + 1).min(app.picker.rows.len()),
                        app.picker.rows.len()
                    )
                },
                dim(ui),
            ),
        ]),
        Line::from(Span::styled(rule.clone(), dim(ui))),
    ];

    if app.picker.rows.is_empty() {
        lines.push(Line::from(Span::styled(close_cli::i18n::t(app.lang, "tui.picker.empty"), dim(ui))));
    }
    // The list scrolls with the selection. `take(10)` used to cap it at the
    // first ten rows: with 39 conversations, `j` past the tenth moved `sel`
    // while the screen stood still — and the visible rows kept showing the old
    // ones, so `⏎` opened a conversation nobody could see.
    let body_h = (area.height as usize).saturating_sub(4).max(1);
    let first = if app.picker.sel >= body_h { app.picker.sel + 1 - body_h } else { 0 };
    for (i, row) in app.picker.rows.iter().enumerate().skip(first).take(body_h) {
        let selected = i == app.picker.sel;
        let marker = if selected { "› " } else { "  " };
        let pin = if row.pinned { "·" } else { " " };
        let when = row.updated_at.get(0..10).unwrap_or("");
        let title_w = (area.width as usize).saturating_sub(2 + 2 + 12);
        lines.push(Line::from(vec![
            Span::styled(
                format!("{marker}{pin}"),
                if selected { accent(ui) } else { dim(ui) },
            ),
            Span::styled(
                style::fit(&row.title, title_w),
                if selected { ink(ui) } else { dim(ui) },
            ),
            Span::styled(format!("  {when}"), dim(ui)),
        ]));
    }

    if app.picker.confirms_delete {
        let t = app.picker.selected().map(|r| r.title.as_str()).unwrap_or("");
        lines.push(Line::from(Span::styled(
            close_cli::i18n::tf(app.lang, "tui.picker.confirm_delete", &[("t", t)]),
            err(ui),
        )));
    }

    lines.push(Line::from(Span::styled(rule, dim(ui))));
    lines.push(Line::from(Span::styled(
        close_cli::i18n::t(app.lang, "tui.picker.hint"),
        dim(ui),
    )));
    f.render_widget(Paragraph::new(lines), area);
}

/// The panel palette: the desktop app's panels, as a list you can open.
///
/// v5.3.1: `/panels` used to print a table. The desktop app opens a panel
/// from a palette; this is the terminal's version of the same thing: j/k
/// walks the list, Enter opens the panel, Esc closes it.
fn render_panels(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    let area = centered(f.area(), 84, 66);
    f.render_widget(Clear, area);

    let rule = "─".repeat(area.width as usize);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("Panels", bold_ink(ui)),
            Span::styled(
                if app.panels.rows.is_empty() {
                    "  ·  0/0".to_string()
                } else {
                    format!("  ·  {}/{}", app.panels.sel + 1, app.panels.rows.len())
                },
                dim(ui),
            ),
        ]),
        Line::from(Span::styled(rule, dim(ui))),
    ];

    let body_h = (area.height as usize).saturating_sub(4).max(1);
    let first = if app.panels.sel >= body_h {
        app.panels.sel + 1 - body_h
    } else {
        0
    };
    for (i, row) in app.panels.rows.iter().enumerate().skip(first).take(body_h) {
        let selected = i == app.panels.sel;
        let marker = if selected { "› " } else { "  " };
        let label_w = 20usize;
        lines.push(Line::from(vec![
            Span::styled(
                format!("{marker}"),
                if selected { accent(ui) } else { dim(ui) },
            ),
            Span::styled(
                style::fit(&row.label, label_w),
                if selected { ink(ui) } else { dim(ui) },
            ),
            Span::styled(
                style::fit(&row.detail, (area.width as usize).saturating_sub(label_w + 6)),
                dim(ui),
            ),
        ]));
    }

    let hint_h = area.height.saturating_sub(1);
    let hint = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "  Esc close · j k move · Enter open",
            dim(ui),
        ))),
        hint,
    );
    let _ = hint_h;
    f.render_widget(Paragraph::new(lines), area);
}
fn render_automation(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    let area = centered(f.area(), 84, 72);
    f.render_widget(Clear, area);
    let rule = "─".repeat(area.width as usize);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(close_cli::i18n::t(app.lang, "automation.title"), bold_ink(ui)),
            Span::styled(
                if app.automation_rows.is_empty() {
                    "  ·  0/0".to_string()
                } else {
                    format!("  ·  {}/{}", app.automation_sel + 1, app.automation_rows.len())
                },
                dim(ui),
            ),
        ]),
        Line::from(Span::styled(rule.clone(), dim(ui))),
    ];
    if app.automation_rows.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  {}", close_cli::i18n::t(app.lang, "automation.empty")),
            dim(ui),
        )));
    }
    let body_h = (area.height as usize).saturating_sub(5).max(1);
    let first = if app.automation_sel >= body_h { app.automation_sel + 1 - body_h } else { 0 };
    for (i, row) in app.automation_rows.iter().enumerate().skip(first).take(body_h) {
        let selected = i == app.automation_sel;
        let marker = if selected { "› " } else { "  " };
        let label_w = (area.width as usize).saturating_sub(2 + 12);
        lines.push(Line::from(vec![
            Span::styled(marker, if selected { accent(ui) } else { dim(ui) }),
            Span::styled(format!("{:<10}", style::fit(&row.kind, 10)), dim(ui)),
            Span::styled(style::fit(&row.label, label_w), ink(ui)),
        ]));
        if selected && !row.detail.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("    {}", style::fit(&row.detail, (area.width as usize).saturating_sub(6))),
                dim(ui),
            )));
        }
    }
    lines.push(Line::from(Span::styled(rule, dim(ui))));
    lines.push(Line::from(Span::styled(
        if app.automation_confirm_delete {
            close_cli::i18n::t(app.lang, "automation.keys.confirm")
        } else {
            close_cli::i18n::t(app.lang, "automation.keys")
        },
        dim(ui),
    )));
    f.render_widget(Paragraph::new(lines), area);
}

/// The settings sheet. Editable rows are the ones a terminal can change
/// honestly; the rest say where they live rather than pretending.
fn render_settings(f: &mut Frame, app: &App) {
    let ui = &app.ui;
    let area = centered(f.area(), 66, 62);
    f.render_widget(Clear, area);

    let rule = "─".repeat(area.width as usize);
    let mut lines = vec![
        Line::from(Span::styled(close_cli::i18n::t(app.lang, "tui.settings.title"), bold_ink(ui))),
        Line::from(Span::styled(rule.clone(), dim(ui))),
    ];

    let key_w = 12usize;
    for (i, row) in app.settings.rows.iter().enumerate() {
        let selected = i == app.settings.sel;
        let marker = if selected { "› " } else { "  " };
        let editable = !matches!(row.kind, crate::tui::panels::SettingKind::ReadOnly);
        // The row ends with " Enter" (6 columns): reserve it, or the value is
        // clipped by the trailing hint instead of fitting the line.
        let value_w = (area.width as usize).saturating_sub(2 + key_w + 8);
        lines.push(Line::from(vec![
            Span::styled(marker, if selected { accent(ui) } else { dim(ui) }),
            Span::styled(format!("{:<key_w$}", row.key), if editable { ink(ui) } else { dim(ui) }),
            Span::styled(style::fit(&row.value, value_w), ink(ui)),
            Span::styled(if editable { " Enter" } else { "" }, dim(ui)),
        ]));
    }

    lines.push(Line::from(Span::styled(rule, dim(ui))));
    // v5.3.0: the hint wraps instead of being clipped by the overlay edge
    // ("... change in the" was all a 66-column sheet showed of "in the app").
    for chunk in style::wrap_cols(
        &close_cli::i18n::t(app.lang, "tui.settings.hint"),
        area.width as usize,
    ) {
        lines.push(Line::from(Span::styled(chunk, dim(ui))));
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn centered(r: Rect, w_pct: u16, h_pct: u16) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - h_pct) / 2),
            Constraint::Percentage(h_pct),
            Constraint::Percentage((100 - h_pct) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - w_pct) / 2),
            Constraint::Percentage(w_pct),
            Constraint::Percentage((100 - w_pct) / 2),
        ])
        .split(v[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{App, MessageRole};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// v5.3.1: the status bar names the worktree the session is in, so the
    /// user can see that the session's paths no longer mean the terminal's
    /// cwd. The state is installed directly (no git): only the session ->
    /// worktree pointer matters for the rendering.
    #[test]
    fn the_status_bar_shows_the_session_worktree() {
        let (to_agent, _rx) = std::sync::mpsc::channel();
        let (_tx, from_agent) = std::sync::mpsc::channel();
        let mut app = App::new(to_agent, from_agent, Style::detect());
        app.session_id = Some("render-wt".to_string());

        close_core::session_worktree::remember(close_core::session_worktree::WorktreeSession {
            session_id: "render-wt".to_string(),
            repo: std::path::PathBuf::from("/tmp/repo"),
            branch: "close/wt/feature-x".to_string(),
            path: std::path::PathBuf::from("/tmp/pool/feature-x"),
            base_dir: std::path::PathBuf::from("/tmp/base"),
        });
        let tail = status_meta_tail(&app);
        assert!(
            tail.contains("wt:feature-x"),
            "the status tail must name the worktree: {tail}"
        );

        // Back in the checkout: no segment, and nothing else moved.
        close_core::session_worktree::leave("render-wt");
        let tail = status_meta_tail(&app);
        assert!(!tail.contains("wt:"), "the segment must disappear: {tail}");
    }

    fn frame_of(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_app(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| {
                // A double-width glyph owns two buffer cells; the second one is
                // left as the default space, so joining cell symbols verbatim
                // would read `a b c`. Skip the continuation cell.
                let mut line = String::new();
                let mut skip = false;
                for x in 0..w {
                    if skip {
                        skip = false;
                        continue;
                    }
                    let sym = buf[(x, y)].symbol();
                    line.push_str(sym);
                    if crate::style::display_width(sym) >= 2 {
                        skip = true;
                    }
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    fn app() -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        // Not a tty under `cargo test`: no colour, which is what we want to
        // assert layout against.
        App::new(tx, ev, crate::style::Style::detect())
    }

    /// 40 conversations, 15 windows' worth of `j`: the list must follow the
    /// selection. `take(10)` pinned the view to the first ten rows, so the
    /// highlight moved off screen and ⏎ opened something nobody could see.
    #[test]
    fn the_conversation_list_follows_the_selection() {
        let mut a = app();
        let rows: Vec<close_gui::db::SessionRow> = (0..40)
            .map(|i| close_gui::db::SessionRow {
                id: format!("id{i:02}"),
                title: format!("conversation {i:02}"),
                created_at: "2026-01-01T00:00:00".to_string(),
                updated_at: "2026-01-01T00:00:00".to_string(),
                category: String::new(),
                pinned: false,
                archived: false,
                kind: "chat".to_string(),
                folder_id: "default".to_string(),
            })
            .collect();
        a.picker = crate::tui::panels::Picker::new(rows);
        a.mode = Mode::Sessions;

        // A short window, so 16 rows genuinely do not fit and the view has to
        // move. With a tall panel every row fits and the bug is invisible.
        let first = frame_of(&mut a, 110, 24);
        assert!(first.iter().any(|r| r.contains("1/40")), "no position: {first:?}");
        assert!(first.iter().any(|r| r.contains("conversation 00")), "row 1 missing");

        for _ in 0..15 {
            a.picker.move_down();
        }
        let later = frame_of(&mut a, 110, 24);
        assert!(
            later.iter().any(|r| r.contains("16/40")),
            "the position indicator did not follow the selection: {later:?}"
        );
        assert!(
            later.iter().any(|r| r.contains("conversation 15")),
            "the selected row is not on screen: {later:?}"
        );
        assert!(
            !later.iter().any(|r| r.contains("conversation 00")),
            "the view did not scroll: {later:?}"
        );
    }

    /// A three-line draft must grow the footer, and it must not panic: the
    /// first version advanced the layout index by the composer's height, so the
    /// very first newline in the composer walked off `rows` and killed the TUI.
    #[test]
    fn a_multiline_draft_renders_without_panicking() {
        let mut a = app();
        a.mode = Mode::Insert;
        a.input = "one\ntwo\nthree".to_string();
        let f = frame_of(&mut a, 80, 24);
        for want in ["one", "two", "three"] {
            assert!(f.iter().any(|r| r.contains(want)), "{want} not drawn: {f:?}");
        }
        assert!(
            f.iter().any(|r| r.contains("send")),
            "the composer hint was pushed off screen: {f:?}"
        );
    }

    /// A draft taller than the box used to keep showing lines 1-6 while you
    /// kept typing on line 9: the box never followed the caret.
    #[test]
    fn a_tall_draft_follows_the_caret() {
        let mut a = app();
        a.mode = Mode::Insert;
        a.input = (0..9).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n");
        let f = frame_of(&mut a, 100, 30);
        assert!(
            f.iter().any(|r| r.contains("line8")),
            "the line being edited is off screen: {f:?}"
        );
        assert!(
            !f.iter().any(|r| r.contains("line0")),
            "the window did not scroll: {f:?}"
        );
        let (_, y) = composer_cursor(&a, Rect::new(0, 0, 100, 30));
        assert!(
            f[y as usize].contains("line8"),
            "the caret sits on row {y} = {:?}, not on the line being edited",
            f[y as usize]
        );
    }

    /// A draft line wider than the box was clipped at the right edge: what you
    /// typed past the edge was invisible and the caret froze on the last column.
    #[test]
    fn a_wide_draft_line_scrolls_instead_of_clipping() {
        let mut a = app();
        a.mode = Mode::Insert;
        // 150 columns with no periodic structure: a periodic filler made the
        // 98-column prefix equal the 98-column suffix, which is exactly how a
        // clipped row can still pass an `ends_with` check.
        let line: String = (0..50).map(|i| format!("{i:03}")).collect();
        a.input = line.clone();
        let f = frame_of(&mut a, 100, 30);
        let row = f
            .iter()
            .find(|r| r.starts_with('›'))
            .unwrap_or_else(|| panic!("no composer row: {f:?}"));
        let drawn = row.trim_start_matches("› ").to_string();
        assert!(
            line.ends_with(&drawn),
            "the visible text is not the tail of the draft: {drawn:?}"
        );
        assert!(
            drawn.chars().count() >= 90,
            "the window threw away too much of the line: {} cols",
            drawn.chars().count()
        );
        let (x, _) = composer_cursor(&a, Rect::new(0, 0, 100, 30));
        assert_eq!(x, 99, "the caret must sit at the last visible column");
    }

    /// Chinese input is two terminal columns per glyph; the terminal cursor
    /// (the IME candidate window anchors to it) must land after the full width.
    #[test]
    fn the_composer_cursor_counts_chinese_glyphs_as_two_columns() {
        let mut a = app();
        a.mode = Mode::Insert;
        a.input = "\u{4e2d}\u{6587}".to_string();
        let (x, _) = composer_cursor(&a, Rect::new(0, 0, 100, 30));
        assert_eq!(x, 2 + 4, "two Chinese glyphs occupy four columns after the prompt");
    }

    /// A wide glyph must never be cut in half: the half-glyph is what makes a
    /// line look like it was copied from the row above.
    #[test]
    fn the_column_window_drops_a_straddling_wide_glyph() {
        // Columns 0..8 are `abc`, then a 2-column glyph at 3..5.
        let s = "abc\u{4e2d}\u{6587}def";
        assert_eq!(crate::style::cols_window(s, 0, 3), "abc");
        assert_eq!(crate::style::cols_window(s, 3, 2), "\u{4e2d}");
        // `from = 4` lands inside the first CJK glyph (columns 3-4). The glyph is dropped
        // whole and the second one (column 5) becomes the first drawn one: a one-column
        // gap, never half a glyph.
        assert_eq!(crate::style::cols_window(s, 4, 2), "\u{6587}");
        // Columns: a0 b1 c2 glyph3-4 glyph5-6 d7 e8 f9.
        assert_eq!(crate::style::cols_window(s, 5, 3), "\u{6587}d");
        assert_eq!(crate::style::cols_window(s, 7, 3), "def");
    }

    /// Every command wrote `App::status` and nothing drew it, so `Cancelled`,
    /// `Session saved: …` and `Nothing to undo` were invisible.
    #[test]
    fn a_status_message_reaches_the_screen() {
        let mut a = app();
        a.status = "Cancelled".into();
        let f = frame_of(&mut a, 80, 20);
        assert!(
            f.iter().any(|row| row.contains("Cancelled")),
            "status never drawn: {f:?}"
        );
    }

    /// Pins the whole frame: wordmark, brand line, both gutters, the meta row
    /// and the blank status separator. It silently stopped running once, which
    /// is why it is the one test that asserts the *absence* of a row.
    #[test]
    fn the_frame_reads_like_the_reference() {
        let mut a = app();
        a.model_name = "deepseek-chat".into();
        a.tool_count = 40;
        a.push_msg_for_test(MessageRole::User, "read notes.txt");
        a.push_tool_for_test("read_file", r#"{"path":"notes.txt"}"#, true, 12);
        a.push_msg_for_test(MessageRole::Assistant, "three things.");
        let f = frame_of(&mut a, 80, 20);
        // Rows 0-2 are the wordmark, row 3 the one-line brand it sits above.
        assert_eq!(f[0].chars().count(), f[1].chars().count(), "ragged wordmark");
        assert!(f[0].starts_with("█▀▀"), "{}", f[0]);
        assert!(f[0].ends_with("█▀▀"), "the last letter must be an `e`: {}", f[0]);
        assert!(f[3].starts_with(">_ Close Agent (v"), "{}", f[3]);
        assert_eq!(f[4], "▌ read notes.txt");
        // The separator between verb and target must survive: a bare raw space
        // is skipped by the buffer diff, so the subject slides one column left
        // and the line reads `Readnotes.txt`.
        assert_eq!(f[6], "↳ Read file notes.txt");
        assert_eq!(f[8], "• three things.");
        assert_eq!(f[5].trim(), "", "blocks are separated by one blank line");
        assert!(f[19].contains("i type · ? help"), "{}", f[19]);
        // The status line used to be written and never drawn.
        assert_eq!(f[17].trim(), "", "no status -> the separator stays blank");
        assert!(f[18].contains("deepseek-chat · build · 40 tools"), "{}", f[18]);
    }

    /// The footer must advertise a key a Mac user can actually press.
    /// The sheet has to NAME the two knobs. A user who finds the model not
    /// thinking opens this screen first; a sheet without these rows is what made
    /// the problem invisible in 1.1.15 and earlier.
    #[test]
    fn the_settings_sheet_lists_the_thinking_knobs() {
        let mut a = app();
        a.open_settings();
        let f = frame_of(&mut a, 100, 30);
        let joined = f.join("\n");
        for key in ["thinking", "effort"] {
            assert!(
                joined.contains(key),
                "the settings sheet must name `{key}`:\n{joined}"
            );
        }
    }

    /// It said `Ctrl+S sessions · Ctrl+G settings`, which reads as a Windows
    /// convention; the GUI modifier never arrives in a TUI and Ctrl-G is Emacs'
    /// abort. The footer advertises the bare gestures instead.
    #[test]
    fn the_footer_advertises_bare_keys_not_control_chords() {
        let mut a = app();
        let f = frame_of(&mut a, 100, 22);
        let footer = f.join("\n");
        assert!(
            footer.contains("s sessions · , settings"),
            "the bare gestures are missing:\n{footer}"
        );
        assert!(
            !footer.contains("Ctrl+S sessions"),
            "the footer still asks for a control chord:\n{footer}"
        );
    }

    #[test]
    fn a_control_marker_never_reaches_the_screen() {
        // `[DONE]` is the model's own stop signal; the transcript must not show it.
        // Drive the real event path: a streamed reply ending in the marker,
        // interrupted by a tool call. The old guard called strip_done_markers
        // itself before pushing, so it could never observe the ToolCall branch
        // that forgot to strip.
        let mut a = app();
        a.apply_event(crate::tui::app::AgentEvent::Delta("done here [DONE]".into()));
        a.apply_event(crate::tui::app::AgentEvent::ToolCall(
            "read_file".into(),
            r#"{"path":"a.txt"}"#.into(),
            true,
            1,
            None,
        ));
        assert!(
            a.messages.iter().any(|m| m.content.contains("done here")),
            "the streamed text must still land in the transcript: {:?}",
            a.messages
        );
        let f = frame_of(&mut a, 80, 12);
        assert!(
            !f.iter().any(|l| l.contains("[DONE]")),
            "the marker leaked:\n{}",
            f.join("\n")
        );
    }

    #[test]
    fn a_failed_tui_row_prints_the_failure_reason_not_an_output_amount() {
        let mut a = app();
        a.tool_log.push(ToolLogEntry {
            tool: "run_shell".into(),
            args: r#"{"command":"make"}"#.into(),
            ok: false,
            ms: 1,
            seq: 0,
            result: Some(
                "exit_code=7\nstdout:\nline 1\nline 2\n[output truncated, original_length=1234]"
                    .into(),
            ),
        });
        let f = frame_of(&mut a, 80, 20);
        let all = f.join("\n");
        assert!(all.contains("make · failed: exit 7"), "reason missing:\n{all}");
        assert!(!all.contains("Ran cargo"), "failed exec claimed completion:\n{all}");
        assert!(!all.contains("1234"), "failed row leaked output amount:\n{all}");
    }

    #[test]
    fn a_short_window_drops_the_wordmark_instead_of_clipping_it() {
        let mut a = app();
        a.push_msg_for_test(MessageRole::User, "hi");
        for (w, h) in [(80u16, 8u16), (18u16, 24u16)] {
            let f = frame_of(&mut a, w, h);
            assert!(
                f[0].starts_with(">_ Close Agent (v"),
                "a {w}x{h} frame must fall back to the one-line brand, got: {}",
                f[0]
            );
            assert!(
                !f[0].contains('█'),
                "the logo must not be clipped into the {w}x{h} frame: {}",
                f[0]
            );
        }
    }

    #[test]
    fn a_narrow_window_wraps_with_a_two_column_indent() {
        let mut a = app();
        a.push_msg_for_test(
            MessageRole::User,
            "\u{8fd9}\u{662f}\u{4e00}\u{53e5}\u{5f88}\u{957f}\u{7684}\u{4e2d}\u{6587}\u{ff0c}\u{7528}\u{6765}\u{9a8c}\u{8bc1}\u{7a84}\u{7a97}\u{53e3}\u{4e0b}\u{662f}\u{5426}\u{4f1a}\u{6309}\u{4e24}\u{5217}\u{88c5}\u{8ba2}\u{7ebf}\u{6298}\u{884c}\u{ff0c}\u{800c}\u{4e0d}\u{662f}\u{88ab}\u{5207}\u{65ad}\u{3002}",
        );
        let f = frame_of(&mut a, 40, 14);
        let start = f
            .iter()
            .position(|l| l.starts_with("▌ "))
            .expect("the user block must open with the accent bar");
        assert!(crate::style::display_width(&f[start]) <= 40, "{:?}", f[start]);
        let conts: Vec<&String> = f.iter().skip(start + 1).filter(|l| l.starts_with("  ")).take(2).collect();
        assert!(!conts.is_empty(), "a long line must wrap");
        for line in conts {
            assert!(
                crate::style::display_width(line) <= 40,
                "a continuation line must fit: {line:?}"
            );
            assert!(!line.starts_with("▌"), "only the first line carries the bar");
        }
    }

    /// The overlay is the only thing that can unblock the agent thread, so
    /// what it says has to be complete: the question, the numbered options,
    /// and the keys that get out.
    #[test]
    fn the_ask_overlay_shows_the_question_numbered_options_and_keys() {
        let mut a = app();
        let (tx, _rx) = std::sync::mpsc::channel();
        a.apply_event(crate::tui::AgentEvent::Ask {
            question: "Which backup should be deleted?".into(),
            options: vec!["the old one".into(), "all of them".into()],
            reply: tx,
        });
        let f = frame_of(&mut a, 80, 24);
        let all = f.join("\n");
        assert!(all.contains("Question 1/1"), "{all}");
        assert!(all.contains("Which backup should be deleted?"), "{all}");
        assert!(all.contains("1. the old one"), "{all}");
        assert!(all.contains("2. all of them"), "{all}");
        assert!(all.contains("Enter submit answer"), "{all}");
    }

    /// v5.3.0 (restored list order): the checklist keeps the model's order, so
    /// the live row stays where the plan put it; finished rows are ticked and
    /// the header counts them.
    #[test]
    fn the_todo_panel_puts_the_live_step_first_and_counts_completed() {
        let mut a = app();
        a.todos = vec![
            crate::tui::app::TodoItem { content: "done thing".into(), status: "completed".into() },
            crate::tui::app::TodoItem { content: "waiting thing".into(), status: "pending".into() },
            crate::tui::app::TodoItem { content: "live thing".into(), status: "in_progress".into() },
        ];
        let f = frame_of(&mut a, 80, 24);
        let all = f.join("\n");
        assert!(all.contains("Task list · 1/3 complete"), "{all}");

        let done = f.iter().position(|l| l.contains("done thing")).expect("done row");
        let waiting = f.iter().position(|l| l.contains("waiting thing")).expect("pending row");
        let live = f.iter().position(|l| l.contains("live thing")).expect("live row");
        assert!(done < waiting && waiting < live, "order must follow the plan");
        assert!(f[live].contains('□'), "in-progress uses a box, not a tick");
        assert!(f[done].contains('✔'), "a finished step is ticked");
    }

    /// No checklist, no extra rows: an ordinary conversation must keep every
    /// line it had, otherwise the panel would push the transcript out of view.
    #[test]
    fn an_empty_checklist_costs_no_rows() {
        let a = app();
        assert_eq!(todo_height(&a), 0);
    }

    fn fifteen_steps() -> Vec<crate::tui::app::TodoItem> {
        (1..=15)
            .map(|i| crate::tui::app::TodoItem {
                content: format!("step {i}"),
                status: if i == 1 { "in_progress".into() } else { "pending".into() },
            })
            .collect()
    }

    /// A fifteen-step list folded keeps the four-row window and the header says
    /// where the window is; expanded, the whole list is on screen.
    #[test]
    fn a_long_checklist_keeps_the_panel_height_and_says_where_you_are() {
        let mut a = app();
        a.todos = fifteen_steps();
        assert_eq!(todo_height(&a), 1 + todo_rows_visible() as u16, "folded height is capped");

        let f = frame_of(&mut a, 80, 24);
        let head = f.iter().find(|l| l.contains("Task list")).expect("header");
        assert!(head.contains("1-4/15"), "header must show the window: {head}");
        assert!(f.iter().any(|l| l.contains("step 4")), "last visible step");
        assert!(!f.iter().any(|l| l.contains("step 5")), "step 5 is below the fold");

        a.plan_expanded = true;
        assert_eq!(todo_height(&a), 1 + 15, "expanded shows every step");
        let f = frame_of(&mut a, 80, 40);
        let head = f.iter().find(|l| l.contains("Task list")).expect("header");
        assert!(!head.contains("1-4/15"), "no window count when every step shows: {head}");
        assert!(f.iter().any(|l| l.trim().ends_with("step 1")), "first step");
        assert!(f.iter().any(|l| l.trim().ends_with("step 15")), "last step");
    }

    /// Scrolling reaches the tail the folded window hides; the expanded list
    /// draws every step, so it has nothing to scroll.
    #[test]
    fn scrolling_reaches_the_steps_the_window_hides() {
        let mut a = app();
        a.todos = fifteen_steps();
        for _ in 0..11 {
            a.scroll_todos(1);
        }
        assert_eq!(a.todo_scroll, 11);
        let f = frame_of(&mut a, 80, 24);
        let head = f.iter().find(|l| l.contains("Task list")).expect("header");
        assert!(head.contains("12-15/15"), "{head}");
        assert!(f.iter().any(|l| l.trim().ends_with("step 15")), "the tail is reachable");
        assert!(
            !f.iter().any(|l| l.trim().ends_with("step 1")),
            "step 1 scrolled off (matched exactly: `step 10..15` contain `step 1`)"
        );

        a.plan_expanded = true;
        a.scroll_todos(5);
        assert_eq!(a.todo_scroll, 0, "expanded list has nothing to scroll");
    }

    /// Clamped at both ends: scrolling past the end must not leave an empty box.
    #[test]
    fn the_checklist_viewport_stops_at_the_edges() {
        let mut a = app();
        a.todos = fifteen_steps();
        for _ in 0..100 {
            a.scroll_todos(1);
        }
        assert_eq!(a.todo_scroll, 15 - todo_rows_visible());
        for _ in 0..100 {
            a.scroll_todos(-1);
        }
        assert_eq!(a.todo_scroll, 0);
    }

    /// A list shorter than the window has nothing to scroll, and an empty list
    /// must not panic on an arithmetic underflow.
    #[test]
    fn short_and_empty_lists_do_not_scroll() {
        let mut a = app();
        a.scroll_todos(3);
        assert_eq!(a.todo_scroll, 0, "empty list clamps to zero");

        a.todos = fifteen_steps().into_iter().take(3).collect();
        a.scroll_todos(5);
        assert_eq!(a.todo_scroll, 0, "three steps fit, nothing to scroll");
        assert_eq!(todo_height(&a), 1 + 3);
    }

    /// The folded four-row window follows the live step as progress arrives:
    /// the newest progress stays on the bottom row instead of scrolling away.
    #[test]
    fn the_folded_task_list_follows_the_live_step_as_progress_arrives() {
        let mut a = app();
        let step = |i: usize, status: &str| crate::tui::app::TodoItem {
            content: format!("step {i}"),
            status: status.into(),
        };
        let mut items: Vec<_> = (1..=10)
            .map(|i| step(i, if i == 1 { "in_progress" } else { "pending" }))
            .collect();
        a.apply_event(crate::tui::app::AgentEvent::TodoList(items.clone()));
        assert_eq!(a.todo_scroll, 0, "the live step is inside the first window");
        let head = frame_of(&mut a, 80, 24)
            .into_iter()
            .find(|l| l.contains("Task list"))
            .expect("header");
        assert!(head.contains("1-4/10"), "{head}");

        // Steps 1-5 finish and step 6 becomes the live one.
        items = (1..=10)
            .map(|i| {
                let status = if i <= 5 {
                    "completed"
                } else if i == 6 {
                    "in_progress"
                } else {
                    "pending"
                };
                step(i, status)
            })
            .collect();
        a.apply_event(crate::tui::app::AgentEvent::TodoList(items.clone()));
        assert_eq!(a.todo_scroll, 2, "window ends on step 6");
        let f = frame_of(&mut a, 80, 24);
        let head = f.iter().find(|l| l.contains("Task list")).expect("header");
        assert!(head.contains("3-6/10"), "{head}");
        assert!(f.iter().any(|l| l.trim().ends_with("step 6")), "live step is visible");
        assert!(!f.iter().any(|l| l.trim().ends_with("step 2")), "step 2 scrolled off");

        // Everything finishes: the window lands on the tail.
        items = (1..=10).map(|i| step(i, "completed")).collect();
        a.apply_event(crate::tui::app::AgentEvent::TodoList(items));
        assert_eq!(a.todo_scroll, 6, "window ends on the last step");
        let f = frame_of(&mut a, 80, 24);
        let head = f.iter().find(|l| l.contains("Task list")).expect("header");
        assert!(head.contains("7-10/10"), "{head}");
        assert!(head.contains("10/10 complete"), "{head}");
        assert!(f.iter().any(|l| l.trim().ends_with("step 10")), "last step is visible");
    }

    #[test]
    fn the_row_shows_the_subject_not_the_json() {
        // R6-C: the same sentence the GUI prints, from the same table.
        assert_eq!(
            tool_row_text("read_file", r#"{"path":"work/notes.txt"}"#, true, None),
            "Read file notes.txt"
        );
        assert_eq!(
            tool_row_text("read_file", r#"{"path":"a.js","offset":12,"limit":29}"#, true, None),
            "Read file a.js lines 12–40"
        );
        assert_eq!(
            tool_row_text("run_shell", r#"{"command":"cargo test --workspace"}"#, true, None),
            "Ran cargo test --workspace"
        );
        // v3.0 R7-A: the counts the call carried, and a count it did not
        // carry is `?`. A write_file may overwrite, and its payload does not
        // say what it replaced, so the removed count is unknown, not zero.
        assert_eq!(
            tool_row_text("write_file", r#"{"path":"/tmp/X","content":"a\nb\nc"}"#, true, None),
            "Edited X +3 ?"
        );
        assert_eq!(
            tool_row_text("create_file", r#"{"path":"/tmp/X","content":"a\nb\nc"}"#, true, None),
            "Edited X +3 -0"
        );
    }

    /// R24-E: one line per call, and a failure says why ON that line. The
    /// terminal prints the same sentence the app prints - one table, two front
    /// ends - and no status line and no "back to done" line under it.
    #[test]
    fn a_failed_call_is_one_line_with_its_reason() {
        let row = tool_row_text(
            "run_shell",
            r#"{"command":"make"}"#,
            false,
            Some("Error: exit code 1"),
        );
        // v3.0.9: a failed row names the object + reason, never "Ran".
        assert_eq!(row, "make · failed: exit code 1");
        assert!(!row.contains('\n'), "one line, always: {row}");
        assert!(!row.contains("returned"), "the terminal has no returned line: {row}");
        assert!(!row.contains("✓"), "the terminal has no status glyph: {row}");
    }

    /// R24-B / v3.0.11: "{}" is not an argument object. A FAILED call without
    /// arguments still says the parameters are unavailable; a SUCCESSFUL one
    /// names the call and its completion instead (tool_row.rs
    /// v311_success_never_says_parameters_unavailable pins the same rule).
    #[test]
    fn a_call_without_arguments_says_the_parameters_are_unavailable() {
        for (tool, args) in [
            ("write_file", "{}"),
            ("run_shell", "{}"),
            ("read_file", "{}"),
            ("some_future_tool", "{}"),
        ] {
            let ok_row = tool_row_text(tool, args, true, None);
            assert_eq!(
                ok_row,
                format!("{tool} done"),
                "a successful call without arguments names the call, not parameters unavailable: {ok_row}"
            );
            assert!(
                !ok_row.contains("parameters unavailable"),
                "a successful call must not say parameters are unavailable: {ok_row}"
            );
            assert!(!ok_row.contains("{}"), "{tool} printed an empty object: {ok_row}");

            let fail_row = tool_row_text(tool, args, false, Some("Error: boom"));
            assert!(
                fail_row.contains("parameters unavailable"),
                "{tool} without arguments must say so when it failed: {fail_row}"
            );
            assert!(
                fail_row.contains(tool),
                "a failed call names the tool: {fail_row}"
            );
            assert!(fail_row.contains("failed"), "{fail_row}");
            assert!(!fail_row.contains("{}"), "{tool} printed an empty object: {fail_row}");
        }
    }

    #[test]
    fn payload_drops_the_subject_field() {
        let p = tool_payload(r#"{"path":"a.txt","limit":40}"#);
        assert_eq!(p, "limit: 40");
    }

    #[test]
    fn an_unknown_tool_still_renders() {
        // v3.0.10/v3.0.11: a call whose arguments carry no summary names the
        // CALL, the same sentence the GUI prints since B-16. A successful call
        // reports completion; a failed one names the call with parameters unavailable.
        let row = tool_row_text("some_future_tool", r#"{"x":1}"#, true, None);
        assert_eq!(row, "some_future_tool done");
        let failed = tool_row_text("some_future_tool", r#"{"x":1}"#, false, Some("Error: boom"));
        assert_eq!(failed, "some_future_tool · parameters unavailable · failed");
        assert_eq!(row_icon("some_future_tool"), "•");
    }

    /// The character that stands in for each class of call.
    #[test]
    fn every_class_has_its_terminal_glyph() {
        assert_eq!(row_icon("run_shell"), "❯");
        assert_eq!(row_icon("think"), "◇");
        assert_eq!(row_icon("read_file"), "↳");
        assert_eq!(row_icon("apply_patch"), "✎");
        assert_eq!(row_icon("grep_files"), "⌕");
        assert_eq!(row_icon("spawn_agent"), "◆");
    }
}

#[cfg(test)]
mod v320_locale_render_tests {
    use super::*;
    use crate::tui::app::TodoItem;
    use close_cli::i18n::Lang;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app_with(lang: Lang) -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        let mut a = App::new(tx, ev, crate::style::Style::detect());
        a.lang = lang;
        a.todos = vec![TodoItem { content: "step one".into(), status: "pending".into() }];
        a
    }

    fn frame(app: &mut App) -> String {
        let (w, h) = (90u16, 24u16);
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_app(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| {
                let mut line = String::new();
                let mut skip = false;
                for x in 0..w {
                    if skip {
                        skip = false;
                        continue;
                    }
                    let sym = buf[(x, y)].symbol();
                    line.push_str(sym);
                    if crate::style::display_width(sym) >= 2 {
                        skip = true;
                    }
                }
                line.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn tui_chrome_and_plan_strip_are_english_for_every_language() {
        // v5.0.0: the terminal is English-only. Every Lang handle must render
        // the same English plan chrome and never a CJK glyph.
        for lang in Lang::ALL {
            let mut a = app_with(lang);
            let text = frame(&mut a);
            assert!(text.contains("Task list"), "{:?}: task list label missing:\n{text}", lang);
            assert!(
                text.contains("Enter/e to expand"),
                "{:?}: expand hint missing:\n{text}",
                lang
            );
            assert!(
                !text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{:?}: frame leaked CJK:\n{text}",
                lang
            );
        }
    }

    #[test]
    fn receipts_are_english_for_every_language() {
        // v5.0.0: every locale handle resolves to the English receipt.
        let calls = [("read_file", 10u64), ("run_shell", 20)];
        for lang in Lang::ALL {
            assert_eq!(
                receipt_for_lang(lang, &calls),
                "viewed 1 files, ran 1 commands",
                "{:?}",
                lang
            );
            assert_eq!(turn_receipt_text_lang(lang, 1_200), "1s total", "{:?}", lang);
            assert_eq!(turn_receipt_text_lang(lang, 475_000), "7m 55s total", "{:?}", lang);
        }
    }

    // v4.3.0: the terminal shows the model's chain of thought, streamed into
    // its own dim block above the answer (previously reasoning deltas were
    // dropped at the worker boundary and only the answer appeared).
    #[test]
    fn reasoning_streams_in_a_distinct_block_above_the_answer() {
        let mut a = app_with(Lang::En);
        a.apply_event(crate::tui::app::AgentEvent::ReasoningDelta(
            "weigh the options".into(),
        ));
        a.apply_event(crate::tui::app::AgentEvent::ReasoningDelta(
            " carefully".into(),
        ));
        a.apply_event(crate::tui::app::AgentEvent::Delta("Final answer".into()));
        let text = frame(&mut a);
        let rows: Vec<&str> = text.lines().collect();
        assert!(text.contains("Thinking"), "thinking header missing:\n{text}");
        assert!(
            text.contains("weigh the options carefully"),
            "reasoning text missing:\n{text}"
        );
        assert!(text.contains("Final answer"), "answer missing:\n{text}");
        let think_line = rows
            .iter()
            .position(|l| l.contains("weigh the options"))
            .expect("reasoning line");
        let answer_line = rows
            .iter()
            .position(|l| l.contains("Final answer"))
            .expect("answer line");
        assert!(
            think_line < answer_line,
            "thinking must sit above the answer:\n{text}"
        );
        assert!(
            text.contains("∴"),
            "reasoning carries its own distinct prefix:\n{text}"
        );
    }
}


#[cfg(test)]
mod v431_order_width_tests {
    use super::*;
    use crate::tui::app::AgentEvent;
    use close_cli::i18n::Lang;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app() -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_t, ev) = std::sync::mpsc::channel();
        let mut a = App::new(tx, ev, crate::style::Style::resolve(false));
        a.lang = Lang::En;
        a
    }

    fn frame_of(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_app(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| {
                let mut line = String::new();
                let mut skip = false;
                for x in 0..w {
                    if skip {
                        skip = false;
                        continue;
                    }
                    let sym = buf[(x, y)].symbol();
                    line.push_str(sym);
                    if crate::style::display_width(sym) >= 2 {
                        skip = true;
                    }
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    fn long_args() -> String {
        serde_json::json!({
            "command": "python3 -c \"import sys,json; data = json.load(open('/tmp/bili_schema.json')); print(data['data']['week']['stat']['play']); print(data['data']['week']['stat']['fans']); print(data['data']['week']['stat']['like']); print(data['data']['week']['stat']['share'])\" && echo TAIL_MARKER_END",
            "description": "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega one two three four five six seven eight nine ten eleven twelve thirteen END_OF_DESC"
        })
        .to_string()
    }

    #[test]
    fn reasoning_follows_each_tool_call_in_order() {
        let mut a = app();
        a.receipt_expanded = true;
        a.apply_event(AgentEvent::ReasoningDelta("plan first step".into()));
        a.apply_event(AgentEvent::ToolCall(
            "run_shell".into(),
            r#"{"command":"echo one"}"#.into(),
            true,
            5,
            None,
        ));
        a.apply_event(AgentEvent::ReasoningDelta("now inspect file".into()));
        a.apply_event(AgentEvent::ToolCall(
            "read_file".into(),
            r#"{"path":"alpha.txt"}"#.into(),
            true,
            5,
            None,
        ));
        a.apply_event(AgentEvent::ReasoningDelta("final thought".into()));
        a.apply_event(AgentEvent::Delta("the final answer".into()));
        a.apply_event(AgentEvent::Done {
            answer: "the final answer".into(),
            steps: 2,
            tool_calls: 2,
            duration_ms: 10,
        });
        let f = frame_of(&mut a, 120, 40);
        let pos = |needle: &str| {
            f.iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle:?}: {f:?}"))
        };
        let t1 = pos("plan first step");
        let tool1 = pos("echo one");
        let t2 = pos("now inspect file");
        let tool2 = pos("↳ Read file alpha.txt");
        let t3 = pos("final thought");
        let answer = pos("the final answer");
        // v5.1.0 (true arrival order): each contiguous thinking/tool run is
        // drawn where it happened, so prose, thinking and tool rows interleave
        // instead of every tool of the turn being hoisted above later text.
        let commands = pos("Commands · 1");
        let reads = pos("Reads · 1");
        assert!(t1 < commands && commands < tool1, "think then its command: {f:?}");
        assert!(tool1 < t2, "the next thought follows the first tool: {f:?}");
        assert!(t2 < reads && reads < tool2, "think then its read row: {f:?}");
        assert!(tool2 < t3, "the final thought follows the second tool: {f:?}");
        assert!(t3 < answer && tool2 < answer, "answer follows every block: {f:?}");
        assert_eq!(
            f.iter().filter(|l| l.contains("Thinking · 1")).count(),
            3,
            "one section heading per thinking run: {f:?}"
        );
        assert_eq!(
            f.iter().filter(|l| l.trim() == "Thinking").count(),
            3,
            "one Thinking label per reasoning segment: {f:?}"
        );
    }

    #[test]
    fn tool_row_ellipsis_moves_with_terminal_width() {
        let mut a = app();
        a.push_tool_for_test("run_shell", &long_args(), true, 10);
        let f60 = frame_of(&mut a, 60, 24);
        let f120 = frame_of(&mut a, 120, 24);
        let f200 = frame_of(&mut a, 200, 24);
        let row_of = |f: &[String]| {
            f.iter()
                .find(|l| l.contains("Ran "))
                .unwrap_or_else(|| panic!("no tool row: {f:?}"))
                .clone()
        };
        let (r60, r120, r200) = (row_of(&f60), row_of(&f120), row_of(&f200));
        for (row, w) in [(&r60, 60usize), (&r120, 120), (&r200, 200)] {
            assert!(
                crate::style::display_width(row) <= w,
                "row wider than terminal {w}: {row:?} = {}",
                crate::style::display_width(row)
            );
            assert!(row.ends_with('…'), "long row must be cut with an ellipsis: {row:?}");
        }
        assert!(
            crate::style::display_width(&r200) > crate::style::display_width(&r120),
            "wider terminal must show more: {r200:?} vs {r120:?}"
        );
        assert!(
            crate::style::display_width(&r120) > crate::style::display_width(&r60),
            "120 cols must show more than 60: {r120:?} vs {r60:?}"
        );
        // The payload line under the row expands with the window as well.
        let payload_of = |f: &[String]| {
            f.iter()
                .find(|l| l.contains("description: "))
                .unwrap_or_else(|| panic!("no payload: {f:?}"))
                .clone()
        };
        let p60 = payload_of(&f60);
        let p200 = payload_of(&f200);
        assert!(crate::style::display_width(&p60) <= 60, "{p60:?}");
        assert!(crate::style::display_width(&p200) <= 200, "{p200:?}");
        assert!(
            crate::style::display_width(&p200) > crate::style::display_width(&p60),
            "wide payload shows more: {p200:?} vs {p60:?}"
        );
        assert!(p200.contains("omega"), "wide payload shows the tail: {p200:?}");
        assert!(!p60.contains("omega"), "narrow payload cuts earlier: {p60:?}");
    }

    #[test]
    fn resize_reflows_with_the_new_width() {
        let mut a = app();
        a.push_tool_for_test("run_shell", &long_args(), true, 10);
        // A real TestBackend terminal resized between draws (the event loop
        // reacts to crossterm's Resize by redrawing at the new frame area).
        let mut t = Terminal::new(TestBackend::new(60, 24)).unwrap();
        t.draw(|f| render_app(f, &mut a)).unwrap();
        let narrow = {
            let buf = t.backend().buffer();
            (0..24u16)
                .map(|y| (0..60u16).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .find(|l| l.contains("Ran "))
                .unwrap()
        };
        t.backend_mut().resize(180, 24);
        a.on_resize(180, 24);
        t.draw(|f| render_app(f, &mut a)).unwrap();
        let wide = {
            let buf = t.backend().buffer();
            (0..24u16)
                .map(|y| (0..180u16).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .find(|l| l.contains("Ran "))
                .unwrap()
        };
        assert_eq!(a.term_size, (180, 24));
        assert!(
            crate::style::display_width(wide.trim_end())
                > crate::style::display_width(narrow.trim_end()) + 40,
            "resize must reflow the row wider: {narrow:?} -> {wide:?}"
        );
        assert!(
            crate::style::display_width(wide.trim_end()) <= 180,
            "resized row fits the new width: {wide:?}"
        );
    }

    #[test]
    fn wide_character_tool_rows_fit_the_frame() {
        let mut a = app();
        let args = serde_json::json!({ "command": "\u{56de}\u{663e}\u{6a21}\u{578b}\u{540d}\u{79f0}\u{6d4b}\u{8bd5}\u{547d}\u{4ee4}\u{53c2}\u{6570}\u{1f600}\u{1f600} \u{7ed3}\u{5c3e}\u{5185}\u{5bb9}" }).to_string();
        a.push_tool_for_test("run_shell", &args, true, 10);
        for w in [36u16, 48, 80] {
            let f = frame_of(&mut a, w, 20);
            let row = f
                .iter()
                .find(|l| l.contains("Ran "))
                .unwrap_or_else(|| panic!("no row at {w}: {f:?}"));
            assert!(
                crate::style::display_width(row) <= w as usize,
                "wide-char row overflows {w}: {row:?} = {}",
                crate::style::display_width(row)
            );
        }
    }
}

