//! W5 / K-10 / R17-A: end-to-end acceptance scenarios for the terminal UI.
//!
//! Every test here drives the application the way a person does: it builds a
//! real App, feeds it crossterm key events, then renders the frame into a
//! TestBackend and asserts on the text a user would read. No test asserts an
//! internal field alone; a field, where it appears, is the second half of a
//! sentence whose first half is on screen.
//!
//! ## What is actually reachable
//!
//! The terminal has four overlays and one inline search, and nothing else:
//!
//!   * `?` help, `s` conversations, `,` settings — centred panels drawn OVER
//!     the conversation (`render_app` draws the normal screen first, then the
//!     overlay), so opening and closing one must not reflow the transcript;
//!   * `/` filter — an inline query on the footer's status row that narrows
//!     the transcript, `esc` clears it;
//!   * the approval card and the `ask_user` card, which take the keyboard
//!     because a thread is parked on them.
//!
//! There is no "preview" panel and no view/tab stack. v3.0 R12-E left a
//! `ViewStack` model in `panels.rs` with five unit tests (four behaviours and
//! the template check) but no key and no renderer; R17-A deleted it and those
//! five tests instead of pretending it was a feature, and
//! `the_dead_view_stack_is_gone_from_the_source` keeps it gone.
//!
//! ## B6-2, restated as overlays (R17-A)
//!
//! The old wording described switching panels and restoring a per-view scroll,
//! which no key ever did. The reachable promise is:
//!
//!   1. opening a floating panel and closing it leaves the history and the
//!      scroll position exactly as they were (scenario 1);
//!   2. `esc` returns to the identical frame — no reflow of the whole screen
//!      (scenario 2);
//!   3. an empty list says so in words and never draws a cursor on nothing
//!      (scenario 3).
//!
//! The eight scenarios below therefore use only gestures the shipped binary
//! answers.
//!
//! ## Why the source is included by path
//!
//! close-cli's TUI lives in the binary crate: src/tui is declared in main.rs,
//! not in lib.rs, so "use close_cli::tui" does not exist. Rather than move the
//! whole front end into the library (which would drag style, parity, term_probe
//! and log_sink with it), this test compiles the same files the shipped binary
//! compiles into the test crate. There is no copy of the code and no stub:
//! #[path] points at the real modules.
//!
//! ## Frames
//!
//! Each scenario writes the exact 100x30 frame it asserted on to
//! std::env::temp_dir()/close-tui-scenarios/<name>.txt (portable: no hardcoded
//! /tmp), and every frame assertion prints the
//! whole screen when it fails. A reader can therefore see what the screen said
//! without running the binary.

#[path = "../src/style.rs"]
mod style;
#[path = "../src/term_probe.rs"]
mod term_probe;
#[path = "../src/parity.rs"]
mod parity;
#[path = "../src/log_sink.rs"]
mod log_sink;
#[path = "../src/tui/mod.rs"]
mod tui;

use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

use close_core::approval::{ApprovalView, Decision};
use close_core::tool::Tool;
use close_core::tools::write_file::WriteFileTool;

use tui::app::{AgentEvent, App, Mode};
use tui::render::render_app;
use tui::store::Store;
use tui::UserInput;

const W: u16 = 100;
const H: u16 = 30;

/// A real App plus the two ends of the worker channel.
struct Harness {
    app: App,
    /// What the UI sent the agent worker (UserInput::Say, Resume, ...).
    sent: Receiver<UserInput>,
    /// What the worker sent back (AgentEvent), drained by pump.
    events: Sender<AgentEvent>,
}

fn harness() -> Harness {
    let (to_agent, sent) = channel::<UserInput>();
    let (events, from_agent) = channel::<AgentEvent>();
    Harness {
        app: App::new(to_agent, from_agent, style::Style::detect()),
        sent,
        events,
    }
}

