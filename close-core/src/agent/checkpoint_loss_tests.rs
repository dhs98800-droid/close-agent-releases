use super::*;
use crate::provider::ModelToolCall;
use crate::tools::context_window::ModelCheckpoint;

fn call(id: &str, path: &str) -> ModelToolCall {
    ModelToolCall {
        id: id.to_string(),
        name: "read_file".to_string(),
        arguments: serde_json::json!({ "path": path }),
        signature: None,
    }
}

/// System + the original constraint + rounds call/result turns.
fn transcript(rounds: usize, body: usize) -> Vec<ChatMessage> {
    let mut msgs = vec![
        ChatMessage::system("SYS: archive the docs"),
        ChatMessage::user("Archive docs; must keep the mapping"),
    ];
    for i in 0..rounds {
        let id = format!("c{i}");
        msgs.push(ChatMessage::assistant_with_tools(
            String::new(),
            vec![call(&id, &format!("/repo/docs/doc{i}.md"))],
        ));
        msgs.push(ChatMessage::tool(id, "read_file", "row ".repeat(body)));
        msgs.push(ChatMessage::assistant(format!("step {i} done")));
    }
    msgs.push(ChatMessage::assistant("done"));
    msgs
}

fn checkpoint_of(out: &Compacted) -> Option<String> {
    out.messages
        .iter()
        .find(|m| m.content.starts_with(COMPACT_MARKER))
        .map(|m| m.content.clone())
}

fn all_section_labels() -> Vec<String> {
    CHECKPOINT_SECTIONS.iter().map(|s| s.to_string()).collect()
}

/// P0-1. Measured on 3456c55 with window=1000 / keep_recent=12 / 16 rounds /
/// body=300: summarized=0 dropped=37 has_checkpoint=false. (The audit note
/// quotes dropped=48 from its own, longer fixture; the number this tree
/// reproduces is 37, and that is the one the assertion report prints.)
///
/// The planner pinned the recent window, found it already over 85% of the
/// budget, and put every other message into the drop list — and
/// apply_compact_plan only wrote a checkpoint when the summarize list was
/// non-empty. So 48 messages left the transcript with no record, while
/// CompactionReport::folded() (summarized + dropped) reported that they had
/// been folded.
#[test]
fn a_round_that_removes_messages_always_leaves_a_checkpoint() {
    let mut reproduced = false;
    for window in [600usize, 800, 1_000, 1_200, 1_600] {
        for body in [40usize, 120, 300] {
            let msgs = transcript(16, body);
            let (out, report) = compact_messages_with_report(&msgs, window, 12, CompactLevel::Auto);
            let removed = report.summarized + report.dropped;
            if removed == 0 {
                continue;
            }
            reproduced = true;
            let checkpoint = checkpoint_of(&out);
            assert!(
                checkpoint.is_some(),
                "window={window} body={body}: {removed} message(s) removed (summarized={} dropped={}) and no checkpoint was written",
                report.summarized,
                report.dropped
            );
            // The checkpoint is what the next turn reads back: it must be
            // the full eight-section protocol, not a fragment.
            assert_eq!(
                checkpoint_sections(&checkpoint.expect("checked above")),
                all_section_labels(),
                "window={window} body={body}: the checkpoint lost a section"
            );
        }
    }
    assert!(reproduced, "the fixture never reached the compaction path");
}

