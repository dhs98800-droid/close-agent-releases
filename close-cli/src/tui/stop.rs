//! v5.3.0 - one stop gesture for the terminal.
//!
//! Stopping is three things at once, and a stop that only does one of them
//! still burns tokens:
//!
//! 1. cancel the model call in flight (the agent's cancel token),
//! 2. kill the child processes that call started (the process registry),
//! 3. stop the Atelier mission behind the turn (the ledger).
//!
//! The third one was missing on the terminal side. The model-visible
//! `close_stop` tool stops the Close item's dispatched tasks, so an Atelier
//! mission kept forging contracts after the user pressed Stop. The mission
//! stop is built here on top of `close_core::atelier`, so the desktop app
//! can reuse the same call later without changing the ledger format.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use close_core::atelier;

/// The phrases a user types to mean "stop".
///
/// The Chinese entries are written as escapes so this file stays pure ASCII:
/// they are input the user types, never text the model or the screen shows.
const STOP_PHRASES: &[&str] = &[
    "stop",
    "stop it",
    "stop now",
    "stop the task",
    "stop the run",
    "stop the mission",
    "stop the current task",
    "stop everything",
    "please stop",
    "please stop the task",
    "cancel",
    "cancel it",
    "cancel the task",
    "cancel the run",
    "cancel the mission",
    "halt",
    "halt the task",
    "abort",
    "abort the task",
    "enough",
    "kill the task",
    "quit the task",
    "\u{505c}",
    "\u{505c}\u{4e0b}",
    "\u{505c}\u{4e00}\u{4e0b}",
    "\u{505c}\u{6b62}",
    "\u{505c}\u{6b62}\u{4efb}\u{52a1}",
    "\u{505c}\u{6b62}\u{5427}",
    "\u{522b}\u{505a}\u{4e86}",
    "\u{522b}\u{5e72}",
    "\u{522b}\u{8dd1}\u{4e86}",
    "\u{4e0d}\u{7528}\u{505a}\u{4e86}",
    "\u{53d6}\u{6d88}",
    "\u{53d6}\u{6d88}\u{4efb}\u{52a1}",
    "\u{4e2d}\u{6b62}",
];

/// Whether `msg` is a stop request instead of something to send to the model.
///
/// The match is EXACT: the whole message has to be one of the known phrases.
/// A message that merely contains one of them ("do not stop the build") is
/// ordinary conversation and still reaches the model.
pub fn is_stop_intent(msg: &str) -> bool {
    let normalized = normalize(msg);
    !normalized.is_empty() && STOP_PHRASES.contains(&normalized.as_str())
}

/// Lower-case the message, squeeze its spaces and drop trailing punctuation.
fn normalize(msg: &str) -> String {
    let mut squeezed = String::with_capacity(msg.len());
    let mut last_was_space = true;
    for ch in msg.trim().chars() {
        if ch.is_whitespace() {
            if !last_was_space {
                squeezed.push(' ');
            }
            last_was_space = true;
            continue;
        }
        last_was_space = false;
        squeezed.push(ch);
    }
    squeezed
        .trim_end()
        .trim_end_matches(['.', '!', '?', ',', ';'])
        .trim()
        .to_lowercase()
}

/// What one stop gesture did.
#[derive(Debug, Clone, Default)]
pub struct StopReport {
    /// A turn was in flight and got the cancel token.
    pub cancelled_turn: bool,
    /// The Atelier missions this gesture stopped.
    pub stopped_missions: Vec<String>,
    /// Why the mission could not be stopped, if that part failed.
    pub error: Option<String>,
    /// One line for the status bar.
    pub note: String,
}

/// Stop everything behind `session_id`.
///
/// `cancel` is the agent's cancel token when a turn is in flight. The
/// process registry flag is set as well: long-running tools poll it, and it
/// kills the children the turn started.
pub fn stop_all(
    session_id: &str,
    cancel: Option<&Arc<AtomicBool>>,
    reason: &str,
) -> StopReport {
    let mut report = StopReport::default();
    if let Some(flag) = cancel {
        flag.store(true, Ordering::SeqCst);
        report.cancelled_turn = true;
    }
    close_core::process_registry::cancel_and_kill_for_stop();
    match stop_atelier(session_id, reason) {
        Ok(ids) => report.stopped_missions = ids,
        Err(e) => report.error = Some(e),
    }
    report.note = note_for(&report);
    report
}

