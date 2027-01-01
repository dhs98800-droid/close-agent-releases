//! v2.2 -- the compaction degradation ladder.
//!
//! Compaction in this crate used to be one step: truncate the longest bodies and
//! prepend a single summary. A real transcript cannot be repaired that way alone,
//! because a tool message whose tool_calls announcement was dropped is a hard 400
//! on every OpenAI-compatible endpoint. This module owns the other half: five
//! candidate transcripts, ordered by increasing information loss, each of which
//! keeps tool_calls and its tool results paired.
//!
//! The ladder, least loss first:
//!
//! 1. [build_protected_skeleton] -- keep the head/tail windows and every tool call
//!    skeleton; elide only middle prose and middle tool bodies.
//! 2. [build_attachment_free] -- drop attachment/media placeholders.
//! 3. [build_middle_deletion] -- delete whole middle rounds.
//! 4. [build_all_tool_results] -- every tool body becomes a placeholder.
//! 5. [build_minimal_genuine] -- user questions plus the last round.
//!
//! Rules that hold for every candidate this module produces:
//!
//! * A tool message is only ever emitted together with the assistant turn that
//!   announced its tool_call_id, and vice versa.
//! * Leading system messages (the agent's own instructions) are never deleted by
//!   any rung.
//! * The output is never empty for a non-empty input.
//! * Nothing here reads a file, calls a model or looks at a clock: the ladder is a
//!   pure function of (messages, budget).
//!
//! Legality is preserved here, not created. An input that already carries a
//! dangling call or an orphan result keeps that defect through the builders; pass
//! it through [settle_tool_rounds] first, which [shrink_to_fit] does for you. The
//! builders are still total: they never panic and never look beyond the slice they
//! are given.

use std::collections::{HashMap, HashSet};
use std::fmt;

/// Body left where a tool result's text was compacted away.
///
/// It stands in for a body that did exist, which is why it does not pretend the
/// call failed: the call and its id survive, so the round stays well-formed.
pub const TOOL_RESULT_REMOVED: &str = "[tool result removed by compaction]";

/// Body left where a tool call was announced but no result was ever recorded.
///
/// Used by [settle_tool_rounds] to make an incomplete round legal. The call itself
/// is kept, because deleting the announcement would delete the fact that the model
/// tried.
pub const TOOL_UNEXECUTED: &str = "[tool call not executed: no result was recorded]";

/// Text that replaces an attachment placeholder (a file, a dropped upload).
pub const ATTACHMENT_REMOVED: &str = "[attachment removed by compaction]";

/// Text that replaces an image or inline media payload.
pub const MEDIA_REMOVED: &str = "[media removed by compaction]";

/// Prefix added to a tool result that arrived without a matching call.
///
/// Such a message cannot stay role = tool (no provider accepts a result whose id
/// was never announced), but dropping the text would destroy real output, so it is
/// re-roled to user behind this marker.
pub const DETACHED_TOOL_RESULT: &str = "[tool result detached from its call]";

/// Single message that marks a deleted stretch of the transcript.
pub const MIDDLE_ELIDED: &str = "[middle of the conversation elided by compaction]";

/// Body of a message that survives the skeleton rung only as structure.
pub const MIDDLE_BODY_ELIDED: &str = "[message body elided by compaction]";

/// Every marker this module writes starts with one of these strings, which is how
/// [is_synthetic] tells scaffolding apart from something the user actually typed.
const SYNTHETIC: &[&str] = &[
    TOOL_RESULT_REMOVED,
    TOOL_UNEXECUTED,
    ATTACHMENT_REMOVED,
    MEDIA_REMOVED,
    DETACHED_TOOL_RESULT,
    MIDDLE_ELIDED,
    MIDDLE_BODY_ELIDED,
];

/// Bracket tags treated as attachment placeholders by [build_attachment_free].
///
/// Matched case-insensitively, in the forms [image], [image: ...], [attachment],
/// [file].
const ATTACHMENT_TAGS: &[&str] = &["image", "attachment", "file"];

/// Head window used by [shrink_to_fit]: enough to carry the instruction block and
/// the question the work started from.
pub const DEFAULT_KEEP_HEAD: usize = 3;

/// Tail window used by [shrink_to_fit]: recent turns, where the tool output that
/// the next step depends on usually lives.
pub const DEFAULT_KEEP_TAIL: usize = 6;

/// Who wrote a message, in the reduced view the ladder works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Provider instructions, or a synthetic marker this module inserted.
    System,
    /// A real user turn, or a detached tool result.
    User,
    /// The model's turn; may carry tool calls.
    Assistant,
    /// A tool result, answering one id from a preceding assistant turn.
    Tool,
}

/// One message in the lightweight view.
///
/// The view is deliberately smaller than provider::ChatMessage: compaction only
/// needs the role, the text that costs budget, and the call/result ids that decide
/// legal pairing. Keeping it separate means the ladder can be tested as a pure
/// function and cannot accidentally mutate provider state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    /// Speaker of this message.
    pub role: Role,
    /// Text the model would read. Budget is measured on this and the ids below.
    pub text: String,
    /// Set on role = tool: the call id this result answers.
    pub tool_call_id: Option<String>,
    /// Set on role = assistant: the (id, name) pairs this turn announced.
    pub tool_calls: Vec<(String, String)>,
}

impl Msg {
    /// A system message.
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            text: text.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }
    }

    /// A user message.
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            text: text.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }
    }

    /// An assistant message that announced no tool call.
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            text: text.into(),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }
    }

    /// An assistant message that announced the given calls.
    pub fn assistant_tool_calls(text: impl Into<String>, calls: Vec<(String, String)>) -> Self {
        Self {
            role: Role::Assistant,
            text: text.into(),
            tool_call_id: None,
            tool_calls: calls,
        }
    }

    /// A tool result answering one call id.
    ///
    /// The id is required by construction: a tool message without one is exactly
    /// the defect [settle_tool_rounds] exists to repair.
    pub fn tool(call_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            text: text.into(),
            tool_call_id: Some(call_id.into()),
            tool_calls: Vec::new(),
        }
    }

    /// True for a user message that the user really wrote (not a marker).
    pub fn is_genuine_user(&self) -> bool {
        self.role == Role::User && !is_synthetic(&self.text)
    }
}

/// Build an (id, name) call list without the double to_string noise.
pub fn calls(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(id, name)| ((*id).to_string(), (*name).to_string()))
        .collect()
}

/// True when the text is scaffolding this module wrote rather than content.
pub fn is_synthetic(text: &str) -> bool {
    SYNTHETIC
        .iter()
        .any(|marker| text.trim_start().starts_with(marker))
}

/// Characters one message costs: body plus the ids and names any rung may have to
/// re-emit. Ids and names are counted because a preserved skeleton still pays for
/// them; excluding them would make the skeleton rung look cheaper than it is.
fn msg_chars(msg: &Msg) -> usize {
    let body = msg.text.chars().count();
    let answered = msg.tool_call_id.as_deref().map_or(0, |id| id.chars().count());
    let announced: usize = msg
        .tool_calls
        .iter()
        .map(|(id, name)| id.chars().count() + name.chars().count())
        .sum();
    body + answered + announced
}

/// Total budget cost of a transcript, in characters.
///
/// Characters, not bytes and not a token estimate: this crate's other budgets
/// (tools::smart_context) are char-based too, and CJK text would otherwise be
/// charged three times its reader-visible length.
pub fn total_chars(msgs: &[Msg]) -> usize {
    msgs.iter().map(msg_chars).sum()
}

/// True when the transcript costs no more than the budget.
///
/// Boundary: equality fits, because the budget is an upper bound and a provider
/// accepts a window exactly full. An empty transcript costs 0, so it fits any
/// budget including 0.
pub fn fits(msgs: &[Msg], budget_chars: usize) -> bool {
    total_chars(msgs) <= budget_chars
}

/// Number of leading system messages. No rung may delete them.
fn leading_system_count(msgs: &[Msg]) -> usize {
    msgs.iter().take_while(|m| m.role == Role::System).count()
}

