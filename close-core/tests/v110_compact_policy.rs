// v1.1 (P0-3b) — compaction retention policy.
//
// `plan()` is a pure decision function: same transcript in, same four index
// lists out. Each test pins one rule, so removing the rule turns this file red
// instead of silently changing what a compacted session remembers.
//
// Run with `cargo test -p close-core --test v110_compact_policy`.

use close_core::compact_policy::{plan, Msg, Plan, Role, DEFAULT_KEEP_RECENT};

fn msg(role: Role, text: &str, tokens: usize) -> Msg {
    Msg {
        role,
        text: text.to_owned(),
        tokens,
    }
}

/// System + first user + `n` turns of 100 tokens each (every third one a tool
/// result, short enough that truncation does not apply).
fn conversation(n: usize) -> Vec<Msg> {
    let mut v = vec![
        msg(Role::System, "you are Close Agent", 50),
        msg(Role::User, "build P0-3b, never touch prod", 30),
    ];
    for i in 0..n {
        let role = if i % 3 == 2 {
            Role::Tool
        } else {
            Role::Assistant
        };
        v.push(msg(role, &format!("turn {i}"), 100));
    }
    v
}

/// A transcript that exercises every category: pinned messages, a very long
/// tool output, unevenly sized turns.
fn rich_transcript() -> Vec<Msg> {
    let long = "y".repeat(4_000);
    let mut v = vec![
        msg(Role::System, "system prompt", 120),
        msg(Role::User, "ship P0-3b, do not touch prod", 40),
    ];
    for i in 0..30 {
        let role = if i % 4 == 2 {
            Role::Tool
        } else {
            Role::Assistant
        };
        let text = if role == Role::Tool && i % 8 == 2 {
            long.clone()
        } else {
            format!("turn {i}")
        };
        let tokens = if role == Role::Tool {
            1_500
        } else {
            60 + i * 7
        };
        v.push(msg(role, &text, tokens));
    }
    v
}

/// Every index the plan mentions, in the order the plan stores it.
fn all_indices(p: &Plan) -> Vec<usize> {
    let mut v = Vec::new();
    v.extend(p.keep.iter().copied());
    v.extend(p.truncate_tool.iter().map(|t| t.0));
    v.extend(p.summarize.iter().copied());
    v.extend(p.drop.iter().copied());
    v
}

#[test]
fn system_and_first_user_are_always_kept() {
    let mut msgs = conversation(40);
    // A second system message (environment note) and a later user turn: the
    // later user turn is NOT the original constraint, but every system message
    // is pinned wherever it sits.
    msgs.insert(10, msg(Role::System, "workspace: /repo", 30));
    msgs.insert(20, msg(Role::User, "later user turn", 30));

    for budget in [0usize, 1, 7, 500, 1_000_000, usize::MAX] {
        for keep_recent in [0usize, 1, DEFAULT_KEEP_RECENT, 100, usize::MAX] {
            let p = plan(&msgs, budget, keep_recent);
            assert!(
                p.keep.contains(&0),
                "system message dropped (budget {budget}, keep_recent {keep_recent})"
            );
            assert!(
                p.keep.contains(&1),
                "first user message dropped (budget {budget}, keep_recent {keep_recent})"
            );
            assert!(
                p.keep.contains(&10),
                "system message at 10 dropped (budget {budget}, keep_recent {keep_recent})"
            );
        }
    }

    // A transcript that is nothing but the original constraint.
    let only_user = vec![msg(Role::User, "the only message is the constraint", 5)];
    let p = plan(&only_user, 0, 0);
    assert_eq!(p.keep, vec![0]);
    assert!(p.summarize.is_empty() && p.drop.is_empty() && p.truncate_tool.is_empty());
}