impl Harness {
    /// Deliver events the way the event loop does, through the channel.
    fn pump(&mut self) {
        self.app.drain_events();
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, c: char) {
    app.handle_key(key(KeyCode::Char(c)));
}

fn press_code(app: &mut App, code: KeyCode) {
    app.handle_key(key(code));
}

fn press_ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

/// Render the app into a 100x30 terminal and return the text of every row.
///
/// Two-column glyphs (CJK, the spinner) occupy two cells; the buffer repeats the
/// symbol in the second one, so it is skipped exactly like render.rs does.
fn frame(app: &mut App) -> Vec<String> {
    frame_sized(app, W, H)
}

fn frame_sized(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(w, h)).expect("test terminal");
    t.draw(|f| render_app(f, app)).expect("draw");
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
                if style::display_width(sym) >= 2 {
                    skip = true;
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

/// Every CELL of the rendered screen, trailing blanks included.
///
/// `frame` trims, which is right for "is this sentence on screen" and wrong for
/// "did the layout move": a row that lost its last three columns would still
/// compare equal after a trim. `esc` must restore the screen exactly, so that
/// scenario compares this grid instead.
fn grid(app: &mut App) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(W, H)).expect("test terminal");
    t.draw(|f| render_app(f, app)).expect("draw");
    let buf = t.backend().buffer();
    (0..H)
        .map(|y| {
            (0..W)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

fn screen(f: &[String]) -> String {
    f.join("\n")
}

/// The transcript pane only: everything between the brand row and the composer.
///
/// The footer is deliberately excluded — opening a panel legitimately writes a
/// status line there, and the conversation is what must not move.
fn transcript(f: &[String]) -> Vec<String> {
    let start = f
        .iter()
        .position(|l| l.contains(">_ Close Agent"))
        .map(|i| i + 1)
        .unwrap_or(0);
    let end = f
        .iter()
        .position(|l| l.contains("press i to type"))
        .unwrap_or(f.len());
    f[start..end].to_vec()
}

/// The rows of the conversations overlay only: its header through its key
/// legend. A status line below the footer may legitimately mention a deleted
/// title ("Deleted 'session B'"), and that is not a row of the list.
fn overlay_rows(f: &[String]) -> Vec<String> {
    let start = f
        .iter()
        .position(|l| l.contains("Conversations"))
        .unwrap_or(0);
    let end = f
        .iter()
        .position(|l| l.contains("Enter open · n new"))
        .unwrap_or(f.len());
    f[start..end].to_vec()
}

/// Persist the frame so the assertion has a human-readable companion.
fn snapshot(name: &str, f: &[String]) {
    let dir = std::env::temp_dir().join("close-tui-scenarios");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{name}.txt"));
    std::fs::write(&path, screen(f)).expect("write the frame snapshot");
}

fn must_contain(f: &[String], needle: &str) {
    assert!(
        f.iter().any(|l| l.contains(needle)),
        "the screen never says {needle:?}:\n{}\n",
        screen(f)
    );
}

fn must_not_contain(f: &[String], needle: &str) {
    assert!(
        !f.iter().any(|l| l.contains(needle)),
        "the screen still says {needle:?}:\n{}\n",
        screen(f)
    );
}

/// A conversation with N assistant replies, produced through the real event
/// path (Delta + Done), not by poking the vectors.
fn seed_turns(h: &mut Harness, turns: usize) {
    for i in 0..turns {
        h.events
            .send(AgentEvent::Delta(format!("\u{7b2c} {i} \u{6761}\u{56de}\u{590d}\u{ff1a}\u{8fd9}\u{91cc}\u{662f}\u{6a21}\u{578b}\u{8bf4}\u{7684}\u{8bdd}")))
            .expect("event channel");
        h.events
            .send(AgentEvent::Done {
                answer: String::new(),
                steps: 1,
                tool_calls: 0,
                duration_ms: 10,
            })
            .expect("event channel");
    }
    h.pump();
}

fn temp_store(dir: &tempfile::TempDir) -> Store {
    Store::open_at(&dir.path().join("sessions.db")).expect("open a throwaway session database")
}

/// Scroll up four rows and prove the window really left the tail.
fn scroll_away_from_the_tail(h: &mut Harness) -> Vec<String> {
    let tail = frame(&mut h.app);
    let tail_rows = transcript(&tail);
    for _ in 0..4 {
        press_code(&mut h.app, KeyCode::Char('k')); // up, toward older
    }
    let before = frame(&mut h.app);
    assert_ne!(
        transcript(&before),
        tail_rows,
        "the test must scroll away from the tail, or it proves nothing:\n{}\n",
        screen(&before)
    );
    before
}

// ---------------------------------------------------------------- scenarios

/// 1. Open a floating panel, close it: the conversation and its scroll position
///    are exactly what they were.
///
/// The four gestures are the overlays the binary actually answers: help (`?`),
/// the inline search (`/`), settings (`,`) and conversations (`s`). The
/// search half also proves the query really narrowed the transcript while it was
/// open — otherwise "unchanged" could hold for a filter that never applied.
#[test]
fn opening_and_closing_an_overlay_keeps_the_history_and_the_scroll() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = harness();
    h.app.attach_store(temp_store(&dir));
    {
        let store = h.app.store.as_ref().expect("store");
        for title in ["\u{4f1a}\u{8bdd}\u{7532}", "\u{4f1a}\u{8bdd}\u{4e59}"] {
            store.create(title).expect("create");
        }
    }
    seed_turns(&mut h, 14);
    let before = scroll_away_from_the_tail(&mut h);
    let before_rows = transcript(&before);
    let history_rows = h.app.messages.len() + h.app.tool_log.len();
    let scroll = h.app.chat_scroll;

    // --- help -------------------------------------------------------------
    press(&mut h.app, '?');
    assert_eq!(h.app.mode, Mode::Help);
    must_contain(&frame(&mut h.app), "Keys");
    press_code(&mut h.app, KeyCode::Esc);
    assert_eq!(h.app.mode, Mode::Normal, "esc leaves help");

    // --- inline search ----------------------------------------------------
    press(&mut h.app, '/');
    assert_eq!(h.app.mode, Mode::Filter);
    for c in "\u{7b2c} 4".chars() {
        press(&mut h.app, c);
    }
    let narrowed = frame(&mut h.app);
    must_contain(&narrowed, "\u{7b2c} 4 \u{6761}\u{56de}\u{590d}");
    must_not_contain(&narrowed, "\u{7b2c} 1 \u{6761}\u{56de}\u{590d}");
    press_code(&mut h.app, KeyCode::Esc);
    assert_eq!(h.app.mode, Mode::Normal);
    assert!(h.app.filter.is_empty(), "esc drops the query");

    // --- settings ---------------------------------------------------------
    press(&mut h.app, ',');
    assert_eq!(h.app.mode, Mode::Settings);
    must_contain(&frame(&mut h.app), "Settings");
    press_code(&mut h.app, KeyCode::Esc);
    assert_eq!(h.app.mode, Mode::Normal);

    // --- conversations ----------------------------------------------------
    press(&mut h.app, 's');
    assert_eq!(h.app.mode, Mode::Sessions);
    must_contain(&frame(&mut h.app), "\u{4f1a}\u{8bdd}\u{7532}");
    must_contain(&frame(&mut h.app), "Conversations");
    press_code(&mut h.app, KeyCode::Esc);
    assert_eq!(h.app.mode, Mode::Normal);

    let after = frame(&mut h.app);
    assert_eq!(
        transcript(&after),
        before_rows,
        "coming back from an overlay must restore the same window:\n{}\n",
        screen(&after)
    );
    assert_eq!(
        h.app.messages.len() + h.app.tool_log.len(),
        history_rows,
        "an overlay must not add or drop a history row"
    );
    assert_eq!(h.app.chat_scroll, scroll, "the scroll position must survive");
    snapshot("01-overlay-close", &after);
}

/// 2. Esc closes an overlay and the screen goes back to the exact frame it was,
///    cell for cell — no reflow, no ghost line, no shifted column.
///
/// This is stricter than scenario 1 on purpose: it compares the whole 100x30
/// cell grid (trailing blanks included) before the overlay and after `esc`.
/// A layout that re-centred, a stale frame not cleared, or one column of drift
/// fails here even when every sentence is still on screen.
#[test]
fn esc_closes_an_overlay_without_reflowing_the_screen() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = harness();
    h.app.attach_store(temp_store(&dir));
    {
        let store = h.app.store.as_ref().expect("store");
        // Two rows, so opening the list cannot legitimately write a status line
        // ("No conversations yet ...") that the pre-overlay frame did not have.
        store.create("\u{4f1a}\u{8bdd}\u{7532}").expect("create");
        store.create("\u{4f1a}\u{8bdd}\u{4e59}").expect("create");
    }
    seed_turns(&mut h, 12);
    scroll_away_from_the_tail(&mut h);

    let before = grid(&mut h.app);

    for (k, title) in [('?', "Keys"), (',', "Settings"), ('s', "Conversations")] {
        press(&mut h.app, k);
        let covered = frame(&mut h.app);
        must_contain(&covered, title);
        assert_ne!(grid(&mut h.app), before, "the overlay must really cover the screen");
        press_code(&mut h.app, KeyCode::Esc);
        assert_eq!(h.app.mode, Mode::Normal);
        assert_eq!(
            grid(&mut h.app),
            before,
            "esc after {k:?} must restore the identical frame:\n{}\n",
            screen(&frame(&mut h.app))
        );
    }

    // The filter owns the footer while it is open; esc must give it back.
    press(&mut h.app, '/');
    press(&mut h.app, 'x');
    assert_ne!(grid(&mut h.app), before, "a query must change what is drawn");
    press_code(&mut h.app, KeyCode::Esc);
    assert_eq!(grid(&mut h.app), before, "esc must restore the footer too");

    let after = frame(&mut h.app);
    snapshot("02-esc-no-reflow", &after);
}

/// 3. An empty list is a state with a sentence, not a cursor on nothing.
///
/// The old screen said `1/0` — "the first of zero conversations" — because the
/// cursor was clamped up by the same expression that keeps it inside a full
/// list. Both halves are pinned: the explanation is on screen AND the impossible
/// counter is not.
#[test]
fn an_empty_session_list_explains_itself_and_never_shows_1_over_0() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut h = harness();
    h.app.attach_store(temp_store(&dir));

