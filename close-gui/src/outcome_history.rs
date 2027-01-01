//! v3.0 R4-B: the ending belongs to the transcript.
//!
//! A turn's verdict used to exist only as an SSE event. The event drew the
//! closing line (this turn · failed + reason + suggestion), and a refresh erased it,
//! leaving the raw `error: …` text behind. The transcript is what survives a
//! reload and a restart, so the verdict is written into it as its own row.
//!
//! The row is a marker plus JSON: a renderer that predates this format shows it
//! as one line of text instead of breaking, and the current one draws the same
//! card the live event produced.

use std::sync::Arc;

use close_core::turn_outcome::{Evidence, Terminal};

use crate::state::ServerState;

/// Marks a history row as a persisted turn outcome.
pub const MARKER: &str = "[turn-outcome]";

/// One short suggestion, chosen by the stage the turn died in.
pub fn suggestion(stage: &str) -> &'static str {
    match stage {
        "provider" => "The model endpoint rejected this request: check the key, model name and balance in Settings, or switch to another model and retry.",
        "window" => "The context window cannot hold this request: switch to a model with a larger window, or reduce the tool surface in Settings.",
        "tool" => "A tool crashed while running: read the original text in the details, try a different approach or skip this step.",
        "write" => "The system refused the file write: the target directory may be read-only or lack permissions; try another path.",
        "loop" => "This turn ended in an unrecognised state: that is itself a bug to fix.",
        _ => "This turn aborted unexpectedly: retry once, or switch to a model.",
    }
}

/// The turn's own record, serialized as it is.
///
/// Before this, the row carried a hardcoded `{files: [], commands: [], notes: []}`
/// stub, so a `failed` row could be read back and still show no failure in it
/// (D-01's QA read exactly that). `Evidence` skips `failures`/`verified_reads`
/// when they are empty, so a row written today keeps the exact shape of one
/// written before those fields existed, and an old row still parses.
///
/// The fallback is the old stub on purpose: a serialization failure must not
/// cost the whole row, and every renderer already understands that shape.
fn evidence_json(evidence: &Evidence) -> serde_json::Value {
    serde_json::to_value(evidence)
        .unwrap_or_else(|_| serde_json::json!({ "files": [], "commands": [], "notes": [] }))
}

/// The JSON a history row carries.
pub fn payload(
    terminal: &Terminal,
    downgrade_reason: Option<&str>,
    evidence: &Evidence,
) -> String {
    let (wire, stage, cause) = match terminal {
        Terminal::Failed { stage, cause } => ("failed", stage.clone(), cause.clone()),
        other => (other.as_wire(), String::new(), String::new()),
    };
    let mut v = serde_json::json!({
        "type": "turn_outcome",
        "terminal": wire,
        "evidence": evidence_json(evidence),
    });
    if !stage.is_empty() {
        v["stage"] = serde_json::json!(stage);
        v["suggestion"] = serde_json::json!(suggestion(&stage));
    }
    if !cause.is_empty() {
        v["cause"] = serde_json::json!(cause);
    } else if let Some(reason) = downgrade_reason {
        v["downgrade_reason"] = serde_json::json!(reason);
    }
    v.to_string()
}

fn write_row(state: &Arc<ServerState>, session: &str, body: String) -> bool {
    if session.is_empty() {
        // v3.0.6 (I-49): the caller logs "turn outcome settled" one line above
        // this. With no conversation there is nowhere to write, so say that
        // instead of letting the log claim persistence that cannot happen.
        tracing::warn!("turn outcome: no conversation to record the ending in");
        return false;
    }
    let content = format!("{MARKER}{body}");
    // `push_history_to` answers the new row id, or 0 when the write failed.
    let id = state.push_history_to(session, "system", content, None);
    if id == 0 {
        tracing::error!(session = %session, "turn outcome line could not be persisted");
        eprintln!("close-gui: turn outcome for {session} was not persisted");
        return false;
    }
    true
}

/// The wire label of a terminal, with the case QA greps for.
fn terminal_label(terminal: &Terminal) -> &'static str {
    match terminal {
        Terminal::Done => "Done",
        Terminal::NeedsInput => "NeedsInput",
        Terminal::Blocked => "Blocked",
        Terminal::Cancelled => "Cancelled",
        Terminal::Failed { .. } => "Failed",
    }
}

/// v3.0 R14-A (K-02): one line per settled turn, written where the row is.
///
/// The row is the durable record; this is the line a QA probe — or a user
/// attaching a log — can grep. It states five facts and nothing else: no
/// cause, no tool output. Those are model- and tool-controlled text, may span
/// lines, and would turn one line into many.
///
/// The facts ride in the MESSAGE rather than in tracing fields because the fmt
/// layer ANSI-wraps field names even when the sink is a file
/// (`\x1b[3mterminal\x1b[0m\x1b[2m=\x1b[0mFailed`), which no plain
/// `terminal=Failed` grep matches. A failure is emitted at `warn` because the
/// shell's default filter (`warn,close_gui=info`) and QA's `RUST_LOG=warn`
/// would otherwise hide the one ending that matters.
fn settled_text(terminal: &Terminal, evidence: &Evidence) -> String {
    let stage = match terminal {
        Terminal::Failed { stage, .. } => stage.as_str(),
        _ => "",
    };
    format!(
        "turn outcome settled terminal={} stage={} files={} commands={} failures={}",
        terminal_label(terminal),
        stage,
        evidence.files.len(),
        evidence.commands.len(),
        evidence.failures.len()
    )
}

