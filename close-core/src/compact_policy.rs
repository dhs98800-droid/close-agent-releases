//! v1.1 (P0-3b) — the compaction retention policy.
//!
//! Compaction is not "delete the transcript and start over". What must survive
//! is the system prompt, the user's original constraint, the most recent turns
//! verbatim, and — as a head+tail window — the substance of a long tool output.
//! Only the oldest material may become a summary, and only what still does not
//! fit is dropped.
//!
//! This module is the DECISION layer only: given a transcript and a token
//! budget it returns four disjoint index lists. It never writes a summary,
//! never calls a model and never touches the clock or the filesystem, so the
//! same input always yields the same [`Plan`]. The summarising round-trip and
//! the wire formatting belong to the caller (next step: the agent loop, which
//! this change deliberately does not touch).
//!
//! Invariants enforced here rather than trusted from the caller:
//!
//! * every index lands in at most one of `keep`, `truncate_tool`,
//!   `summarize`, `drop` (priority: keep > truncate_tool > summarize > drop);
//! * a non-empty transcript never returns an empty `keep`;
//! * `budget_tokens = 0`, `keep_recent = 0`, `keep_recent > len` and an empty
//!   transcript all return a well-formed plan instead of panicking.

/// A tool message above this many tokens is shortened in place rather than
/// dropped whole: the beginning and the end of a command's output are what
/// carry the exit status and the diagnosis.
const TOOL_TRUNCATE_TOKENS: usize = 800;

/// Characters kept from the START of a shortened tool message.
const TOOL_HEAD_CHARS: usize = 400;

/// Characters kept from the END of a shortened tool message.
const TOOL_TAIL_CHARS: usize = 200;

/// How many trailing messages survive verbatim when the caller has no opinion.
pub const DEFAULT_KEEP_RECENT: usize = 8;

/// Share of the budget a plan aims to occupy, in percent. The remainder is
/// left for the reply the model is about to write.
const TARGET_PERCENT: usize = 85;

/// Assumed size of a summary relative to the message it replaces: one eighth,
/// never less than one token. Approximate on purpose — it only decides where
/// the fill loop stops, and the caller can re-plan with a real measurement.
const SUMMARY_DIVISOR: usize = 8;

/// Who produced a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Instructions and environment notes. Always kept.
    System,
    /// A user turn. The FIRST one carries the original constraints.
    User,
    /// A model turn.
    Assistant,
    /// A tool result. A long one is shortened instead of dropped.
    Tool,
}

/// One transcript entry, as the policy sees it.
///
/// `tokens` comes from the caller: this module never re-tokenises, because two
/// tokenisers that disagree would make the budget meaningless.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    pub role: Role,
    pub text: String,
    pub tokens: usize,
}

/// What one compaction round does with every message of the transcript.
///
/// All four lists are ascending by index and mutually exclusive; together they
/// cover every index exactly once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Copied through verbatim, in full.
    pub keep: Vec<usize>,
    /// Replaced by a summary; the caller writes the summary text.
    pub summarize: Vec<usize>,
    /// Discarded entirely. The last resort.
    pub drop: Vec<usize>,
    /// Kept as a head/tail window: `(index, head chars, tail chars)`.
    pub truncate_tool: Vec<(usize, usize, usize)>,
}

/// Classify every message of `messages` for one compaction round.
///
/// `budget_tokens` is the context window the caller is willing to spend on the
/// transcript; `keep_recent` is how many trailing messages survive verbatim
/// (`0` means "the pinned messages and the final message only").
///
/// Non-negotiable: every [`Role::System`] message, the first [`Role::User`]
/// message (the original constraint), the last `keep_recent` messages and the
/// final message. They are never summarised, truncated or dropped even when
/// they alone exceed the budget — [`Plan::keep`] shows that, so the caller can
/// raise the budget instead of silently losing the instructions.
///
/// Everything else is visited oldest-first. A long tool output becomes a
/// head+tail window first (it is cheap and it is evidence); the rest is
/// summarised while the estimate stays within 85 % of `budget_tokens`; once a
/// message no longer fits, it and every newer one are dropped. The fill stops
/// rather than skipping over an unaffordable message: skipping would let a
/// larger budget produce a worse plan, and "oldest is summarised first" would
/// no longer describe what came out.
pub fn plan(messages: &[Msg], budget_tokens: usize, keep_recent: usize) -> Plan {
    let mut out = Plan::default();
    let len = messages.len();
    if len == 0 {
        return out;
    }

    // 1. Pinned: system, the first user message, the final message, and the
    //    recent window. Overlaps are harmless — the masks decide.
    let mut pinned = vec![false; len];
    for (i, m) in messages.iter().enumerate() {
        if m.role == Role::System {
            pinned[i] = true;
        }
    }
    if let Some(first_user) = messages.iter().position(|m| m.role == Role::User) {
        pinned[first_user] = true;
    }
    pinned[len - 1] = true;
    // `saturating_sub` is what makes `keep_recent > len` mean "keep everything"
    // instead of wrapping into a huge start index.
    let recent_start = len.saturating_sub(keep_recent);
    for flag in pinned.iter_mut().skip(recent_start) {
        *flag = true;
    }

    let mut used = 0usize;
    for (i, m) in messages.iter().enumerate() {
        if pinned[i] {
            out.keep.push(i);
            used = used.saturating_add(m.tokens);
        }
    }

    // 2. Long tool output: keep the head and the tail, never the whole thing
    //    and never nothing. `claimed` records "already classified".
    let mut claimed = pinned.clone();
    for (i, m) in messages.iter().enumerate() {
        if claimed[i] || m.role != Role::Tool || m.tokens <= TOOL_TRUNCATE_TOKENS {
            continue;
        }
        let chars = m.text.chars().count();
        // An empty text cannot be shortened, and reporting a window into it
        // would describe a truncation that does not happen. Let it be
        // summarised or dropped like any other message.
        if chars == 0 {
            continue;
        }
        let (head, tail) = head_tail(chars);
        out.truncate_tool.push((i, head, tail));
        claimed[i] = true;
        used = used.saturating_add(scaled_tokens(m.tokens, head + tail, chars));
    }

    // 3. Everything left: summarise oldest-first while it fits, then drop.
    let target = target_tokens(budget_tokens);
    let mut filling = true;
    for (i, m) in messages.iter().enumerate() {
        if claimed[i] {
            continue;
        }
        if filling {
            let cost = summary_tokens(m.tokens);
            if used.saturating_add(cost) <= target {
                out.summarize.push(i);
                used = used.saturating_add(cost);
                continue;
            }
            filling = false;
        }
        out.drop.push(i);
    }

    out
}