    press(&mut h.app, 's');
    assert_eq!(h.app.mode, Mode::Sessions);
    let empty = frame(&mut h.app);
    must_contain(&empty, "Conversations");
    must_contain(&empty, "no conversations yet");
    must_contain(&empty, "0/0");
    must_contain(&empty, "n new");
    must_contain(&empty, "Esc close");
    must_not_contain(&empty, "1/0");
    assert!(
        !overlay_rows(&empty)
            .iter()
            .any(|l| l.trim_start().starts_with("› ")),
        "there is no row, so there must be no cursor:\n{}\n",
        screen(&empty)
    );
    snapshot("03-empty-list", &empty);
}

/// 4. A tool row is one sentence from the shared table, with the command text,
///    the file name and the line range on it.
///
/// The expected string is produced by close_cli::tool_row::tool_row_text — the
/// exact function close-gui/tests/v300_tool_line_cli.rs compares against the
/// browser — and then found in the rendered frame. The verb is asserted to come
/// from close-core/data/tool-text.json, so a row that invented its own English
/// verb ("read_file app.js") fails even if it looks plausible.
#[test]
fn tool_rows_use_the_shared_verbs_and_carry_command_path_and_range() {
    let mut h = harness();

    // The GUI's own fixture case, verbatim from v300_tool_line_cli.rs.
    let read_args = r#"{"path":"/Users/x/app.js","offset":12,"limit":29}"#;
    let read_row = close_cli::tool_row::tool_row_text("read_file", read_args, true, None);
    assert_eq!(
        read_row, "Read file app.js lines 12–40",
        "offset 12 + limit 29 must read as the range 12-40"
    );
    assert!(
        close_core::tool_text::table()
            .template("en", "line.read.range")
            .is_some_and(|t| t.starts_with("Read file")),
        "the verb must live in the shared table, not in the TUI"
    );

    let run_args = r#"{"command":"cargo test -p close-core"}"#;
    let run_row = close_cli::tool_row::tool_row_text("run_shell", run_args, true, None);
    assert_eq!(run_row, "Ran cargo test -p close-core");

    // Two calls in a row fold into one receipt; space is the advertised unfold.
    h.events
        .send(AgentEvent::ToolCall("read_file".into(), read_args.into(), true, 1200, None))
        .expect("event channel");
    h.events
        .send(AgentEvent::ToolCall("run_shell".into(), run_args.into(), true, 3400, None))
        .expect("event channel");
    h.pump();

    let folded = frame(&mut h.app);
    must_contain(&folded, "Read 1 file");
    must_contain(&folded, "Ran 1 command");
    must_contain(&folded, "e expand");

    press(&mut h.app, ' ');
    let rows = frame(&mut h.app);
    must_contain(&rows, &read_row);
    must_contain(&rows, &run_row);
    // The path/range really is on the row, not merely in the model.
    must_contain(&rows, "Read file app.js lines 12–40");
    must_contain(&rows, "cargo test -p close-core");
    must_not_contain(&rows, "read_file app.js");
    snapshot("04-tool-rows", &rows);
}