/// P0-2. Twelve decisions and sixteen files do not fit the 2 600-character
/// checkpoint slot, and render_checkpoint used to clip the assembled string
/// from the tail: the last two sections (Pending User Asks, Critical Context &
/// Relevant Files) disappeared and the text ended in an ellipsis.
#[test]
fn a_full_ledger_does_not_clip_the_checkpoint_tail_away() {
    let mut msgs = vec![ChatMessage::system("SYS"), ChatMessage::user("Archive docs")];
    // Long enough that the assembled checkpoint EXCEEDS CHECKPOINT_MAX_CHARS.
    // With shorter text BOTH builds fitted the slot, so the test never
    // reached the trimming path it exists to guard and stayed green on the
    // unfixed tree — a vacuous regression test.
    for i in 0..12 {
        msgs.push(ChatMessage::user(format!(
            "Decision {i}: must keep the mapping table, do not touch the archive directory, reason: {}",
            "explanation".repeat(80)
        )));
    }
    for i in 0..16 {
        let id = format!("f{i}");
        msgs.push(ChatMessage::assistant_with_tools(
            format!("Read module_{i}.rs and note the endpoints"),
            vec![call(&id, &format!("/repo/src/module_{i}.rs"))],
        ));
        msgs.push(ChatMessage::tool(
            id,
            "read_file",
            format!("/repo/src/module_{i}.rs 120 lines; endpoint at line 40"),
        ));
    }
    for i in 0..6 {
        msgs.push(ChatMessage::user(format!("Question {i} still needs confirmation?")));
    }
    let idx: Vec<usize> = (0..msgs.len()).collect();
    let text = checkpoint_summary(&msgs, &idx);
    // Count FIRST: on a broken build the failure is "a section is gone",
    // and the count is the one-line proof.
    let labels = checkpoint_sections(&text);
    assert_eq!(
        labels.len(),
        CHECKPOINT_SECTIONS.len(),
        "the checkpoint lost sections: {labels:?}"
    );
    assert_eq!(labels, all_section_labels(), "a section was reordered");
    // The ledger is only useful if the NEXT fold can read it back.
    let back = DecisionLedger::parse(&text);
    assert_eq!(back.decisions.len(), 12, "decisions lost:\n{text}");
    // SIXTEEN files were read, and every one must survive as an entry: the
    // allocator shortens lines, it never drops them. A non-empty check would
    // pass with a single survivor.
    assert_eq!(
        back.files.len(),
        16,
        "file ledger lost entries: {:?}\n{text}",
        back.files
    );
    // The slot itself: the fixture must press on it, and the result must
    // respect it without the old "clip the tail and append a marker" path.
    assert!(
        text.chars().count() <= CHECKPOINT_MAX_CHARS,
        "the checkpoint exceeds its slot: {} of {} chars",
        text.chars().count(),
        CHECKPOINT_MAX_CHARS
    );
    assert!(
        text.chars().count() > CHECKPOINT_MAX_CHARS - 256,
        "the fixture must actually press on the slot: {} of {} chars",
        text.chars().count(),
        CHECKPOINT_MAX_CHARS
    );
    assert!(
        !text.contains("[checkpoint clipped"),
        "the checkpoint was hard-clipped:\n{text}"
    );
}

/// P0-3. The model's own fold, longer than the slot, was clipped from the
/// tail — must_keep and all three ledger sections went with it (measured:
/// sections=1, decisions read back as 0).
#[test]
fn a_long_model_fold_keeps_must_keep_and_the_ledger() {
    let checkpoint = ModelCheckpoint {
        done: "done".repeat(600),
        conclusion: "conclusion".repeat(600),
        next: "next steps".repeat(600),
        must_keep: vec![
            "/repo/src/secret.rs do not change this line".to_string(),
            "migration must keep the mapping table".to_string(),
        ],
    };
    let mut ledger = DecisionLedger::default();
    for i in 0..12 {
        ledger
            .decisions
            .push(format!("Decided {i}: must keep the mapping table {}", "reason".repeat(40)));
    }
    ledger.files.push("/repo/src/main.rs".to_string());
    let text = model_checkpoint_text(&checkpoint, &ledger, 40);
    assert!(
        text.chars().count() <= CHECKPOINT_MAX_CHARS,
        "the model fold must stay inside the slot: {} chars",
        text.chars().count()
    );
    assert!(
        text.contains("do not change this line"),
        "must_keep was clipped away:\n{text}"
    );
    let labels = checkpoint_sections(&text);
    assert_eq!(
        labels.len(),
        7,
        "the model fold must keep all seven sections: {labels:?}\n{text}"
    );
    let back = DecisionLedger::parse(&text);
    assert_eq!(
        back.decisions.len(),
        12,
        "the appended ledger was lost:\n{text}"
    );
    assert!(
        back.files.iter().any(|f| f == "/repo/src/main.rs"),
        "file ledger lost:\n{text}"
    );
}