/// One rung of the ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// Rung 1: keep head/tail plus every tool call skeleton.
    ProtectedSkeleton,
    /// Rung 2: strip attachment and media placeholders only.
    AttachmentFree,
    /// Rung 3: delete whole middle rounds.
    MiddleDeletion,
    /// Rung 4: replace every tool result body with a placeholder.
    AllToolResults,
    /// Rung 5: user questions plus the most recent round.
    MinimalGenuine,
}

impl Level {
    /// The five rungs in increasing loss, which is also the order [shrink_to_fit]
    /// tries them in.
    pub const ALL: [Level; 5] = [
        Level::ProtectedSkeleton,
        Level::AttachmentFree,
        Level::MiddleDeletion,
        Level::AllToolResults,
        Level::MinimalGenuine,
    ];

    /// Stable snake_case name for logs, reports and tests.
    pub fn label(self) -> &'static str {
        match self {
            Level::ProtectedSkeleton => "protected_skeleton",
            Level::AttachmentFree => "attachment_free",
            Level::MiddleDeletion => "middle_deletion",
            Level::AllToolResults => "all_tool_results",
            Level::MinimalGenuine => "minimal_genuine",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A defect found in a transcript before it is fed to a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// An assistant turn announced a call that no tool result answers.
    MissingResult {
        /// The unanswered call id.
        call_id: String,
        /// Tool name from the announcement, for the log line.
        name: String,
        /// Index of the assistant message that announced it.
        call_index: usize,
    },
    /// A tool result answers an id no assistant turn in scope announced.
    ///
    /// Covers the true orphan (no call at all) and the duplicate (a second result
    /// for an id that already had one).
    OrphanResult {
        /// Index of the offending tool message.
        result_index: usize,
        /// The id it claims to answer, when it has one.
        call_id: Option<String>,
    },
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Violation::MissingResult {
                call_id,
                name,
                call_index,
            } => write!(
                f,
                "message {call_index} announced call {call_id} ({name}) with no result"
            ),
            Violation::OrphanResult {
                result_index,
                call_id,
            } => match call_id {
                Some(id) => write!(f, "message {result_index} answers unknown call {id}"),
                None => write!(f, "message {result_index} is a tool result with no id"),
            },
        }
    }
}

/// One assistant turn and the tool results that answer it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRound {
    /// Index of the announcing assistant message; None for a round that holds only
    /// results whose call is gone, which is how [parse_tool_rounds] reports a true
    /// orphan cluster.
    pub call_index: Option<usize>,
    /// The (id, name) pairs the turn announced, in announcement order.
    pub calls: Vec<(String, String)>,
    /// Indices of tool messages, in order, that answer a call of this round.
    pub results: Vec<usize>,
    /// Call ids of this round with no result.
    pub missing: Vec<String>,
    /// Indices of tool messages in this round's run that answer nothing here.
    pub orphans: Vec<usize>,
}

impl ToolRound {
    /// True when the round is exactly one result per announcement, with nothing
    /// missing and nothing extra.
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty() && self.orphans.is_empty()
    }
}

/// Pair every assistant tool_calls announcement with the tool messages that follow
/// it, and report what does not pair.
///
/// A round is the announcing message plus the consecutive tool messages after it.
/// Consecutive is the contract providers enforce: a non-tool message ends the run,
/// and any announced id still unanswered at that point is missing. A tool message
/// that starts a run with no announcement becomes a round with call_index == None
/// and itself in orphans.
///
/// A duplicate result (the same id twice) is an orphan too: two results for one
/// call is not a shape any provider accepts.
pub fn parse_tool_rounds(msgs: &[Msg]) -> Vec<ToolRound> {
    let mut rounds = Vec::new();
    let mut i = 0;
    while i < msgs.len() {
        let msg = &msgs[i];
        if msg.role == Role::Assistant && !msg.tool_calls.is_empty() {
            let mut round = ToolRound {
                call_index: Some(i),
                calls: msg.tool_calls.clone(),
                results: Vec::new(),
                missing: Vec::new(),
                orphans: Vec::new(),
            };
            let mut j = i + 1;
            while j < msgs.len() && msgs[j].role == Role::Tool {
                let answered = msgs[j].tool_call_id.as_deref();
                let known = answered.is_some_and(|id| {
                    round.calls.iter().any(|(cid, _)| cid.as_str() == id)
                        && !round
                            .results
                            .iter()
                            .any(|k| msgs[*k].tool_call_id.as_deref() == Some(id))
                });
                if known {
                    round.results.push(j);
                } else {
                    round.orphans.push(j);
                }
                j += 1;
            }
            for (cid, _) in &round.calls {
                let answered = round
                    .results
                    .iter()
                    .any(|k| msgs[*k].tool_call_id.as_deref() == Some(cid.as_str()));
                if !answered {
                    round.missing.push(cid.clone());
                }
            }
            rounds.push(round);
            i = j;
            continue;
        }
        if msg.role == Role::Tool {
            let mut round = ToolRound {
                call_index: None,
                calls: Vec::new(),
                results: Vec::new(),
                missing: Vec::new(),
                orphans: Vec::new(),
            };
            let mut j = i;
            while j < msgs.len() && msgs[j].role == Role::Tool {
                round.orphans.push(j);
                j += 1;
            }
            rounds.push(round);
            i = j;
            continue;
        }
        i += 1;
    }
    rounds
}

/// Make a transcript legal: fill unanswered calls with [TOOL_UNEXECUTED], and
/// re-role results that answer nothing to user behind [DETACHED_TOOL_RESULT].
///
/// Returns the repaired transcript and the violations found in the input, so a
/// caller can log what it had to fix. On a legal input the transcript comes back
/// equal and the violation list empty, which makes the function safe to run on
/// every turn and is why [shrink_to_fit] runs it unconditionally.
///
/// A placeholder result is inserted after the round's last real result, so the
/// order in which the model asked for tools is preserved.
pub fn settle_tool_rounds(msgs: &[Msg]) -> (Vec<Msg>, Vec<Violation>) {
    let rounds = parse_tool_rounds(msgs);
    let mut violations = Vec::new();
    // Insert placeholders after this message index.
    let mut insert_after: HashMap<usize, Vec<String>> = HashMap::new();
    // P2-28: detached notes (an orphan rewritten to a user message) are emitted
    // AFTER the round's contiguous tool run instead of in its original slot.
    // Rewriting the orphan in place put a user message between two tool
    // results, which broke the one-run-per-assistant contract the very parser
    // this function feeds rejects (and an OpenAI-compatible endpoint 400s on).
    let mut detach: HashSet<usize> = HashSet::new();
    // Orphans whose body was rescued onto the missing call's tool message are
    // removed from their old slot entirely (P2-29).
    let mut rescued_drop: HashSet<usize> = HashSet::new();
    let mut detach_after: HashMap<usize, Vec<usize>> = HashMap::new();
    // v3.0.6 (P1): a real result can end up BEHIND a non-tool message (the model
    // announced a call, a user turn arrived, then the result streamed in). The
    // pairing is broken and no rewrite can fix that — but the text is real, and
    // filling the gap with "not executed" tells the model a tool it ran never
    // ran. Rescue the real body and use it as the placeholder.
    let mut rescued: HashMap<String, String> = HashMap::new();
    // Every call id that some round is missing — the only ids a rescued body
    // is ever reattached to.
    let needed: HashSet<&str> = rounds
        .iter()
        .flat_map(|r| r.missing.iter().map(|s| s.as_str()))
        .collect();

    for round in &rounds {
        for cid in &round.missing {
            let name = round
                .calls
                .iter()
                .find(|(id, _)| id == cid)
                .map(|(_, name)| name.clone())
                .unwrap_or_default();
            violations.push(Violation::MissingResult {
                call_id: cid.clone(),
                name,
                call_index: round.call_index.unwrap_or(0),
            });
            let anchor = round
                .results
                .last()
                .copied()
                .or(round.call_index)
                .unwrap_or(0);
            insert_after.entry(anchor).or_default().push(cid.clone());
        }
        // The last message of this round's tool run: the slot the detached
        // notes move to. For an announcement round that is its last result or
        // orphan; for a pure orphan cluster it is its last message.
        let run_anchor = round
            .results
            .iter()
            .chain(round.orphans.iter())
            .copied()
            .max()
            .or(round.call_index);
        for idx in &round.orphans {
            violations.push(Violation::OrphanResult {
                result_index: *idx,
                call_id: msgs[*idx].tool_call_id.clone(),
            });
            let cid = msgs[*idx].tool_call_id.as_deref();
            if let Some(cid) = cid {
                if !msgs[*idx].text.trim().is_empty() {
                    rescued.insert(cid.to_string(), msgs[*idx].text.clone());
                }
            }
            // P2-29: when this orphan's body is rescued and reattached as the
            // missing call's real tool result, keeping the rewritten user copy
            // TOO made the same output appear twice — once with the right role
            // and once as a user message labelled as a detached result. The
            // rescue already carries the body, so the orphan message is dropped.
            if cid.is_some_and(|id| needed.contains(id)) {
                rescued_drop.insert(*idx);
                continue;
            }
            detach.insert(*idx);
            if let Some(anchor) = run_anchor {
                detach_after.entry(anchor).or_default().push(*idx);
            }
        }
    }

    let mut out = Vec::with_capacity(msgs.len() + violations.len());
    let detached_note = |msg: &Msg| {
        let mut fixed = msg.clone();
        fixed.role = Role::User;
        fixed.tool_call_id = None;
        fixed.text = if msg.text.trim().is_empty() {
            DETACHED_TOOL_RESULT.to_string()
        } else {
            format!("{DETACHED_TOOL_RESULT} {}", msg.text)
        };
        fixed
    };
    for (i, msg) in msgs.iter().enumerate() {
        if !detach.contains(&i) && !rescued_drop.contains(&i) {
            out.push(msg.clone());
        }
        if let Some(ids) = insert_after.get(&i) {
            for cid in ids {
                match rescued.get(cid) {
                    // The call DID run; its result just arrived in the wrong
                    // place. Keep the real output instead of claiming nothing
                    // happened.
                    Some(text) => out.push(Msg::tool(cid.clone(), text.clone())),
                    None => out.push(Msg::tool(cid.clone(), TOOL_UNEXECUTED)),
                }
            }
        }
        if let Some(indices) = detach_after.get(&i) {
            for idx in indices {
                out.push(detached_note(&msgs[*idx]));
            }
        }
    }
    (out, violations)
}