#[test]
fn recent_window_survives_and_older_messages_can_be_summarised() {
    let msgs = conversation(12);
    let n = msgs.len(); // system + first user + 12 turns
    let p = plan(&msgs, 1_000_000, DEFAULT_KEEP_RECENT);

    for i in (n - DEFAULT_KEEP_RECENT)..n {
        assert!(
            p.keep.contains(&i),
            "recent message {i} was not kept: {p:?}"
        );
    }
    // The last message is always kept even if the window were smaller.
    assert!(p.keep.contains(&(n - 1)));
    // Index 3 is well outside the recent window, so it may be summarised —
    // that is the "9th message and older" case.
    assert!(
        p.summarize.contains(&3),
        "an old message should be summarised, got {p:?}"
    );
    assert!(!p.keep.contains(&3));
    // Nothing older than the window is kept except the two pinned messages.
    let expected_keep: Vec<usize> = std::iter::once(0)
        .chain(std::iter::once(1))
        .chain((n - DEFAULT_KEEP_RECENT)..n)
        .collect();
    assert_eq!(p.keep, expected_keep);
}

#[test]
fn long_tool_output_is_truncated_not_dropped() {
    let long = "x".repeat(5_000);
    let mut msgs = vec![
        msg(Role::System, "sys", 10),
        msg(Role::User, "the constraint", 10),
        msg(Role::Tool, &long, 2_500),
    ];
    for i in 0..10 {
        msgs.push(msg(Role::Assistant, &format!("step {i}"), 50));
    }

    let p = plan(&msgs, 1_000_000, DEFAULT_KEEP_RECENT);
    let entry = p
        .truncate_tool
        .iter()
        .find(|t| t.0 == 2)
        .unwrap_or_else(|| panic!("tool output at 2 was not truncated: {p:?}"));

    assert_eq!(
        (entry.1, entry.2),
        (400, 200),
        "head/tail window changed: {p:?}"
    );
    assert!(
        !p.drop.contains(&2),
        "a truncated tool message must not be dropped: {p:?}"
    );
    assert!(
        !p.summarize.contains(&2),
        "a truncated tool message must not be summarised: {p:?}"
    );
    assert!(
        !p.keep.contains(&2),
        "an old tool message should not be kept whole: {p:?}"
    );
    // The window really is a window: 600 of the 5 000 characters survive.
    assert_eq!(entry.1 + entry.2, 600);
}

#[test]
fn truncation_never_overlaps_a_short_text() {
    // Tokens above the threshold but a text far shorter than head + tail: the
    // window has to shrink, or applying it would duplicate characters.
    let mut msgs = vec![
        msg(Role::System, "sys", 1),
        msg(Role::User, "constraint", 1),
        msg(Role::Tool, "tiny", 900),
    ];
    for i in 0..12 {
        msgs.push(msg(Role::Assistant, &format!("a{i}"), 20));
    }

    let p = plan(&msgs, 1_000_000, DEFAULT_KEEP_RECENT);
    let entry = p
        .truncate_tool
        .iter()
        .find(|t| t.0 == 2)
        .unwrap_or_else(|| panic!("tool output at 2 was not truncated: {p:?}"));
    assert!(
        entry.1 + entry.2 <= 4,
        "window {:?} exceeds the 4-character text",
        (entry.1, entry.2)
    );
    assert!(!p.drop.contains(&2));
}

#[test]
fn a_recent_long_tool_output_is_kept_whole() {
    let mut msgs = vec![
        msg(Role::System, "sys", 1),
        msg(Role::User, "constraint", 1),
    ];
    for i in 0..10 {
        msgs.push(msg(Role::Assistant, &format!("a{i}"), 20));
    }
    let last = msgs.len();
    msgs.push(msg(Role::Tool, &"z".repeat(3_000), 2_000));

    // keep > truncate_tool: the newest message is never shortened.
    let p = plan(&msgs, 100, DEFAULT_KEEP_RECENT);
    assert!(
        p.keep.contains(&last),
        "the final tool message must be kept: {p:?}"
    );
    assert!(
        p.truncate_tool.iter().all(|t| t.0 != last),
        "the final tool message must not be truncated: {p:?}"
    );
}