/// A high-risk call waiting for a decision.
fn card(tool: &str, summary: &str) -> ApprovalView {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    ApprovalView {
        approval_id: close_core::approval::new_id(),
        task_id: "task-1".into(),
        session_id: "session-1".into(),
        tool_call_id: "call-1".into(),
        tool: tool.into(),
        args_json: r#"{"path":"/etc/hosts","content":"x"}"#.into(),
        args_summary: summary.into(),
        preview: close_core::confirm::ConfirmPreview::default(),
        risk_class: Some("write".into()),
        risk_explanation: close_core::safety::risk_explanation("write").to_string(),
        expires_at: now + 600,
        expires_at_iso: "".into(),
    }
}

/// Ask the UI for a decision the way the agent does: a router hands the card to
/// this thread and the calling thread parks in approval::wait.
fn raise_card(view: ApprovalView) -> (ApprovalView, std::thread::JoinHandle<Decision>) {
    let (tx, rx) = channel::<ApprovalView>();
    let waiter = std::thread::spawn(move || {
        let router: close_core::approval::ApprovalRouter =
            std::sync::Arc::new(move |v: &ApprovalView| {
                let _ = tx.send(v.clone());
            });
        close_core::approval::with_router(Some(router), || {
            close_core::approval::request(view, Duration::from_secs(5), None)
        })
    });
    let shown = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the card must reach the UI within 2s");
    (shown, waiter)
}