/// Rung 1: protect the shape of the work, elide the prose.
///
/// Keeps the first head and last tail messages verbatim, plus, from the middle,
/// every assistant turn that announced tool calls (id and name intact, body
/// replaced by [MIDDLE_BODY_ELIDED]) and every result whose call is still in the
/// transcript (body replaced by [TOOL_RESULT_REMOVED]). One [MIDDLE_ELIDED]
/// message marks where the elision happened.
///
/// This is rung 1 because it loses the least that is safe to lose: the record of
/// which tools ran, in what order, with which ids, plus the whole recent context. A
/// later turn can still answer "did we already read that file?" because the calls
/// are on the wire; only the bulky bodies are gone.
///
/// Boundaries: head and tail are clamped to the transcript length, and a window
/// that would cover everything returns the input unchanged (there is no middle to
/// elide). Leading system messages are always inside the head window even when head
/// is smaller. The elision marker is only written where it cannot split a call from
/// its result; if the whole elided stretch sits inside one tool round, no marker is
/// written and only bodies change.
pub fn build_protected_skeleton(msgs: &[Msg], head: usize, tail: usize) -> Vec<Msg> {
    let n = msgs.len();
    if n == 0 {
        return Vec::new();
    }
    let head_end = head.max(leading_system_count(msgs)).min(n);
    let tail = tail.min(n);
    if head_end + tail >= n {
        return msgs.to_vec();
    }
    let tail_start = n - tail;

    // Every announcement is kept, whichever window it falls in, so a result is
    // kept exactly when some turn announced its id.
    let mut announced: HashSet<&str> = HashSet::new();
    for msg in msgs {
        for (id, _) in &msg.tool_calls {
            announced.insert(id.as_str());
        }
    }

    let mut out: Vec<Msg> = Vec::with_capacity(n);
    let mut marker_written = false;
    let mut awaiting: HashSet<String> = HashSet::new();
    for (i, msg) in msgs.iter().enumerate() {
        let in_window = i < head_end || i >= tail_start;
        let keep_call = msg.role == Role::Assistant && !msg.tool_calls.is_empty();
        let keep_result = msg.role == Role::Tool
            && msg
                .tool_call_id
                .as_deref()
                .is_some_and(|id| announced.contains(id));
        if !in_window && !keep_call && !keep_result {
            if !marker_written && awaiting.is_empty() {
                out.push(Msg::system(MIDDLE_ELIDED));
                marker_written = true;
            }
            continue;
        }
        let mut kept = msg.clone();
        if !in_window {
            kept.text = if keep_call {
                MIDDLE_BODY_ELIDED.to_string()
            } else {
                TOOL_RESULT_REMOVED.to_string()
            };
        }
        for (id, _) in &kept.tool_calls {
            awaiting.insert(id.clone());
        }
        if let Some(id) = kept.tool_call_id.as_deref() {
            awaiting.remove(id);
        }
        out.push(kept);
    }
    out
}

/// Rung 2: drop attachment and media payloads, keep every word of the dialogue.
///
/// Recognises three shapes in message text, because the reduced view has no
/// attachment type: markdown media of the form ![alt](url) becomes
/// [MEDIA_REMOVED], inline data:image/... and data:application/... payloads become
/// [MEDIA_REMOVED], and the bracket tags [image], [image: ...], [attachment...] and
/// [file...] become [ATTACHMENT_REMOVED].
///
/// This is rung 2 because a base64 payload or a signed URL is pure overhead once
/// the model has seen it, while the sentence around it is still load-bearing. The
/// rung is not guaranteed to shrink anything: a short [image] tag is larger than
/// its placeholder, which is why the ladder measures each candidate instead of
/// trusting the order.
///
/// Idempotent: the placeholders it writes do not match its own detectors, so a
/// second pass changes nothing.
pub fn build_attachment_free(msgs: &[Msg]) -> Vec<Msg> {
    msgs.iter()
        .map(|msg| {
            let mut out = msg.clone();
            out.text = scrub_attachments(&msg.text);
            out
        })
        .collect()
}

/// Rung 3: delete whole middle rounds, keep head and tail.
///
/// Unlike rung 1 nothing from the middle survives, but the deletion window is
/// snapped to round boundaries first: if the head would end on an assistant turn
/// whose results follow, the head grows to take them in, and if the tail would
/// start on a tool result, the tail grows back to take its call in. A window that
/// cannot be snapped legally collapses to "delete nothing" and the input is
/// returned unchanged.
///
/// This is rung 3 because whole turns are coherent units of meaning: deleting one
/// costs the model a step it can re-derive, while deleting half a tool round
/// produces a transcript the provider refuses.
///
/// Precondition: the input must already pair (see [settle_tool_rounds]); this rung
/// does not invent results, it only refuses to cut a pair.
pub fn build_middle_deletion(msgs: &[Msg], head: usize, tail: usize) -> Vec<Msg> {
    let n = msgs.len();
    if n == 0 {
        return Vec::new();
    }
    let mut head_end = head.max(leading_system_count(msgs)).min(n);
    let tail = tail.min(n);
    if head_end + tail >= n {
        return msgs.to_vec();
    }
    // Do not cut a round in half: take the results of a head-ending call with it.
    while head_end < n && msgs[head_end].role == Role::Tool {
        head_end += 1;
    }
    let mut tail_start = n - tail;
    // Do not start the tail on a result whose call would be deleted.
    while tail_start > 0 && msgs[tail_start].role == Role::Tool {
        tail_start -= 1;
    }
    if head_end >= tail_start {
        return msgs.to_vec();
    }

    let mut out = Vec::with_capacity(head_end + tail + 1);
    let mut marker_written = false;
    for (i, msg) in msgs.iter().enumerate() {
        if i < head_end || i >= tail_start {
            out.push(msg.clone());
        } else if !marker_written {
            out.push(Msg::system(MIDDLE_ELIDED));
            marker_written = true;
        }
    }
    out
}