fn settled_line(terminal: &Terminal, evidence: &Evidence) {
    let line = settled_text(terminal, evidence);
    if terminal.is_failure() {
        tracing::warn!("{}", line);
    } else {
        tracing::info!("{}", line);
    }
}

/// Persist a settled turn (done / needs_input / blocked / cancelled / failed).
pub fn persist(
    state: &Arc<ServerState>,
    session: &str,
    terminal: &Terminal,
    downgrade_reason: Option<&str>,
    evidence: &Evidence,
) {
    settled_line(terminal, evidence);
    write_row(state, session, payload(terminal, downgrade_reason, evidence));
}

/// Persist a failure that never produced an outcome.
///
/// There is no turn evidence on this path — the turn died before it produced
/// one — so the row (and the settle line) carry an empty record, which is the
/// truth rather than a guess about what the turn had done.
pub fn persist_failed(state: &Arc<ServerState>, session: &str, cause: &str) {
    let terminal = Terminal::failed_from(cause);
    let evidence = Evidence::default();
    settled_line(&terminal, &evidence);
    write_row(state, session, payload(&terminal, None, &evidence));
}

#[cfg(test)]
mod tests {
    use super::*;
    use close_core::turn_outcome::{tool_failure_terminal, ToolFailure};

    /// K-02: the row must carry the failure the verdict was decided on, not
    /// the empty stub it used to. The scenario is the probe's: one refused
    /// write, nothing on disk, nothing run.
    #[test]
    fn payload_carries_the_failure_the_verdict_was_decided_on() {
        let mut evidence = Evidence::default();
        evidence.failures.push(ToolFailure {
            tool: "write_file".to_string(),
            stage: "write".to_string(),
            cause: "Error: write_file: Permission denied (os error 13)".to_string(),
        });
        let terminal = tool_failure_terminal(&evidence);
        let row = payload(&terminal, None, &evidence);
        let v: serde_json::Value = serde_json::from_str(&row).expect("the row is JSON");

        assert_eq!(v["terminal"], "failed");
        assert_eq!(v["stage"], "tool");
        assert_eq!(v["evidence"]["failures"].as_array().map(Vec::len), Some(1));
        assert_eq!(v["evidence"]["failures"][0]["tool"], "write_file");
        assert_eq!(v["evidence"]["failures"][0]["stage"], "write");
        assert!(v["evidence"]["failures"][0]["cause"]
            .as_str()
            .unwrap_or_default()
            .contains("Permission denied"));
        // Empty, and that is the point: nothing was written and nothing ran.
        assert_eq!(v["evidence"]["files"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["evidence"]["commands"].as_array().map(Vec::len), Some(0));
    }

    /// The probe greps this line, so the five facts and their order are the
    /// contract - not a suggestion. A failure's stage travels; a settled
    /// non-failure has no stage and says so with an empty value.
    #[test]
    fn settled_line_states_the_five_facts() {
        let mut evidence = Evidence::default();
        evidence.failures.push(ToolFailure {
            tool: "write_file".to_string(),
            stage: "write".to_string(),
            cause: "Permission denied".to_string(),
        });
        let terminal = tool_failure_terminal(&evidence);
        assert_eq!(
            settled_text(&terminal, &evidence),
            "turn outcome settled terminal=Failed stage=tool files=0 commands=0 failures=1"
        );
        assert_eq!(
            settled_text(&Terminal::Done, &Evidence::default()),
            "turn outcome settled terminal=Done stage= files=0 commands=0 failures=0"
        );
    }

    /// Pre-R14 rows carry no `failures`/`verified_reads`; they must still parse.
    #[test]
    fn evidence_from_a_pre_r14_row_still_parses() {
        let old: Evidence =
            serde_json::from_str("{\"files\":[],\"commands\":[],\"notes\":[]}")
                .expect("an old evidence block still parses");
        assert!(old.failures.is_empty());
        assert!(old.verified_reads.is_empty());
    }

    /// Old rows and new rows must render the same way when nothing failed:
    /// an empty failures/verified_reads list never appears on the wire.
    #[test]
    fn payload_keeps_the_pre_r14_shape_when_the_turn_recorded_nothing() {
        let evidence = Evidence::default();
        let row = payload(&Terminal::Done, None, &evidence);
        let v: serde_json::Value = serde_json::from_str(&row).expect("the row is JSON");

        assert_eq!(v["terminal"], "done");
        assert!(
            v["evidence"].get("failures").is_none(),
            "an empty failures list must stay out of the row"
        );
        assert!(v["evidence"].get("verified_reads").is_none());
        assert_eq!(v["evidence"]["files"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["evidence"]["commands"].as_array().map(Vec::len), Some(0));
        assert_eq!(v["evidence"]["notes"].as_array().map(Vec::len), Some(0));
    }
}