/// 5. Approval: both decisions are reachable from the keyboard, and a refusal
///    leaves an explicit receipt on the status row.
///
/// The blocked caller is real: approval::request parks a thread on a channel,
/// exactly as the tool thread does, and the test asserts the decision that
/// thread received. The receipt is the product's own sentence for a denial
/// ("Denied · the model has been told", the same string the app's i18n uses), not the name of
/// a Rust enum — `Deny` must not appear anywhere on the screen.
#[test]
fn approval_is_keyboard_selectable_and_a_denial_reads_as_a_sentence() {
    let mut h = harness();

    // ---- deny with n ----
    let (shown, waiter) = raise_card(card("write_file", "\u{5199}\u{5165} /etc/hosts\u{ff08}\u{8986}\u{76d6}\u{ff09}"));
    h.app.apply_event(AgentEvent::Approval(Box::new(shown)));
    assert_eq!(h.app.mode, Mode::Approval);
    let asked = frame(&mut h.app);
    must_contain(&asked, "Approval needed");
    must_contain(&asked, "write_file");
    // v5.3.1 (T07): the card now advertises the remembered choice too.
    must_contain(&asked, "Enter/y approve");
    must_contain(&asked, "n/Esc deny");

    press(&mut h.app, 'n');
    let decision = waiter.join().expect("the waiting call returns");
    assert_eq!(decision, Decision::Deny, "n must reach the blocked caller");
    assert_eq!(h.app.mode, Mode::Normal, "the card must release the keyboard");
    let refused = frame(&mut h.app);
    must_contain(&refused, "Denied · the model has been told");
    must_not_contain(&refused, "Deny");
    assert!(
        refused
            .iter()
            .any(|l| l.trim_start().starts_with("Denied · the model has been told")),
        "the receipt must be its own line, not buried in other text:\n{}\n",
        screen(&refused)
    );
    snapshot("05-approval-denied", &refused);

    // ---- approve with y ----
    let (shown, waiter) = raise_card(card("write_file", "\u{5199}\u{5165} /etc/hosts\u{ff08}\u{8986}\u{76d6}\u{ff09}"));
    h.app.apply_event(AgentEvent::Approval(Box::new(shown)));
    press(&mut h.app, 'y');
    assert_eq!(waiter.join().expect("waiter"), Decision::Approve);
    let allowed = frame(&mut h.app);
    must_contain(&allowed, "Allowed — running…");
}