/// Rung 4: every tool result body becomes [TOOL_RESULT_REMOVED], nothing else
/// changes.
///
/// The calls and their ids stay exactly where they were, so pairing is preserved by
/// construction: this rung never touches an announcement or a result's id, it only
/// blanks bodies. Non-tool messages are untouched.
///
/// This is rung 4 because tool output is the bulk of a long transcript and the
/// least reusable once read, but blanking all of it also blinds the next step to
/// whatever the current round just learned -- acceptable only when nothing less
/// destructive fits.
pub fn build_all_tool_results(msgs: &[Msg]) -> Vec<Msg> {
    msgs.iter()
        .map(|msg| {
            let mut out = msg.clone();
            if msg.role == Role::Tool {
                out.text = TOOL_RESULT_REMOVED.to_string();
            }
            out
        })
        .collect()
}

/// Rung 5: every genuine user question plus the most recent round, in order.
///
/// Genuine means role = user and not one of this module's markers, so a detached
/// tool result or an elision note cannot be mistaken for the task. The last round
/// starts at the most recent genuine user message and runs to the end, which keeps
/// the in-flight tool pair intact. Leading system messages always survive. With no
/// user message at all the final message is kept instead, so a non-empty input
/// never collapses to nothing.
///
/// This is rung 5 because it is the last thing that is still true: the questions
/// the user asked and what is happening right now. Everything about how earlier
/// answers were reached is gone, and a caller that lands here should expect the
/// model to redo work.
pub fn build_minimal_genuine(msgs: &[Msg]) -> Vec<Msg> {
    let n = msgs.len();
    if n == 0 {
        return Vec::new();
    }
    let lead = leading_system_count(msgs);
    let (prefix_end, tail_start) = match msgs.iter().rposition(Msg::is_genuine_user) {
        Some(u) => (u, u),
        // No genuine question: keep the trailing message, drop what led to it.
        None => (n - 1, n - 1),
    };

    let mut out = Vec::with_capacity(lead + 2 + (n - tail_start));
    let mut kept = 0usize;
    for msg in msgs.iter().take(prefix_end) {
        if kept < lead && msg.role == Role::System {
            out.push(msg.clone());
            kept += 1;
        } else if msg.is_genuine_user() {
            out.push(msg.clone());
            kept += 1;
        }
    }
    if prefix_end > kept {
        out.push(Msg::system(MIDDLE_ELIDED));
    }
    out.extend(msgs.iter().skip(tail_start).cloned());
    out
}

/// Replace attachment/media markup in one body. See [build_attachment_free].
fn scrub_attachments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '!' && chars.get(i + 1) == Some(&'[') {
            // P2-30: only a real markdown image `![alt](url)` is an attachment.
            // The old "find any ')' after '!['" matched Rust's vec![1,2,3]
            // followed later by println!(...), wiping ordinary code (and any
            // prose between the two) into [media removed]. Require the closing
            // ']' right after the alt text and '(' immediately after it, then
            // the closing ')' — all on one line.
            if let Some(len) = markdown_image_len(&chars, i) {
                out.push_str(MEDIA_REMOVED);
                i += len;
                continue;
            }
        }
        if let Some(len) = data_uri_len(&chars, i) {
            out.push_str(MEDIA_REMOVED);
            i += len;
            continue;
        }
        if let Some(len) = attachment_tag_len(&chars, i) {
            out.push_str(ATTACHMENT_REMOVED);
            i += len;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Length of a markdown image `![alt](url)` starting at `start` (the '!'),
/// or None when the text is not one. Alt text stops at the first ']' and may
/// not contain '[' or a newline; the destination follows '(' immediately and
/// ends at ')' on the same line.
fn markdown_image_len(chars: &[char], start: usize) -> Option<usize> {
    let mut j = start + 2;
    let limit = (start + 2048).min(chars.len());
    let close = loop {
        if j >= limit {
            return None;
        }
        match chars[j] {
            ']' => break j,
            '[' | '\n' => return None,
            _ => j += 1,
        }
    };
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let mut k = close + 2;
    let limit = (close + 4096).min(chars.len());
    while k < limit {
        match chars[k] {
            ')' => return Some(k + 1 - start),
            '\n' => return None,
            _ => k += 1,
        }
    }
    None
}

fn find_char(chars: &[char], from: usize, close: char) -> Option<usize> {
    chars
        .get(from..)
        .and_then(|rest| rest.iter().position(|c| *c == close))
        .map(|offset| from + offset)
}

fn starts_with_ci(chars: &[char], at: usize, needle: &str) -> bool {
    let mut i = at;
    for want in needle.chars() {
        match chars.get(i) {
            Some(have) if have.eq_ignore_ascii_case(&want) => i += 1,
            _ => return false,
        }
    }
    true
}

fn data_uri_len(chars: &[char], at: usize) -> Option<usize> {
    let is_media = starts_with_ci(chars, at, "data:image/")
        || starts_with_ci(chars, at, "data:application/");
    if !is_media {
        return None;
    }
    let mut end = at;
    while let Some(c) = chars.get(end) {
        if c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'') {
            break;
        }
        end += 1;
    }
    Some(end - at)
}

fn attachment_tag_len(chars: &[char], at: usize) -> Option<usize> {
    if chars.get(at) != Some(&'[') {
        return None;
    }
    let start = at + 1;
    let mut end = start;
    while let Some(c) = chars.get(end) {
        if c.is_ascii_alphabetic() {
            end += 1;
        } else {
            break;
        }
    }
    if end == start {
        return None;
    }
    let word: String = chars[start..end].iter().collect();
    if !ATTACHMENT_TAGS.contains(&word.to_ascii_lowercase().as_str()) {
        return None;
    }
    match chars.get(end) {
        Some(&']') => Some(end + 1 - at),
        Some(&':') => find_char(chars, end, ']').map(|close| close + 1 - at),
        _ => None,
    }
}

/// One rung's measured outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// Which rung was measured.
    pub level: Level,
    /// What the transcript cost after that rung, in characters.
    pub chars: usize,
    /// Whether that cost was within the budget that was asked for.
    pub fits: bool,
}

/// What one compaction round did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Rung whose output was returned. None means nothing was needed: the input
    /// already fit and is returned untouched.
    pub level: Option<Level>,
    /// Cost of the transcript after it was settled and before any rung ran.
    pub chars_before: usize,
    /// Cost of the transcript that was returned.
    pub chars_after: usize,
    /// Whether the returned transcript is within the budget.
    pub fits: bool,
    /// Characters still over budget; 0 when fits.
    pub overflow_chars: usize,
    /// Rungs tried, in ladder order, with what each cost.
    pub attempts: Vec<Attempt>,
    /// Defects found in the input and repaired by [settle_tool_rounds].
    pub violations: Vec<Violation>,
}

impl Report {
    /// One deterministic line for logs and the compacted-row UI.
    pub fn summary(&self) -> String {
        let level = self.level.map_or("none", Level::label);
        format!(
            "compaction[{level}]: {} -> {} chars, fits={}, attempts={}, violations={}",
            self.chars_before,
            self.chars_after,
            self.fits,
            self.attempts.len(),
            self.violations.len()
        )
    }
}

/// The candidate for a rung, so the ladder and its tests share one definition.
fn candidate(level: Level, msgs: &[Msg], head: usize, tail: usize) -> Vec<Msg> {
    match level {
        Level::ProtectedSkeleton => build_protected_skeleton(msgs, head, tail),
        Level::AttachmentFree => build_attachment_free(msgs),
        Level::MiddleDeletion => build_middle_deletion(msgs, head, tail),
        Level::AllToolResults => build_all_tool_results(msgs),
        Level::MinimalGenuine => build_minimal_genuine(msgs),
    }
}

/// Compact with the default head/tail windows. See [shrink_to_fit_with].
pub fn shrink_to_fit(msgs: &[Msg], budget_chars: usize) -> (Vec<Msg>, Report) {
    shrink_to_fit_with(msgs, budget_chars, DEFAULT_KEEP_HEAD, DEFAULT_KEEP_TAIL)
}

