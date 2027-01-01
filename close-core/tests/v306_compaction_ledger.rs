//! v3.0.6 — compaction must keep what the task already decided.
//!
//! The old checkpoint had the right SHAPE and the wrong CONTENT: `Key Decisions`
//! was filled only when a line happened to contain a decide/decided marker, capped at six
//! 160-char first lines, and — the actual loss — a previous checkpoint is a
//! `Role::System` message that the collector skipped outright. Round two of a
//! long task therefore folded round one's checkpoint away, and a decision made
//! forty steps earlier was gone.
//!
//! What is pinned here:
//!
//! 1. a decision stated in words survives ONE compaction, verbatim;
//! 2. it survives a SECOND compaction that folds the first checkpoint — the
//!    regression the ledger exists for;
//! 3. a long narrative cannot push the decision out of the checkpoint;
//! 4. the ladder is configurable, invalid sets fall back, and the config key
//!    round-trips;
//! 5. the budget decision uses the CONSERVATIVE estimate (25% above the
//!    optimistic one), so the loop compacts before the provider refuses.

use close_core::agent::{
    checkpoint_summary, compact_messages, context_used_tokens,
    context_used_tokens_conservative, CompactLevel,
};
use close_core::context_budget::{pressure, pressure_with, Budget, Pressure, Thresholds};
use close_core::provider::ChatMessage;

fn user(text: &str) -> ChatMessage {
    ChatMessage::user(text.to_string())
}

fn assistant(text: &str) -> ChatMessage {
    ChatMessage::assistant(text.to_string())
}

fn tool(text: &str) -> ChatMessage {
    ChatMessage::tool("call-1".to_string(), "read_file".to_string(), text.to_string())
}

/// The decision a resumed task must still know about.
const DECISION: &str = "\u{51b3}\u{5b9a}\u{ff1a}\u{914d}\u{7f6e}\u{5b58} SQLite\u{ff0c}\u{4e0d}\u{7528} JSON \u{6587}\u{4ef6}";

/// Round one: the decision is in the folded range and reaches the checkpoint.
#[test]
fn a_decision_survives_one_compaction_verbatim() {
    let messages = vec![
        ChatMessage::system("sys"),
        user("\u{628a}\u{914d}\u{7f6e}\u{5b58}\u{8d77}\u{6765}"),
        assistant(DECISION),
        assistant("now I will write the code"),
        tool("wrote src/db.rs"),
        user("\u{7ee7}\u{7eed}"),
    ];
    // Fold everything except the system prompt and the last user turn.
    let summary = checkpoint_summary(&messages, &[1, 2, 3, 4]);
    assert!(
        summary.contains(DECISION),
        "the decision must be in the checkpoint, verbatim: {summary}"
    );
    assert!(summary.contains("D1:"), "entries are numbered: {summary}");
    assert!(summary.contains("src/db.rs"), "the edited file must be listed: {summary}");
}

/// Round two: the first checkpoint is itself folded. This is the loss the
/// ledger exists to stop — on 3.0.5 the second checkpoint had no decisions at all.
#[test]
fn a_decision_survives_a_second_compaction() {
    let first_round = vec![
        ChatMessage::system("sys"),
        user("\u{628a}\u{914d}\u{7f6e}\u{5b58}\u{8d77}\u{6765}"),
        assistant(DECISION),
        tool("wrote src/db.rs"),
    ];
    let checkpoint = checkpoint_summary(&first_round, &[1, 2, 3]);
    assert!(checkpoint.contains(DECISION), "round 1: {checkpoint}");

    // A long stretch of ordinary work follows, then compaction runs again and
    // the OLD checkpoint is inside the folded range this time.
    let mut messages = vec![ChatMessage::system("sys"), ChatMessage::system(checkpoint.clone())];
    for i in 0..8 {
        messages.push(user(&format!("step {i}")));
        messages.push(assistant(&format!("working on step {i}")));
    }
    let second = checkpoint_summary(&messages, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17]);
    assert!(
        second.contains(DECISION),
        "the decision must survive the SECOND round too: {second}"
    );
    assert!(
        second.contains("src/db.rs"),
        "the file list survives as well: {second}"
    );
}

/// A big narrative section must not be able to push the ledger out: the clip
/// trims the narrative first.
#[test]
fn a_long_narrative_cannot_push_the_decision_out() {
    let long = "x".repeat(3_000);
    let messages = vec![
        ChatMessage::system("sys"),
        user(&long),
        assistant(DECISION),
        assistant(&long),
        tool(&long),
    ];
    let summary = checkpoint_summary(&messages, &[1, 2, 3, 4]);
    assert!(
        summary.contains("\u{914d}\u{7f6e}\u{5b58} SQLite"),
        "the ledger is protected from the clip: {} chars, decision present: {}",
        summary.chars().count(),
        summary.contains("\u{914d}\u{7f6e}\u{5b58} SQLite")
    );
    // And it still fits its slot, with the sections in the documented order.
    assert!(summary.chars().count() <= 3_200, "checkpoint must stay bounded");
    let labels = close_core::agent::checkpoint_sections(&summary);
    assert_eq!(labels.len(), 8, "all eight sections, in order: {labels:?}");
}