/// 5b. `esc` on the card is a denial, and the model is told so.
///
/// The card advertises `y approve · n deny`; `esc` is the third way out every
/// user tries, and it must resolve the parked thread rather than merely hide the
/// card. The receipt is the same sentence a denial gets, because it IS one.
#[test]
fn escape_on_an_approval_card_denies_and_tells_the_model() {
    let mut h = harness();
    let (shown, waiter) = raise_card(card("run_shell", "\u{6267}\u{884c} rm -rf /tmp/close-r17"));
    h.app.apply_event(AgentEvent::Approval(Box::new(shown)));
    assert_eq!(h.app.mode, Mode::Approval);
    press_code(&mut h.app, KeyCode::Esc);
    assert_eq!(
        waiter.join().expect("the waiting call returns"),
        Decision::Deny,
        "esc must answer the parked thread, not just close the card"
    );
    assert_eq!(h.app.mode, Mode::Normal);
    let after = frame(&mut h.app);
    must_contain(&after, "Denied · the model has been told");
    must_not_contain(&after, "Approval needed");
}

/// 6. Ctrl-C cancels the running turn and STAYS on screen; a second Ctrl-C
/// quits. v3.1.1 (F-G3-02) aligned the terminal with the GUI Stop instead of
/// exiting the whole app on the first press.
#[test]
fn ctrl_c_cancels_the_running_turn_and_a_second_press_quits() {
    let mut h = harness();
    h.events.send(AgentEvent::Thinking).expect("event");
    h.events
        .send(AgentEvent::Delta("\u{6b63}\u{5728}\u{5199}\u{6587}\u{4ef6}\u{2026}".into()))
        .expect("event");
    h.pump();
    let busy = frame(&mut h.app);
    assert!(
        busy
            .iter()
            .any(|l| l.contains("Responding") || l.contains("Working")),
        "there must be a turn running for an interrupt to mean anything:\n{}\n",
        screen(&busy)
    );

    press_ctrl(&mut h.app, 'c');

    assert_eq!(h.app.mode, Mode::Normal, "first ctrl-c cancels, it does not quit");
    assert!(
        h.app.cancel_flag.load(std::sync::atomic::Ordering::SeqCst),
        "the worker's cooperative cancel token must be set"
    );
    assert!(h.app.ask.is_none(), "no question may be left blocking the agent");
    assert!(h.app.approval.is_none(), "no approval may be left pending");
    assert_eq!(h.app.status, "Stopped", "the product's word for a stopped task");

    // The worker reports the cooperative cancel; the row says it was stopped
    // and the screen is ready for another turn.
    h.events
        .send(AgentEvent::Cancelled { answer: String::new() })
        .expect("event");
    h.pump();
    assert_eq!(h.app.mode, Mode::Normal);
    assert!(
        !h.app.cancel_flag.load(std::sync::atomic::Ordering::SeqCst),
        "the cancel token is cleared once the turn settled"
    );
    let final_frame = frame(&mut h.app);
    must_contain(&final_frame, "Stopped");
    must_not_contain(&final_frame, "\u{5df2}\u{505c}\u{6b62}");
    snapshot("06-interrupt", &final_frame);

    press_ctrl(&mut h.app, 'c');
    assert_eq!(h.app.mode, Mode::Quit, "a second ctrl-c quits the app");
}