/// Walk the ladder and return the first candidate that fits the budget.
///
/// The input is settled first ([settle_tool_rounds]), because no rung can preserve
/// a pairing that was already broken and the provider would reject the result
/// either way. That gives the useful guarantee: for any input the returned
/// transcript is legal, and it fits whenever anything on the ladder fits.
///
/// If nothing fits, the last rung ([Level::MinimalGenuine]) is returned with
/// fits = false and the shortfall in [Report::overflow_chars]. Nothing is fabricated
/// to close the gap: the remaining overflow is content the ladder may not cut, and
/// the caller must surface it (the provider's own error is more honest than silently
/// dropping the user's question).
pub fn shrink_to_fit_with(
    msgs: &[Msg],
    budget_chars: usize,
    head: usize,
    tail: usize,
) -> (Vec<Msg>, Report) {
    let (settled, violations) = settle_tool_rounds(msgs);
    let chars_before = total_chars(&settled);
    let mut report = Report {
        level: None,
        chars_before,
        chars_after: chars_before,
        fits: chars_before <= budget_chars,
        overflow_chars: 0,
        attempts: Vec::new(),
        violations,
    };
    if report.fits {
        return (settled, report);
    }

    let mut fallback: Option<(Level, Vec<Msg>, usize)> = None;
    for level in Level::ALL {
        let cand = candidate(level, &settled, head, tail);
        let chars = total_chars(&cand);
        let ok = chars <= budget_chars;
        report.attempts.push(Attempt {
            level,
            chars,
            fits: ok,
        });
        if ok {
            report.level = Some(level);
            report.chars_after = chars;
            report.fits = true;
            report.overflow_chars = 0;
            return (cand, report);
        }
        fallback = Some((level, cand, chars));
    }

    // Level::ALL is non-empty, so the fallback is always set; the last rung is the
    // honest floor.
    let (level, cand, chars) = match fallback {
        Some(done) => done,
        None => (Level::MinimalGenuine, settled, chars_before),
    };
    report.level = Some(level);
    report.chars_after = chars;
    report.fits = chars <= budget_chars;
    report.overflow_chars = chars.saturating_sub(budget_chars);
    (cand, report)
}

/// How much of the caller's verbatim window a selected rung is willing to leave
/// untouched.
///
/// The ladder decides WHICH messages may be lost; the caller still owns the exact
/// indices, because only the chat layer holds a tool call's real arguments (the
/// [Msg] view deliberately drops them). A divisor keeps the two in step: rung 1
/// costs the caller nothing extra, so its window survives as asked; each deeper
/// rung pins a smaller share of it.
pub fn keep_recent_divisor(level: Option<Level>) -> usize {
    match level {
        None | Some(Level::ProtectedSkeleton) | Some(Level::AttachmentFree) => 1,
        Some(Level::MiddleDeletion) => 2,
        Some(Level::AllToolResults) => 3,
        Some(Level::MinimalGenuine) => 4,
    }
}

/// The ladder's decision for one round, in a form a log line can carry.
///
/// This is [Report] narrowed to what a caller acts on: the rung, whether it fit,
/// and the divisor that rung implies for the caller's own window. The candidate
/// transcript itself is intentionally not returned — the ladder's view has no
/// tool-call arguments, so emitting it would lose them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// Rung that fitted. None means the input already fit and is left alone.
    pub level: Option<Level>,
    /// Cost of the settled input, in characters.
    pub chars_before: usize,
    /// Cost of the rung's candidate, in characters.
    pub chars_after: usize,
    /// Whether the candidate fits the budget that was asked for.
    pub fits: bool,
    /// Characters still over budget; 0 when it fits.
    pub overflow_chars: usize,
    /// Rungs tried, in ladder order, with what each cost.
    pub attempts: Vec<Attempt>,
    /// Pairing defects repaired before the ladder ran.
    pub violations: Vec<Violation>,
    /// Divisor for the caller's own verbatim window (always >= 1).
    pub keep_recent_divisor: usize,
}

impl Choice {
    /// The rung's stable label, or "none" when nothing had to be dropped.
    pub fn level_label(&self) -> &'static str {
        self.level.map_or("none", Level::label)
    }

    /// One deterministic line for the compaction log.
    pub fn summary(&self) -> String {
        format!(
            "ladder[{}]: {} -> {} chars, fits={}, overflow={}, attempts={}, violations={}, keep_divisor={}",
            self.level_label(),
            self.chars_before,
            self.chars_after,
            self.fits,
            self.overflow_chars,
            self.attempts.len(),
            self.violations.len(),
            self.keep_recent_divisor
        )
    }
}

