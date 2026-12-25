use super::*;

/// Build the message list that actually goes on the wire.
///
/// A turn stopped from the UI while its tool loop is running breaks out with
/// calls it declared but never answered. That half-written
/// `assistant.tool_calls` stays in the transcript, and the user's NEXT message
/// re-sends it — which strict OpenAI-compatible providers (DeepSeek among them)
/// reject as a whole request:
///
/// ```text
/// HTTP 400 An assistant message with 'tool_calls' must be followed by tool
/// messages responding to each 'tool_call_id'. (insufficient tool messages
/// following tool_calls message)
/// ```
///
/// The failure is sticky: nothing else in the loop ever removes the broken pair,
/// so once a session is in that state every later message in it fails the same
/// way. The stop path now answers its own skipped calls, and this function is
/// the belt to that pair of braces — it repairs any transcript that is already
/// unbalanced (a session written before this fix, or a crash between the two
/// pushes) *and* runs where every request is assembled, so no caller can send a
/// half-written pair by another route.
///
/// Note what it does NOT need to fix: `fit_request_to_window` only shortens one
/// message's *content* (it never removes a message), and compaction already
/// repairs its own output.
pub fn wire_messages(messages: Vec<ChatMessage>, context_window: usize) -> Vec<ChatMessage> {
    let mut out = messages;
    surface_checkpoint_on_the_wire(&mut out);
    fit_request_to_window(&mut out, context_window);
    sanitize_tool_pairing(out)
}

/// v3.1.2 (P2-4): the last gate before a request goes on the wire.
///
/// `wire_messages` calls `fit_request_to_window`, which answers false BOTH for
/// "already fits, nothing trimmed" and for "cannot be trimmed under the
/// window". Its answer used to be dropped; a request that could not be brought
/// under the window (every message at its floor, or the system prompt alone
/// over budget) was still sent and came back as a provider 400 instead of a
/// local, clear refusal. This check runs on the exact request that is about to
/// be sent, after any compaction round, and refuses locally with the numbers.
pub fn ensure_request_fits(messages: &[ChatMessage], context_window: usize) -> anyhow::Result<()> {
    if context_window == 0 {
        return Ok(());
    }
    let total: usize = messages.iter().map(plan_tokens).sum();
    if total > context_window {
        anyhow::bail!(
            "上下文仍然装不下：本次请求约 {total} tokens，超过窗口 {context_window} tokens。\n\
             已停止，未发出超窗请求。请换更大窗口的模型，或减少工具面。"
        );
    }
    Ok(())
}

/// v3.0.6 (plan ledger): put the current plan at the head of a request.
///
/// Why a system message and not the transcript: the ledger must survive the
/// compaction that rewrites the transcript, so the authoritative copy lives in
/// [`crate::plan_ledger`] and is re-attached here on every request. Both wire
/// builders (OpenAI-compatible and Anthropic) join every `Role::System` message
/// into one system block, so a note beyond index 0 is already an established
/// shape in this loop (current-task header, attachment note, compaction
/// reminder).
///
/// Idempotent: a previously injected block is removed before the new one goes
/// in, so the compaction rebuild cannot stack two copies.
pub fn inject_plan_block(messages: &mut Vec<ChatMessage>, block: Option<&str>) {
    const MARK: &str = "<plan-ledger";
    messages.retain(|m| !(m.role == crate::provider::Role::System && m.content.starts_with(MARK)));
    let Some(block) = block else { return };
    let at = if messages
        .first()
        .map(|m| m.role == crate::provider::Role::System)
        .unwrap_or(false)
    {
        1
    } else {
        0
    };
    messages.insert(at, ChatMessage::system(block.to_string()));
}

/// v3.0.6 M3 — let the checkpoint keep its POSITION on the wire.
///
/// AgentFold (arXiv:2510.24699 §3.2) lays its context out as (1) question,
/// (2) tools, (3) multi-scale state summaries, (4) LATEST INTERACTION: the
/// summary sits immediately before the newest turn, which is where a model
/// actually attends to it (a fact buried at the head is the one lost in the
/// middle).
///
/// Every OpenAI-compatible provider we drive coalesces ALL System messages into
/// one LEADING message — `openai_provider::build_wire_messages` does it because
/// local chat templates (Qwen3 and others) raise "System message must be at the
/// beginning" otherwise. So a System checkpoint is physically pinned to the head
/// of the prompt, whatever index it has in the transcript.
///
/// The transcript keeps the System role (existing callers and tests pin that);
/// at the one place where position matters — the request — the checkpoint is
/// re-labelled as a user-role state note, which no provider relocates.
pub(super) fn surface_checkpoint_on_the_wire(messages: &mut [ChatMessage]) {
    for (i, message) in messages.iter_mut().enumerate() {
        if i > 0
            && message.role == crate::provider::Role::System
            && message.content.starts_with(COMPACT_MARKER)
        {
            message.role = crate::provider::Role::User;
        }
    }
}

/// Drop tool messages whose assistant echo is gone, and tool calls whose result
/// is gone.
///
/// Compaction can cut BETWEEN an assistant message that declared tool calls and
/// the role=tool replies that answer them. Strict OpenAI-compatible providers
/// reject the next request with a 400 in both directions, so the pair is made
/// whole here instead of at the provider.
pub fn sanitize_tool_pairing(mut messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    use std::collections::HashSet;
    // R24-C: the provider's rule is about ORDER, not about membership.
    //
    // DeepSeek answers a request whose tool messages do not directly follow
    // the assistant that declared them with:
    //
    //   HTTP 400 An assistant message with 'tool_calls' must be followed by
    //   tool messages responding to each 'tool_call_id'. (insufficient tool
    //   messages following tool_calls message)
    //
    // The old check only asked "is there a result with this id ANYWHERE" -
    // so a user message wedged between the assistant and its answers passed
    // it here and died at the provider. The real rule is the contiguous run
    // of role=tool messages that immediately follows the assistant.
    let mut answered_by: Vec<HashSet<String>> = vec![HashSet::new(); messages.len()];
    for (i, message) in messages.iter().enumerate() {
        if message.role != crate::provider::Role::Assistant || message.tool_calls.is_empty() {
            continue;
        }
        let mut answered = HashSet::new();
        let mut next = i + 1;
        while next < messages.len() && messages[next].role == crate::provider::Role::Tool {
            if let Some(id) = messages[next].tool_call_id.clone() {
                answered.insert(id);
            }
            next += 1;
        }
        answered_by[i] = answered;
    }
    let mut declared: HashSet<String> = HashSet::new();
    for (i, message) in messages.iter_mut().enumerate() {
        if message.role == crate::provider::Role::Assistant && !message.tool_calls.is_empty() {
            let answered = &answered_by[i];
            message.tool_calls.retain(|c| answered.contains(&c.id));
        }
        declared.extend(message.tool_calls.iter().map(|c| c.id.clone()));
    }
    messages.retain(|m| {
        m.role != crate::provider::Role::Tool
            || m.tool_call_id
                .as_ref()
                .map(|id| declared.contains(id))
                .unwrap_or(false)
    });
    messages
}