/// 7. A write outside the workspace is refused, with an error a person can read.
///
/// The refusal is produced by the real tool (WriteFileTool::run under the
/// process's sandbox policy), not by a mock: the file must not exist afterwards,
/// and the message must name the operation, the target and the rule. The TUI's
/// half is then driven through the same events the agent emits: a failed tool
/// row plus a system row carrying the reason.
#[test]
fn a_write_outside_the_workspace_is_refused_with_a_readable_reason() {
    // The sandbox tier is process-global; hold the shared test lock so the
    // embedded tui unit tests that set the same mode cannot interleave.
    let _lock = tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut h = harness();
    let previous = close_core::sandbox::mode().as_str().to_string();
    close_core::sandbox::set_mode("workspace");

    // Outside the workspace (the crate dir) and outside the temp dir. /System is
    // SIP-protected, so even a broken gate cannot leave a file behind here.
    let outside = std::path::PathBuf::from(format!(
        "/System/close-tui-scenario-{}.txt",
        std::process::id()
    ));
    assert!(!outside.exists(), "the target must not exist before the call");

    let args = serde_json::json!({
        "path": outside.to_string_lossy(),
        "content": "this must never be written",
    });
    let refusal = match WriteFileTool.run(args.clone()) {
        Ok(out) => panic!("a write outside the workspace was allowed: {out}"),
        Err(e) => format!("{e}"),
    };
    close_core::sandbox::set_mode(&previous);

    assert!(!outside.exists(), "a refused write must leave no file behind");
    assert!(refusal.contains("sandbox: write to"), "{refusal}");
    assert!(refusal.contains(&outside.display().to_string()), "{refusal}");
    assert!(refusal.contains("denied"), "{refusal}");
    assert!(
        refusal.contains("workspace mode writes only under"),
        "{refusal}"
    );

    // What the user sees: the failed row (path + "failed") and the reason, verbatim.
    h.events
        .send(AgentEvent::ToolCall("write_file".into(), args.to_string(), false, 3, None))
        .expect("event");
    h.events
        .send(AgentEvent::Error(refusal.clone()))
        .expect("event");
    h.pump();

    let f = frame(&mut h.app);
    let name = outside.file_name().unwrap().to_string_lossy().to_string();
    must_contain(&f, &name);
    must_contain(&f, "failed");
    must_contain(&f, "sandbox: write to");
    must_contain(&f, "workspace mode writes only under");
    must_contain(&f, "✗ ");
    snapshot("07-permission-denied", &f);
}