/// Run the ladder and report the rung it selected, without materialising the
/// candidate (see [Choice] for why the candidate is not returned).
pub fn choose_level(msgs: &[Msg], budget_chars: usize) -> Choice {
    let (_candidate, report) = shrink_to_fit(msgs, budget_chars);
    Choice {
        keep_recent_divisor: keep_recent_divisor(report.level),
        level: report.level,
        chars_before: report.chars_before,
        chars_after: report.chars_after,
        fits: report.fits,
        overflow_chars: report.overflow_chars,
        attempts: report.attempts,
        violations: report.violations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: usize = 3;
    const T: usize = 2;

    fn work_history() -> Vec<Msg> {
        vec![
            Msg::system("sys"),
            Msg::user("Q1: read the config"),
            Msg::assistant("A1: reading"),
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c1", "x".repeat(200)),
            Msg::assistant("A1b: got it"),
            Msg::user("Q2: now the tests"),
            Msg::assistant_tool_calls("", calls(&[("c2", "bash")])),
            Msg::tool("c2", "y".repeat(200)),
            Msg::assistant("A2: all green"),
        ]
    }

    fn prose_history() -> Vec<Msg> {
        vec![
            Msg::system("sys"),
            Msg::user("Q1"),
            Msg::assistant("L".repeat(300)),
            Msg::user("Q2"),
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c1", "ok"),
            Msg::assistant("M".repeat(300)),
            Msg::user("Q3"),
            Msg::assistant_tool_calls("", calls(&[("c2", "bash")])),
            Msg::tool("c2", "ok"),
            Msg::assistant("done"),
        ]
    }

    fn attachment_history() -> Vec<Msg> {
        vec![
            Msg::system("sys"),
            Msg::user("Q"),
            Msg::assistant("A"),
            Msg::user(format!("pic data:image/png;base64,{}", "A".repeat(400))),
            Msg::assistant("ok"),
        ]
    }

    fn count(msgs: &[Msg], needle: &str) -> usize {
        msgs.iter()
            .map(|m| m.text.matches(needle).count())
            .sum::<usize>()
    }

    fn all_rounds_complete(msgs: &[Msg]) -> bool {
        parse_tool_rounds(msgs).iter().all(ToolRound::is_complete)
    }

    fn referenced(msgs: &[Msg], id: &str) -> bool {
        msgs.iter().any(|m| {
            m.tool_call_id.as_deref() == Some(id)
                || m.tool_calls.iter().any(|(cid, _)| cid == id)
        })
    }

    #[test]
    fn skeleton_keeps_windows_and_tool_skeletons() {
        let out = build_protected_skeleton(&work_history(), H, T);
        assert_eq!(out.len(), 9, "one prose message and one body replaced");
        assert_eq!(out[0].text, "sys");
        assert_eq!(out[1].text, "Q1: read the config");
        assert_eq!(out[2].text, "A1: reading");
        assert_eq!(out[3].text, MIDDLE_BODY_ELIDED);
        assert_eq!(out[3].tool_calls, calls(&[("c1", "read")]));
        assert_eq!(out[4].text, TOOL_RESULT_REMOVED);
        assert_eq!(out[4].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(out[5].text, MIDDLE_ELIDED);
        assert_eq!(out[6].tool_calls, calls(&[("c2", "bash")]));
        assert_eq!(out[7].text, "y".repeat(200), "tail bodies stay intact");
        assert_eq!(out[8].text, "A2: all green");
    }

    #[test]
    fn skeleton_never_drops_a_call_without_its_result() {
        let out = build_protected_skeleton(&work_history(), H, T);
        assert!(all_rounds_complete(&out));
        for id in ["c1", "c2"] {
            let call = out.iter().any(|m| m.tool_calls.iter().any(|(cid, _)| cid == id));
            let result = out.iter().any(|m| m.tool_call_id.as_deref() == Some(id));
            assert_eq!(call, result, "{id} must keep its pair");
        }
    }

    #[test]
    fn skeleton_returns_input_when_window_covers_everything() {
        let input = work_history();
        assert_eq!(build_protected_skeleton(&input, 10, 10), input);
        assert_eq!(build_protected_skeleton(&input, 0, 99), input);
    }

    #[test]
    fn skeleton_empty_history_is_empty() {
        assert!(build_protected_skeleton(&[], H, T).is_empty());
    }

    #[test]
    fn skeleton_keeps_instructions_even_with_an_empty_head_window() {
        let out = build_protected_skeleton(&work_history(), 0, 1);
        assert_eq!(out[0].text, "sys");
        assert!(out.len() < 10);
    }

    #[test]
    fn attachment_free_replaces_markdown_media() {
        let input = vec![Msg::user(
            "see ![shot](https://example.com/a/very/long/path/shot.png?token=abcdef) here",
        )];
        let out = build_attachment_free(&input);
        assert_eq!(out[0].text, format!("see {MEDIA_REMOVED} here"));
    }

    #[test]
    fn attachment_free_replaces_bracket_tags() {
        let input = vec![Msg::user("[image] and [attachment: report.pdf] and [FILE]")];
        let out = build_attachment_free(&input);
        assert_eq!(
            out[0].text,
            format!("{ATTACHMENT_REMOVED} and {ATTACHMENT_REMOVED} and {ATTACHMENT_REMOVED}")
        );
    }

    #[test]
    fn attachment_free_replaces_inline_data_uri() {
        let input = vec![Msg::user(format!("x data:image/png;base64,{} y", "Q".repeat(50)))];
        let out = build_attachment_free(&input);
        assert_eq!(out[0].text, format!("x {MEDIA_REMOVED} y"));
    }

    #[test]
    fn attachment_free_leaves_plain_text_alone() {
        let input = vec![Msg::user("[compacted] keep [1, 2, 3] and [note] as they are")];
        let out = build_attachment_free(&input);
        assert_eq!(out[0].text, input[0].text);
    }

    #[test]
    fn attachment_free_is_idempotent() {
        let input = vec![Msg::user("[image] once")];
        let once = build_attachment_free(&input);
        let twice = build_attachment_free(&once);
        assert_eq!(once, twice);
        assert_eq!(count(&twice, ATTACHMENT_REMOVED), 1);
    }

    #[test]
    fn attachment_free_keeps_cjk_around_the_marker() {
        let input = vec![Msg::user("\u{770b}\u{8fd9}\u{5f20}\u{56fe} [image] \u{8c22}\u{8c22}")];
        let out = build_attachment_free(&input);
        assert_eq!(out[0].text, format!("\u{770b}\u{8fd9}\u{5f20}\u{56fe} {ATTACHMENT_REMOVED} \u{8c22}\u{8c22}"));
    }

    #[test]
    fn middle_deletion_drops_middle_rounds() {
        let out = build_middle_deletion(&work_history(), H, T);
        assert_eq!(out.len(), 7);
        assert_eq!(out[3].text, MIDDLE_ELIDED);
        assert_eq!(out[4].tool_calls, calls(&[("c2", "bash")]));
        assert_eq!(out[6].text, "A2: all green");
        assert!(!referenced(&out, "c1"), "the deleted round leaves no trace");
    }

    #[test]
    fn middle_deletion_keeps_tool_pairs_whole() {
        let out = build_middle_deletion(&work_history(), H, T);
        assert!(all_rounds_complete(&out));
    }

    #[test]
    fn middle_deletion_refuses_a_window_that_would_split_a_round() {
        let input = vec![
            Msg::user("a"),
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c1", "r"),
            Msg::user("b"),
        ];
        assert_eq!(build_middle_deletion(&input, 2, 2), input);
    }

    #[test]
    fn middle_deletion_empty_history_is_empty() {
        assert!(build_middle_deletion(&[], H, T).is_empty());
    }

    #[test]
    fn all_tool_results_blanks_every_body() {
        let out = build_all_tool_results(&work_history());
        assert_eq!(out.len(), 10);
        assert_eq!(out[4].text, TOOL_RESULT_REMOVED);
        assert_eq!(out[8].text, TOOL_RESULT_REMOVED);
        assert_eq!(out[1].text, "Q1: read the config");
    }

    #[test]
    fn all_tool_results_keeps_pairing() {
        let out = build_all_tool_results(&work_history());
        assert!(all_rounds_complete(&out));
        assert_eq!(out[4].tool_call_id.as_deref(), Some("c1"));
    }

    #[test]
    fn all_tool_results_leaves_other_roles_alone() {
        let input = work_history();
        let out = build_all_tool_results(&input);
        for i in [0, 1, 2, 3, 5, 6, 7, 9] {
            assert_eq!(out[i], input[i], "message {i} must not change");
        }
    }

    #[test]
    fn minimal_genuine_keeps_questions_and_last_round() {
        let out = build_minimal_genuine(&work_history());
        assert_eq!(out.len(), 7);
        assert_eq!(out[0].text, "sys");
        assert_eq!(out[1].text, "Q1: read the config");
        assert_eq!(out[2].text, MIDDLE_ELIDED);
        assert_eq!(out[3].text, "Q2: now the tests");
        assert_eq!(out[4].tool_calls, calls(&[("c2", "bash")]));
        assert_eq!(out[6].text, "A2: all green");
        assert!(all_rounds_complete(&out));
    }

    #[test]
    fn minimal_genuine_is_a_noop_for_a_single_round() {
        let input = vec![Msg::system("sys"), Msg::user("Q"), Msg::assistant("A")];
        assert_eq!(build_minimal_genuine(&input), input);
    }

    #[test]
    fn minimal_genuine_keeps_the_last_message_without_a_user_turn() {
        let input = vec![Msg::system("sys"), Msg::assistant("A")];
        assert_eq!(build_minimal_genuine(&input), input);
    }

    #[test]
    fn minimal_genuine_ignores_synthetic_user_messages() {
        let input = vec![
            Msg::system("sys"),
            Msg {
                role: Role::User,
                text: format!("{DETACHED_TOOL_RESULT} stale"),
                tool_call_id: None,
                tool_calls: Vec::new(),
            },
            Msg::user("Q1"),
            Msg::assistant("A1"),
        ];
        let out = build_minimal_genuine(&input);
        assert_eq!(out.len(), 4);
        assert_eq!(out[1].text, MIDDLE_ELIDED);
        assert_eq!(out[2].text, "Q1");
        assert_eq!(count(&out, DETACHED_TOOL_RESULT), 0);
    }

    #[test]
    fn minimal_genuine_empty_history_is_empty() {
        assert!(build_minimal_genuine(&[]).is_empty());
    }

    #[test]
    fn parse_pairs_one_turn_with_many_results() {
        let input = vec![
            Msg::assistant_tool_calls("thinking", calls(&[("c1", "read"), ("c2", "bash")])),
            Msg::tool("c1", "one"),
            Msg::tool("c2", "two"),
        ];
        let rounds = parse_tool_rounds(&input);
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].call_index, Some(0));
        assert_eq!(rounds[0].results, vec![1, 2]);
        assert_eq!(rounds[0].missing, Vec::<String>::new());
        assert!(rounds[0].is_complete());
    }

    #[test]
    fn parse_reports_a_missing_result() {
        let input = vec![
            Msg::assistant_tool_calls("", calls(&[("c1", "read"), ("c2", "bash")])),
            Msg::tool("c1", "one"),
        ];
        let rounds = parse_tool_rounds(&input);
        assert_eq!(rounds[0].results, vec![1]);
        assert_eq!(rounds[0].missing, vec!["c2".to_string()]);
        assert!(!rounds[0].is_complete());
    }

    #[test]
    fn parse_reports_a_true_orphan_cluster() {
        let input = vec![Msg::tool("c9", "a"), Msg::tool("c10", "b")];
        let rounds = parse_tool_rounds(&input);
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].call_index, None);
        assert_eq!(rounds[0].orphans, vec![0, 1]);
        assert_eq!(rounds[0].missing, Vec::<String>::new());
    }

    #[test]
    fn parse_reports_a_result_announced_by_another_turn() {
        let input = vec![
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c2", "wrong id"),
        ];
        let rounds = parse_tool_rounds(&input);
        assert_eq!(rounds[0].missing, vec!["c1".to_string()]);
        assert_eq!(rounds[0].orphans, vec![1]);
    }

    #[test]
    fn parse_reports_a_duplicate_result() {
        let input = vec![
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c1", "first"),
            Msg::tool("c1", "again"),
        ];
        let rounds = parse_tool_rounds(&input);
        assert_eq!(rounds[0].results, vec![1]);
        assert_eq!(rounds[0].orphans, vec![2]);
        assert!(rounds[0].missing.is_empty());
    }

    #[test]
    fn parse_ends_the_run_on_a_non_tool_message() {
        let input = vec![
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::user("hm"),
            Msg::tool("c1", "late"),
        ];
        let rounds = parse_tool_rounds(&input);
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[0].missing, vec!["c1".to_string()]);
        assert_eq!(rounds[1].call_index, None);
        assert_eq!(rounds[1].orphans, vec![2]);
    }

    #[test]
    fn parse_without_tools_is_empty() {
        let input = vec![Msg::system("sys"), Msg::user("Q"), Msg::assistant("A")];
        assert!(parse_tool_rounds(&input).is_empty());
    }

    #[test]
    fn settle_fills_a_missing_result() {
        let input = vec![
            Msg::user("Q"),
            Msg::assistant_tool_calls("", calls(&[("c1", "grep")])),
            Msg::assistant("done"),
        ];
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(out.len(), 4);
        assert_eq!(out[2].role, Role::Tool);
        assert_eq!(out[2].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(out[2].text, TOOL_UNEXECUTED);
        assert_eq!(out[3].text, "done");
        assert_eq!(
            violations,
            vec![Violation::MissingResult {
                call_id: "c1".to_string(),
                name: "grep".to_string(),
                call_index: 1,
            }]
        );
        assert!(all_rounds_complete(&out));
    }

    #[test]
    fn settle_detaches_an_orphan_result() {
        let input = vec![Msg::user("Q"), Msg::tool("c9", "leftover output")];
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].role, Role::User);
        assert_eq!(out[1].tool_call_id, None);
        assert!(out[1].text.starts_with(DETACHED_TOOL_RESULT));
        assert!(out[1].text.contains("leftover output"));
        assert_eq!(
            violations,
            vec![Violation::OrphanResult {
                result_index: 1,
                call_id: Some("c9".to_string()),
            }]
        );
    }

    #[test]
    fn settle_is_a_noop_on_legal_history() {
        let input = work_history();
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(out, input);
        assert!(violations.is_empty());
    }

    #[test]
    fn settle_inserts_after_the_last_real_result() {
        let input = vec![
            Msg::assistant_tool_calls("", calls(&[("c1", "read"), ("c2", "bash")])),
            Msg::tool("c1", "one"),
            Msg::user("next"),
        ];
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(out.len(), 4);
        assert_eq!(out[1].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(out[2].tool_call_id.as_deref(), Some("c2"));
        assert_eq!(out[3].text, "next");
        assert_eq!(violations.len(), 1);
    }

    #[test]
    fn settle_makes_mixed_defects_legal() {
        let input = vec![
            Msg::user("Q"),
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c9", "dup"),
        ];
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(violations.len(), 2);
        assert_eq!(out.len(), 4);
        assert!(all_rounds_complete(&out));
    }

    #[test]
    fn fits_accepts_an_exact_budget() {
        let input = vec![Msg::user("hello")];
        assert_eq!(total_chars(&input), 5);
        assert!(fits(&input, 5));
        assert!(fits(&input, 6));
    }

    #[test]
    fn fits_rejects_one_char_over() {
        let input = vec![Msg::user("hello")];
        assert!(!fits(&input, 4));
    }

    #[test]
    fn fits_counts_tool_ids() {
        let input = vec![Msg::tool("call_1", "x")];
        assert_eq!(total_chars(&input), 7);
        assert!(fits(&input, 7));
        assert!(!fits(&input, 6));
    }

    #[test]
    fn fits_counts_cjk_by_chars_not_bytes() {
        let input = vec![Msg::user("\u{4e2d}\u{6587}\u{63d0}\u{95ee}")];
        assert_eq!(total_chars(&input), 4);
        assert_eq!(input[0].text.len(), 12, "the same text costs 12 bytes");
        assert!(fits(&input, 4));
        assert!(!fits(&input, 3));
    }

    #[test]
    fn fits_treats_an_empty_history_as_free() {
        assert!(fits(&[], 0));
    }

    #[test]
    fn empty_history_with_zero_budget_needs_no_work() {
        let (out, report) = shrink_to_fit(&[], 0);
        assert!(out.is_empty());
        assert_eq!(report.level, None);
        assert!(report.fits);
        assert!(report.attempts.is_empty());
    }

    #[test]
    fn ladder_returns_input_untouched_when_it_fits() {
        let input = work_history();
        let (out, report) = shrink_to_fit(&input, 10_000);
        assert_eq!(out, input);
        assert_eq!(report.level, None);
        assert!(report.fits);
        assert_eq!(report.overflow_chars, 0);
        assert!(report.attempts.is_empty());
        assert!(report.summary().contains("fits=true"));
    }

    #[test]
    fn ladder_picks_the_skeleton_first() {
        let input = work_history();
        let budget = total_chars(&build_protected_skeleton(&input, H, T));
        let (out, report) = shrink_to_fit_with(&input, budget, H, T);
        assert_eq!(report.level, Some(Level::ProtectedSkeleton));
        assert!(report.fits);
        assert!(fits(&out, budget));
        assert_eq!(report.attempts.len(), 1);
    }

    #[test]
    fn ladder_picks_attachment_free_when_media_dominates() {
        let input = attachment_history();
        let budget = total_chars(&build_attachment_free(&input));
        let (out, report) = shrink_to_fit_with(&input, budget, H, T);
        assert_eq!(report.level, Some(Level::AttachmentFree));
        assert!(fits(&out, budget));
        assert!(!report.attempts[0].fits, "the skeleton rung could not help");
        assert!(count(&out, MEDIA_REMOVED) == 1);
    }

    #[test]
    fn ladder_picks_middle_deletion_when_prose_dominates() {
        let input = work_history();
        let budget = total_chars(&build_middle_deletion(&input, H, T));
        let (_, report) = shrink_to_fit_with(&input, budget, H, T);
        assert_eq!(report.level, Some(Level::MiddleDeletion));
        assert_eq!(report.attempts[0].level, Level::ProtectedSkeleton);
        assert!(!report.attempts[0].fits);
    }

    #[test]
    fn ladder_picks_all_tool_results_when_one_body_dominates() {
        let input = vec![
            Msg::system("sys"),
            Msg::user("Q"),
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::tool("c1", "R".repeat(400)),
            Msg::assistant("done"),
        ];
        let budget = total_chars(&build_all_tool_results(&input));
        let (out, report) = shrink_to_fit_with(&input, budget, H, T);
        assert_eq!(report.level, Some(Level::AllToolResults));
        assert!(fits(&out, budget));
        assert!(report.attempts.iter().take(3).all(|a| !a.fits));
    }

    #[test]
    fn ladder_picks_minimal_genuine_as_the_last_fitting_rung() {
        let input = prose_history();
        let budget = total_chars(&build_minimal_genuine(&input));
        let (out, report) = shrink_to_fit_with(&input, budget, H, T);
        assert_eq!(report.level, Some(Level::MinimalGenuine));
        assert!(report.fits);
        assert!(fits(&out, budget));
        assert!(all_rounds_complete(&out));
    }

    #[test]
    fn ladder_falls_back_to_minimal_genuine_when_nothing_fits() {
        let input = work_history();
        let (out, report) = shrink_to_fit_with(&input, 1, H, T);
        assert_eq!(report.level, Some(Level::MinimalGenuine));
        assert!(!report.fits);
        assert!(report.overflow_chars > 0);
        assert!(!out.is_empty(), "a non-empty input never becomes empty");
        assert_eq!(report.attempts.len(), 5);
        assert!(report.summary().contains("minimal_genuine"));
    }

    #[test]
    fn ladder_reports_every_attempt_in_order() {
        let (_, report) = shrink_to_fit_with(&work_history(), 1, H, T);
        let tried: Vec<Level> = report.attempts.iter().map(|a| a.level).collect();
        assert_eq!(tried, Level::ALL.to_vec());
        assert!(report.attempts.iter().all(|a| !a.fits));
    }

    #[test]
    fn ladder_repairs_illegal_input() {
        let input = vec![
            Msg::system("sys"),
            Msg::user("Q"),
            Msg::tool("c9", "leftover"),
        ];
        let (out, report) = shrink_to_fit_with(&input, 1_000, H, T);
        assert_eq!(report.violations.len(), 1);
        assert_eq!(out[2].role, Role::User);
        assert_eq!(report.level, None, "the repaired history already fits");
        assert!(all_rounds_complete(&out));
    }

    #[test]
    fn ladder_is_stable_on_its_own_output() {
        let input = work_history();
        let budget = total_chars(&build_middle_deletion(&input, H, T));
        let (first, first_report) = shrink_to_fit_with(&input, budget, H, T);
        let (second, second_report) = shrink_to_fit_with(&first, budget, H, T);
        assert_eq!(second, first);
        assert_eq!(second_report.level, None);
        assert!(first_report.fits);
    }

    #[test]
    fn ladder_keeps_a_single_oversized_message_and_reports_the_gap() {
        let input = vec![Msg::user("z".repeat(5_000))];
        let (out, report) = shrink_to_fit(&input, 100);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text.chars().count(), 5_000);
        assert_eq!(report.level, Some(Level::MinimalGenuine));
        assert!(!report.fits);
        assert_eq!(report.overflow_chars, 4_900);
    }

    #[test]
    fn placeholders_do_not_stack_across_rungs() {
        // Re-running a rung on its own output is a fixed point: the marker is
        // assigned, never appended.
        let once = build_all_tool_results(&work_history());
        let twice = build_all_tool_results(&once);
        assert_eq!(once, twice);

        // Feeding one rung's output to the next cannot grow a second copy either.
        let skeleton = build_protected_skeleton(&once, H, T);
        let bodies: Vec<&str> = skeleton
            .iter()
            .filter(|m| m.role == Role::Tool)
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(bodies.len(), 2);
        assert!(bodies.iter().all(|body| *body == TOOL_RESULT_REMOVED));
        assert_eq!(count(&skeleton, MIDDLE_ELIDED), 1);
        for msg in &skeleton {
            assert!(
                msg.text.matches(TOOL_RESULT_REMOVED).count() <= 1,
                "a body must never stack the marker twice: {:?}",
                msg.text
            );
        }
    }
}