/// Stop the Atelier mission behind `session_id`, and only that mission.
///
/// The ledger is shared by every terminal, window and project, so a stop
/// gesture must never guess: a conversation that owns no mission (a plain
/// chat, an empty session id, another window's session) stops nothing in the
/// ledger. An earlier revision fell back to "the newest running mission",
/// which let Esc / Ctrl+C / a typed "stop" in an ordinary conversation kill
/// an unrelated Atelier run that was still spending tokens.
///
/// The match is exact: `mission_for_session` accepts the mission's lead
/// session and the contract sessions recorded in its run link, and nothing
/// else. When no mission is linked the result is an empty list, not an error.
pub fn stop_atelier(session_id: &str, reason: &str) -> Result<Vec<String>, String> {
    atelier::stop_session_mission(session_id, reason)
}

/// The status-bar line for a stop gesture.
fn note_for(report: &StopReport) -> String {
    let turn = if report.cancelled_turn {
        "the turn in flight was cancelled"
    } else {
        "no turn was running"
    };
    let mut note = match report.stopped_missions.len() {
        0 => format!("Stopped: {turn}; no Atelier mission was running"),
        1 => format!(
            "Stopped: {turn}; Atelier mission {} stopped",
            report.stopped_missions[0]
        ),
        n => format!("Stopped: {turn}; {n} Atelier missions stopped"),
    };
    if let Some(e) = &report.error {
        note.push_str(&format!("; the mission could not be stopped: {e}"));
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch home + data root, so the test never touches the real
    /// `~/.close-code` or the user's Atelier data.
    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("close-stop-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Restores both environment roots when the test ends.
    struct EnvGuard {
        prev_home: Option<std::ffi::OsString>,
        prev_data: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(home: &std::path::Path) -> Self {
            let prev_home = std::env::var_os("CLOSE_CODE_HOME");
            let prev_data = std::env::var_os("CLOSE_CODE_DATA_DIR");
            std::env::set_var("CLOSE_CODE_HOME", home);
            std::env::set_var("CLOSE_CODE_DATA_DIR", home.join("data"));
            Self { prev_home, prev_data }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.prev_home.take() {
                Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
                None => std::env::remove_var("CLOSE_CODE_HOME"),
            }
            match self.prev_data.take() {
                Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
                None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
            }
        }
    }

    /// A running Atelier mission whose run link names `sess-lead`.
    fn mission_fixture(tag: &str) -> String {
        let ws = std::env::temp_dir().join(format!("close-stop-ws-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        let spec = close_core::atelier::ContractSpec {
            id: "c1".into(),
            title: "Task c1".into(),
            trace_to_goal: "goal".into(),
            deliverable: "out.txt".into(),
            prompt: "do the work".into(),
            attempt_limit: 2,
            acceptance: close_core::atelier::Acceptance {
                checks: vec![close_core::atelier::Check {
                    command: "test -f out.txt".into(),
                    expect_exit: 0,
                    timeout_secs: 10,
                    stdout_contains: String::new(),
                }],
                before: "fail".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let (id, ledger, state) = close_core::atelier::commission(
            "goal",
            &ws,
            vec![spec],
            close_core::atelier::Budget::default(),
        )
        .expect("the mission must be commissioned");
        assert_eq!(state.status, "active");
        std::fs::write(
            ledger.dir.join("run.json"),
            r#"{"item_id":"item-1","lead_session":"sess-lead","cwd":"/tmp","sessions":{"c1":"sess-contract"}}"#,
        )
        .unwrap();
        id
    }

    /// v5.3.0: the stop gesture stops the Atelier mission of the conversation
    /// AND cancels the turn in flight.
    #[test]
    fn the_stop_gesture_stops_the_running_atelier_mission() {
        let _lock = crate::tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = temp_home("mission");
        let _guard = EnvGuard::set(&home);
        let mid = mission_fixture("mission");
        let flag = Arc::new(AtomicBool::new(false));

        let report = stop_all("sess-lead", Some(&flag), "stopped by the test");
        assert!(report.cancelled_turn, "the turn in flight is cancelled");
        assert!(flag.load(Ordering::SeqCst), "the cancel token is set");
        assert_eq!(report.stopped_missions, vec![mid.clone()]);
        assert!(report.note.contains("stopped"), "note: {}", report.note);

        let (_ledger, _records, state) = close_core::atelier::open_mission(&mid).unwrap();
        assert_eq!(state.status, "stopped", "the mission is stopped in the ledger");
        close_core::process_registry::reset_cancel();
    }

    /// v5.3.0 (P1-1): a stop from a conversation that owns no Atelier mission
    /// stops nothing in the ledger.
    ///
    /// The mission fixture is the newest running mission in the shared root,
    /// so this is exactly the case the removed "newest running mission"
    /// fallback got wrong: an ordinary chat pressing Esc / Ctrl+C / typing
    /// "stop" cancelled its own turn and then killed a mission belonging to
    /// another window or project. Only the turn and its children may stop.
    #[test]
    fn a_stop_from_an_unlinked_conversation_leaves_other_missions_running() {
        let _lock = crate::tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = temp_home("unlinked");
        let _guard = EnvGuard::set(&home);
        let mid = mission_fixture("unlinked");

        // 1. No session yet (a plain chat before the first turn is stored).
        let flag = Arc::new(AtomicBool::new(false));
        let report = stop_all("", Some(&flag), "stopped from the terminal");
        assert!(report.cancelled_turn, "the local turn is still cancelled");
        assert!(flag.load(Ordering::SeqCst), "the cancel token is set");
        assert!(
            report.stopped_missions.is_empty(),
            "an unlinked chat owns no mission: {:?}",
            report.stopped_missions
        );
        assert!(
            report.note.contains("no Atelier mission"),
            "the note must not claim a mission stopped: {}",
            report.note
        );
        assert!(report.error.is_none(), "and it is not an error: {:?}", report.error);
        let (_ledger, _records, state) = close_core::atelier::open_mission(&mid).unwrap();
        assert_eq!(state.status, "active", "the unrelated mission keeps running");

        // 2. A different conversation's session id (neither lead nor contract).
        let other = stop_all("sess-other-window", None, "stopped from the terminal");
        assert!(
            other.stopped_missions.is_empty(),
            "another conversation's stop must not reach this mission: {:?}",
            other.stopped_missions
        );
        assert!(
            stop_atelier("sess-other-window", "test").unwrap().is_empty(),
            "stop_atelier matches the session, never the newest mission"
        );
        let (_ledger, _records, state) = close_core::atelier::open_mission(&mid).unwrap();
        assert_eq!(state.status, "active", "the mission is untouched by both stops");

        // 3. The session the run link names still stops it.
        let report = stop_all("sess-lead", None, "stopped from the terminal");
        assert_eq!(report.stopped_missions, vec![mid.clone()]);
        let (_ledger, _records, state) = close_core::atelier::open_mission(&mid).unwrap();
        assert_eq!(state.status, "stopped", "the linked session stops it");
        close_core::process_registry::reset_cancel();
    }

    /// v5.3.0: the model-visible `close_stop` tool stops the mission too.
    ///
    /// Before this the tool only stopped the Close item's dispatched tasks,
    /// so the Atelier mission kept forging contracts.
    #[test]
    fn close_stop_is_model_visible_and_stops_the_mission() {
        use close_core::tool::Tool as _;
        let _lock = crate::tui::TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = temp_home("close-stop");
        let _guard = EnvGuard::set(&home);
        let mid = mission_fixture("close-stop");

        let db_dir = home.join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db = close_gui::db::Db::open_at(&db_dir.join("close.db")).expect("the db opens");
        let state = close_cli::shared::state_from_db(db);
        let registry = close_cli::shared::build_registry(
            state,
            Arc::new(close_core::provider::ProviderRegistry::new()),
        );
        assert!(
            registry.read().has("close_stop"),
            "close_stop is part of the model-visible surface"
        );

        close_gui::close_ops::set_turn_session("sess-lead");
        let tool = registry.read().tool("close_stop").expect("close_stop");
        let out = tool.run(serde_json::json!({})).expect("close_stop runs");
        assert!(out.contains("Atelier mission"), "output: {out}");

        let (_ledger, _records, state) = close_core::atelier::open_mission(&mid).unwrap();
        assert_eq!(state.status, "stopped", "the mission is stopped in the ledger");
    }

    #[test]
    fn a_bare_stop_phrase_is_a_stop_request() {
        assert!(is_stop_intent("stop"));
        assert!(is_stop_intent("Stop!"));
        assert!(is_stop_intent("  STOP  "));
        assert!(is_stop_intent("stop the task."));
        assert!(is_stop_intent("cancel"));
        assert!(is_stop_intent("\u{505c}"));
        assert!(is_stop_intent("\u{522b}\u{505a}\u{4e86}"));
    }

    #[test]
    fn a_sentence_that_merely_mentions_stop_is_still_a_message() {
        assert!(!is_stop_intent("do not stop the build"));
        assert!(!is_stop_intent("why did the task stop?"));
        assert!(!is_stop_intent("stopwatch the build output"));
        assert!(!is_stop_intent(""));
        assert!(!is_stop_intent("   "));
    }
}