/// The budget to hand [plan] when the caller wants the RESULT to occupy about
/// `target` tokens.
///
/// v3.0.6 (P1): plan() aims at [TARGET_PERCENT] of whatever budget it is given,
/// because it cannot know whether the caller already reserved room for the
/// reply. The agent compaction target DOES reserve it (compaction_target =
/// window - floor - 64, capped at 70% of the window), so passing that number
/// straight through discounted the same headroom twice and folded roughly 45%
/// more history than the target allowed.
pub fn budget_for_target(target: usize) -> usize {
    let scaled = (target as u128 * 100) / TARGET_PERCENT as u128;
    scaled.min(usize::MAX as u128) as usize
}

/// The ceiling a plan aims to stay under. `u128` arithmetic keeps a nonsense
/// budget such as `usize::MAX` from wrapping.
fn target_tokens(budget_tokens: usize) -> usize {
    ((budget_tokens as u128 * TARGET_PERCENT as u128) / 100) as usize
}

/// Estimated cost of replacing a message with a summary of it.
fn summary_tokens(tokens: usize) -> usize {
    if tokens == 0 {
        return 0;
    }
    (tokens / SUMMARY_DIVISOR).max(1)
}

/// Head and tail width for a text of `chars` characters.
///
/// `head + tail <= chars` always holds, so applying the window can never
/// duplicate or invent characters — a tool message whose `tokens` lie about a
/// short text keeps that text whole instead of producing an overlap.
fn head_tail(chars: usize) -> (usize, usize) {
    let head = TOOL_HEAD_CHARS.min(chars);
    let tail = TOOL_TAIL_CHARS.min(chars - head);
    (head, tail)
}

/// Tokens still spent by a message of `tokens` tokens when `kept_chars` of its
/// `total_chars` characters survive. Rounded down, but never to zero while
/// both the message and the window are non-empty: a truncation that keeps text
/// must not look free.
fn scaled_tokens(tokens: usize, kept_chars: usize, total_chars: usize) -> usize {
    if kept_chars == 0 || total_chars == 0 || tokens == 0 {
        return 0;
    }
    let scaled = (tokens as u128 * kept_chars as u128) / total_chars as u128;
    let scaled = if scaled == 0 { 1 } else { scaled };
    scaled.min(tokens as u128) as usize
}

#[cfg(test)]
mod target_tests {
    use super::*;

    /// Messages big enough that the summary estimate actually bites: with
    /// small turns every candidate costs a handful of tokens and both budgets
    /// summarise the lot, which would hide the difference this test is about.
    fn conversation(n: usize) -> Vec<Msg> {
        let mut v = vec![
            Msg { role: Role::System, text: "sys".into(), tokens: 20 },
            Msg { role: Role::User, text: "constraint".into(), tokens: 20 },
        ];
        for i in 0..n {
            v.push(Msg {
                role: Role::Assistant,
                text: format!("turn {i}"),
                tokens: 800,
            });
        }
        v
    }

    /// v3.0.6 (P1): the caller hands over a TRANSCRIPT target it already
    /// reserved room for; plan() then applies its own 85%. Passing the target
    /// straight through discounted the same headroom twice.
    #[test]
    fn budget_for_target_removes_the_second_discount() {
        let m = conversation(30);
        let target = 4_000usize;
        let keep = 2;
        let direct = plan(&m, target, keep);
        let scaled = plan(&m, budget_for_target(target), keep);
        assert!(
            scaled.summarize.len() > direct.summarize.len(),
            "the double discount folded less history: direct={} scaled={}",
            direct.summarize.len(),
            scaled.summarize.len()
        );
        let used = |p: &Plan| -> usize {
            p.keep.iter().map(|i| m[*i].tokens).sum::<usize>()
                + p.summarize
                    .iter()
                    .map(|i| summary_tokens(m[*i].tokens))
                    .sum::<usize>()
        };
        assert!(
            used(&scaled) <= target,
            "the scaled plan overshoots the target: {} > {target}",
            used(&scaled)
        );
        assert!(
            used(&scaled) > target * 3 / 4,
            "the scaled plan wastes the target: {} of {target}",
            used(&scaled)
        );
        assert!(
            used(&direct) < target * 9 / 10,
            "the direct plan is supposed to be the starved one: {}",
            used(&direct)
        );
    }
}