/// v3.0.6 (P1) — a real result must never be rewritten as "not executed".
#[cfg(test)]
mod settle_tests {
    use super::*;

    fn msg(role: Role, text: &str, id: Option<&str>, calls: Vec<(&str, &str)>) -> Msg {
        Msg {
            role,
            text: text.to_string(),
            tool_call_id: id.map(|s| s.to_string()),
            tool_calls: calls
                .into_iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        }
    }

    /// The call was announced, a user turn arrived, then the result streamed in.
    /// The pairing is broken and cannot be repaired by reordering, but the text
    /// is REAL: filling the gap with "not executed" tells the model that a tool
    /// it ran never ran, and a second settle pass then keeps that lie.
    #[test]
    fn a_result_that_arrived_after_a_user_turn_is_not_replaced_by_not_executed() {
        let msgs = vec![
            msg(Role::System, "sys", None, vec![]),
            msg(Role::Assistant, "", None, vec![("c1", "read_file")]),
            msg(Role::User, "also do X", None, vec![]),
            msg(Role::Tool, "the real file body", Some("c1"), vec![]),
        ];
        let (settled, _v) = settle_tool_rounds(&msgs);
        let bodies: Vec<String> = settled
            .iter()
            .filter(|m| m.tool_call_id.as_deref() == Some("c1"))
            .map(|m| m.text.clone())
            .collect();
        assert!(
            bodies.iter().any(|b| b.contains("the real file body")),
            "the real result was replaced by a placeholder: {bodies:?}"
        );
        assert!(
            !bodies.iter().any(|b| b.contains("not executed")),
            "a tool that ran must not be reported as unexecuted: {bodies:?}"
        );

        // And a second pass must not undo the first one.
        let (again, _) = settle_tool_rounds(&settled);
        let after: Vec<String> = again
            .iter()
            .filter(|m| m.tool_call_id.as_deref() == Some("c1"))
            .map(|m| m.text.clone())
            .collect();
        assert_eq!(after, bodies, "settle is not idempotent");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-28: an orphan in the MIDDLE of a round's tool run was rewritten to a
    /// user message in place, breaking the contiguous tool segment that the
    /// parser (and OpenAI-compatible endpoints) require.
    #[test]
    fn p2_28_detached_orphan_does_not_split_a_contiguous_tool_run() {
        let input = vec![
            Msg::user("Q"),
            Msg::assistant_tool_calls("", calls(&[("c1", "read"), ("c2", "grep")])),
            Msg::tool("c1", "first result"),
            Msg::tool("cX", "stray duplicate"),
            Msg::tool("c2", "second result"),
        ];
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(violations.len(), 1, "one orphan violation: {violations:?}");
        let roles: Vec<Role> = out.iter().map(|m| m.role).collect();
        // user, assistant(calls), tool c1, tool c2, user(detached orphan)
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::Tool, Role::Tool, Role::User],
            "the tool results must stay one contiguous run: {out:?}"
        );
        assert_eq!(out[4].tool_call_id, None);
        assert!(out[4].text.starts_with(DETACHED_TOOL_RESULT));
        assert!(out[4].text.contains("stray duplicate"));
        let rounds = parse_tool_rounds(&out);
        assert!(rounds.iter().all(ToolRound::is_complete), "settled transcript must be legal: {rounds:?}");
    }

    /// P2-29: when an orphan body was rescued and reattached as the missing
    /// call's real tool result, the rewritten user copy was ALSO kept - the same
    /// output appeared twice, once with the wrong role.
    #[test]
    fn p2_29_rescued_orphan_is_not_duplicated_as_a_user_message() {
        let input = vec![
            Msg::assistant_tool_calls("", calls(&[("c1", "read")])),
            Msg::user("interrupted"),
            Msg::tool("c1", "real tool output"),
        ];
        let (out, violations) = settle_tool_rounds(&input);
        assert_eq!(violations.len(), 2, "missing + orphan: {violations:?}");
        let copies = out
            .iter()
            .filter(|m| m.text.contains("real tool output"))
            .count();
        assert_eq!(copies, 1, "the rescued body must appear exactly once: {out:?}");
        let tool_msg = out
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("c1"))
            .expect("the rescued result must be a tool message for c1");
        assert_eq!(tool_msg.role, Role::Tool);
        assert_eq!(tool_msg.text, "real tool output");
        assert!(
            !out.iter().any(|m| m.role == Role::User && m.text.contains("real tool output")),
            "no duplicated user copy may remain: {out:?}"
        );
        let rounds = parse_tool_rounds(&out);
        assert!(rounds.iter().all(ToolRound::is_complete), "settled transcript must be legal: {rounds:?}");
    }

    /// P2-30: scrub_attachments treated "![" + any later ")" as an image, so
    /// ordinary Rust code between vec![...] and println!(...) was erased.
    #[test]
    fn p2_30_scrub_attachments_leaves_rust_code_alone() {
        let code = r#"let v = vec![1, 2, 3]; println!("{v:?}", v);"#;
        assert_eq!(
            scrub_attachments(code),
            code,
            "Rust code must not be rewritten as an attachment"
        );
        let prose = "before ![diagram](https://example.com/x.png) after";
        let scrubbed = scrub_attachments(prose);
        assert!(scrubbed.contains(MEDIA_REMOVED), "a real image is still scrubbed: {scrubbed}");
        assert!(!scrubbed.contains("example.com"), "the image url is removed: {scrubbed}");
        assert!(scrubbed.starts_with("before ") && scrubbed.ends_with(" after"));
    }
}