/// 8. Quitting is clean — and "clean" here means five checkable things:
///
///  1. one q puts the app in Mode::Quit (the loop's exit condition);
///  2. nothing is left parked or open: no question card, no approval card, no
///     overlay — the screen after q is the plain screen;
///  3. dropping the App disconnects the worker channel, so a worker blocked in
///     recv() — the real loop's shape — actually returns;
///  4. the turn is already durable: the same database reopened from scratch shows
///     the user message and the answer, so no history lived only in memory;
///  5. the last frame still draws, showing the answer and the key legend, with no
///     overlay left behind.
#[test]
fn quitting_leaves_no_overlay_no_parked_card_and_a_durable_session() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = dir.path().join("sessions.db");
    let (mut app, sent) = {
        let h = harness();
        (h.app, h.sent)
    };
    app.attach_store(Store::open_at(&db).expect("store"));

    app.submit_with("\u{8bf7}\u{8bb0}\u{4e0b}\u{8fd9}\u{53e5}\u{8bdd}");
    app.apply_event(AgentEvent::Delta("\u{5df2}\u{7ecf}\u{8bb0}\u{4e0b}\u{4e86}\u{3002}".into()));
    app.apply_event(AgentEvent::Done {
        answer: String::new(),
        steps: 1,
        tool_calls: 0,
        duration_ms: 42,
    });
    let session = app.session_id.clone().expect("the turn created a session row");

    // The worker: consumes UserInput until the channel closes.
    let (worker_done, done) = channel::<()>();
    std::thread::spawn(move || {
        while sent.recv().is_ok() {}
        let _ = worker_done.send(());
    });

    press(&mut app, 'q');
    assert_eq!(app.mode, Mode::Quit, "q is the loop's exit condition");
    assert!(
        app.ask.is_none() && app.approval.is_none(),
        "nothing parked at exit"
    );

    let last = frame(&mut app);
    must_contain(&last, "\u{5df2}\u{7ecf}\u{8bb0}\u{4e0b}\u{4e86}\u{3002}");
    must_contain(&last, "s sessions");
    must_not_contain(&last, "Approval needed");
    must_not_contain(&last, "Conversations");
    snapshot("08-quit", &last);

    drop(app);
    done.recv_timeout(Duration::from_secs(2))
        .expect("the worker must not stay blocked on a channel the UI still owns");

    // Reopen from scratch: the conversation outlives the app.
    let reopened = Store::open_at(&db).expect("reopen");
    let rows = reopened.messages(&session);
    assert_eq!(rows.len(), 2, "the user turn and the answer are both stored");
    assert_eq!(rows[0].role, "user");
    assert_eq!(rows[0].content, "\u{8bf7}\u{8bb0}\u{4e0b}\u{8fd9}\u{53e5}\u{8bdd}");
    assert_eq!(rows[1].role, "assistant");
    assert_eq!(rows[1].content, "\u{5df2}\u{7ecf}\u{8bb0}\u{4e0b}\u{4e86}\u{3002}");
}

/// 9. The deleted view stack stays deleted.
///
/// R17-A removed `ViewStack` (and `VIEWS` / `VIEW_LABELS` / `EMPTY_STATE` /
/// `label_of`) from src/tui/panels.rs: nothing in app.rs or render.rs ever
/// referenced it, so a user could not open, switch or close a view and its
/// empty-state sentence was never drawn. This test is the source-level half of
/// the acceptance criterion `grep -rn ViewStack close-cli/src` — it fails if a
/// later change brings the dead model back.
#[test]
fn the_dead_view_stack_is_gone_from_the_source() {
    fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    assert!(!files.is_empty(), "the source tree must be readable at {}", root.display());
    let hits: Vec<String> = files
        .iter()
        .filter(|p| {
            std::fs::read_to_string(p)
                .map(|s| s.contains("ViewStack"))
                .unwrap_or(false)
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        hits.is_empty(),
        "ViewStack is dead code and must stay deleted; it reappeared in: {hits:?}"
    );
}