#[test]
fn categories_are_disjoint_and_cover_every_message() {
    let msgs = rich_transcript();
    for budget in [0usize, 300, 2_000, 9_000, 1_000_000] {
        for keep_recent in [0usize, 3, DEFAULT_KEEP_RECENT, 50] {
            let p = plan(&msgs, budget, keep_recent);
            let mut seen = all_indices(&p);
            let total = seen.len();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(
                seen.len(),
                total,
                "an index landed in two categories (budget {budget}, keep_recent {keep_recent}): {p:?}"
            );
            assert_eq!(
                seen,
                (0..msgs.len()).collect::<Vec<_>>(),
                "the plan must classify every message (budget {budget}, keep_recent {keep_recent}): {p:?}"
            );
        }
    }
}

#[test]
fn older_candidates_are_summarised_before_newer_ones() {
    let msgs = conversation(20); // len 22, recent window = last 8
    let n = msgs.len();
    let candidates: Vec<usize> = (2..(n - DEFAULT_KEEP_RECENT)).collect();
    assert!(!candidates.is_empty(), "test fixture has no candidates");

    for budget in [600, 1_200, 3_000] {
        let p = plan(&msgs, budget, DEFAULT_KEEP_RECENT);
        // Fill order is oldest-first and stops at the first message that does
        // not fit: no newer candidate may be summarised after a dropped one.
        let mut dropped_seen = false;
        for i in &candidates {
            if p.summarize.contains(i) {
                assert!(
                    !dropped_seen,
                    "summarised {i} after a newer message was dropped: {p:?}"
                );
            } else {
                assert!(p.drop.contains(i), "candidate {i} is in no category: {p:?}");
                dropped_seen = true;
            }
        }
    }
}

#[test]
fn a_larger_budget_never_drops_more() {
    let msgs = rich_transcript();
    let mut previous = usize::MAX;
    for budget in [
        0usize, 100, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 64_000, 1_000_000,
    ] {
        let p = plan(&msgs, budget, 6);
        assert!(
            p.drop.len() <= previous,
            "budget {budget} dropped {} messages, a smaller budget dropped {previous}",
            p.drop.len()
        );
        previous = p.drop.len();
    }
    // With room for everything nothing is thrown away.
    let p = plan(&msgs, 1_000_000, 6);
    assert!(p.drop.is_empty(), "a generous budget still dropped: {p:?}");
}

#[test]
fn degenerate_inputs_return_a_plan() {
    assert_eq!(plan(&[], 1_000, DEFAULT_KEEP_RECENT), Plan::default());
    assert_eq!(plan(&[], 0, 0), Plan::default());

    let one = vec![msg(Role::User, "hi", 5)];
    for budget in [0usize, 1, 100, usize::MAX] {
        for keep_recent in [0usize, 1, 99, usize::MAX] {
            let p = plan(&one, budget, keep_recent);
            assert_eq!(p.keep, vec![0], "the only message must be kept");
            assert!(p.summarize.is_empty() && p.drop.is_empty() && p.truncate_tool.is_empty());
        }
    }

    let many = conversation(30);
    let n = many.len();

    // budget = 0: the pinned messages still survive, everything else is dropped.
    let p = plan(&many, 0, 0);
    assert_eq!(p.keep, vec![0, 1, n - 1]);
    assert!(p.summarize.is_empty(), "{p:?}");
    assert_eq!(p.drop.len(), n - 3);

    // keep_recent = 0: pinned + final message only, no panic, no duplicates.
    let p = plan(&many, 0, 0);
    assert_eq!(all_indices(&p).len(), n);

    // A window bigger than the transcript keeps everything.
    let p = plan(&many, 0, usize::MAX);
    assert_eq!(p.keep, (0..n).collect::<Vec<_>>());
    assert!(p.summarize.is_empty() && p.drop.is_empty() && p.truncate_tool.is_empty());

    // An absurd budget must not overflow the 85 % target.
    let p = plan(&many, usize::MAX, DEFAULT_KEEP_RECENT);
    assert!(
        p.drop.is_empty(),
        "usize::MAX budget dropped messages: {p:?}"
    );
}

#[test]
fn same_input_yields_the_same_plan() {
    let msgs = rich_transcript();
    let a = plan(&msgs, 1_234, 5);
    let b = plan(&msgs, 1_234, 5);
    assert_eq!(a, b);
    assert_eq!(
        format!("{a:?}"),
        format!("{b:?}"),
        "plan() must be deterministic"
    );
}