/// The whole round, through the real entry point: compact twice with the
/// production function and check the transcript the model would see.
#[test]
fn compact_messages_keeps_the_decision_across_two_rounds() {
    let mut messages = vec![ChatMessage::system("sys")];
    messages.push(user("\u{628a}\u{914d}\u{7f6e}\u{5b58}\u{8d77}\u{6765}"));
    messages.push(assistant(DECISION));
    for i in 0..40 {
        messages.push(user(&format!("step {i} {}", "filler ".repeat(20))));
        messages.push(assistant(&format!("answer {i} {}", "filler ".repeat(20))));
    }
    let once = compact_messages(&messages, 1_200, 4, CompactLevel::Auto);
    assert!(
        once.messages.iter().any(|m| m.content.contains("\u{914d}\u{7f6e}\u{5b58} SQLite")),
        "round 1 must keep the decision"
    );
    let twice = compact_messages(&once.messages, 900, 4, CompactLevel::Auto);
    assert!(
        twice.messages.iter().any(|m| m.content.contains("\u{914d}\u{7f6e}\u{5b58} SQLite")),
        "round 2 must keep it too: {:?}",
        twice.messages.iter().map(|m| m.content.chars().take(60).collect::<String>()).collect::<Vec<_>>()
    );
}

/// The ladder is a setting: valid sets apply, invalid ones fall back, and the
/// three keys parse from `[tools]`.
#[test]
fn the_context_ladder_is_configurable_and_invalid_sets_fall_back() {
    // Defaults are the shipped 70/85/95.
    assert_eq!(Thresholds::default(), Thresholds { warn: 70, compact: 85, reset: 95 });
    let b = Budget::new(1_000);
    assert_eq!(pressure(700, &b), Pressure::Warn);
    assert_eq!(pressure(850, &b), Pressure::Compact);
    assert_eq!(pressure(950, &b), Pressure::Reset);

    // An explicit set moves the boundaries and nothing else.
    let early = Thresholds { warn: 40, compact: 60, reset: 80 };
    assert_eq!(pressure_with(399, &b, &early), Pressure::Calm);
    assert_eq!(pressure_with(400, &b, &early), Pressure::Warn);
    assert_eq!(pressure_with(600, &b, &early), Pressure::Compact);
    assert_eq!(pressure_with(800, &b, &early), Pressure::Reset);

    // Invalid sets are IGNORED, never clamped.
    for bad in [
        Thresholds { warn: 0, compact: 85, reset: 95 },
        Thresholds { warn: 90, compact: 85, reset: 95 },
        Thresholds { warn: 70, compact: 70, reset: 95 },
        Thresholds { warn: 70, compact: 85, reset: 101 },
    ] {
        assert!(!bad.valid(), "{bad:?} must be invalid");
        assert_eq!(bad.or_default(), Thresholds::default(), "{bad:?} falls back");
        assert_eq!(pressure_with(700, &b, &bad), Pressure::Warn, "{bad:?}");
    }

    // The config keys parse, and an absent set is the default.
    let tools: close_core::config::ToolConfig = toml::from_str(
        "context_warn_pct = 40\ncontext_compact_pct = 60\ncontext_reset_pct = 80\n",
    )
    .expect("parse [tools]");
    assert_eq!(tools.context_thresholds(), early);
    let absent: close_core::config::ToolConfig = toml::from_str("").expect("empty");
    assert_eq!(absent.context_thresholds(), Thresholds::default());
    // A broken set in the file is refused the same way.
    let broken: close_core::config::ToolConfig = toml::from_str(
        "context_warn_pct = 95\ncontext_compact_pct = 50\ncontext_reset_pct = 40\n",
    )
    .expect("parse [tools]");
    assert_eq!(broken.context_thresholds(), Thresholds::default());
}

/// The budget decision must use the CONSERVATIVE estimate: the optimistic one
/// under-counts code by ~25%, which means compacting after the refusal.
#[test]
fn the_budget_uses_the_conservative_estimate() {
    let messages = vec![ChatMessage::system(&"a".repeat(400))];
    let optimistic = context_used_tokens(&messages);
    let conservative = context_used_tokens_conservative(&messages);
    assert_eq!(optimistic, 100, "the documented model: 4 ASCII chars per token");
    assert_eq!(conservative, 125, "plus the 25% margin, rounded up");
    assert!(conservative > optimistic, "the correction is upward, never downward");
    // Idempotence of the raw figure: the margin is applied ONCE, by the caller
    // that decides, not smeared into every message.
    assert_eq!(context_used_tokens(&messages), 100);
}
