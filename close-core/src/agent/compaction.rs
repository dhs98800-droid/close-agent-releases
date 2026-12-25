use super::*;

pub(super) fn plan_role(role: crate::provider::Role) -> PlanRole {
    match role {
        crate::provider::Role::System => PlanRole::System,
        crate::provider::Role::User => PlanRole::User,
        crate::provider::Role::Assistant => PlanRole::Assistant,
        crate::provider::Role::Tool => PlanRole::Tool,
    }
}

/// Plan and apply one compaction round.
///
/// The shape of the result is unchanged (and pinned by callers), so the ladder's
/// explanation travels beside it in [CompactionReport]; use
/// [compact_messages_with_report] when that explanation is wanted.
pub fn compact_messages(
    messages: &[ChatMessage],
    window: usize,
    keep_recent: usize,
    level: CompactLevel,
) -> Compacted {
    compact_messages_with_report(messages, window, keep_recent, level).0
}

impl CompactionReport {
    /// Messages the checkpoint stands for: folded into it, or dropped beside it.
    pub fn folded(&self) -> usize {
        self.summarized + self.dropped
    }

    /// One line for the compaction log, and for tests that assert the rung.
    pub fn summary(&self) -> String {
        format!(
            "compaction[{}]: folds {} (summarized={}, dropped={}, truncated={}, kept={}), tokens {} -> {}, ladder_fits={}, overflow={}, violations={}",
            self.ladder_level,
            self.folded(),
            self.summarized,
            self.dropped,
            self.truncated,
            self.kept,
            self.tokens_before,
            self.tokens_after,
            self.ladder_fits,
            self.ladder_overflow_chars,
            self.ladder_violations
        )
    }
}

/// How many characters the ladder should be measured against for a token window.
///
/// The two layers count for themselves on purpose — compact_policy sums token
/// estimates, the ladder sums characters — so a token window handed over as a
/// char budget would move the boundary. Scaling by THIS transcript's own
/// chars-per-token ratio keeps "fits" meaning the same thing on both sides,
/// whatever mix of CJK and latin it holds.
pub(super) fn ladder_budget_chars(messages: &[ChatMessage], budget_tokens: usize) -> usize {
    if budget_tokens == 0 {
        return 0;
    }
    let content_chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    let content_tokens: usize = messages
        .iter()
        .map(|m| count_tokens_for_budget(&m.content))
        .sum();
    // v3.0.6 (P1): the ladder measures CONTENT characters and cannot see a
    // tool call's arguments, which never shrink. The old ratio divided by the
    // whole transcript's token count, so the arguments silently ate budget the
    // ladder believed was available for content and it picked a deeper rung than
    // the round needed. Charge the unshrinkable part FIRST, then scale what is
    // left for the part the ladder can actually measure — that way "fits" means
    // "the request we would send fits".
    let fixed = context_used_tokens(messages).saturating_sub(content_tokens);
    let room = budget_tokens.saturating_sub(fixed);
    if content_chars == 0 || content_tokens == 0 {
        return room;
    }
    ((room as u128 * content_chars as u128) / content_tokens as u128) as usize
}

/// The ladder's view of one message.
///
/// Only what the ladder measures and pairs: body, role and the call ids. The
/// arguments stay behind, which is exactly why the ladder's candidate is used to
/// CHOOSE a rung and not as the emitted transcript.
pub(super) fn reduction_view(message: &ChatMessage) -> crate::history_reduction::Msg {
    use crate::history_reduction::Role;
    crate::history_reduction::Msg {
        role: match message.role {
            crate::provider::Role::System => Role::System,
            crate::provider::Role::User => Role::User,
            crate::provider::Role::Assistant => Role::Assistant,
            crate::provider::Role::Tool => Role::Tool,
        },
        text: message.content.clone(),
        tool_call_id: message.tool_call_id.clone(),
        tool_calls: message
            .tool_calls
            .iter()
            .map(|c| (c.id.clone(), c.name.clone()))
            .collect(),
    }
}

/// v2.2 — plan one compaction round with the degradation ladder deciding how
/// much may be lost.
///
/// Order matters. The ladder runs FIRST and answers "what is the least loss that
/// still fits?" ([history_reduction::choose_level]). Its rung becomes the round's
/// loss budget via [history_reduction::keep_recent_divisor], compact_policy turns
/// that into exact indices, and compact_policy's application writes the
/// eight-section checkpoint over them — so the checkpoint protocol still owns the
/// summary text.
///
/// The rung's own candidate is deliberately NOT emitted: the ladder's view carries
/// no tool-call arguments, so rebuilding a transcript from it would send calls
/// with empty arguments. Keeping the planner as the mechanism keeps every call
/// payload byte-identical.
///
/// When even the last rung overflows, nothing new fails here: the plan still
/// applies and the caller's `fit_request_to_window` bounds the outgoing request,
/// exactly as before.
pub fn compact_messages_with_report(
    messages: &[ChatMessage],
    window: usize,
    keep_recent: usize,
    level: CompactLevel,
) -> (Compacted, CompactionReport) {
    compact_messages_with_report_and_strategy(messages, window, keep_recent, level, None)
}

/// v3.0.6: one compaction round that also carries the dead-end ledger through
/// the checkpoint. The loop calls THIS one; tests of the old contract keep
/// calling the four-argument form, which is byte-identical when there is no
/// ledger.
pub fn compact_messages_with_report_and_strategy(
    messages: &[ChatMessage],
    window: usize,
    keep_recent: usize,
    level: CompactLevel,
    strategy: Option<&crate::strategy::StrategyLedger>,
) -> (Compacted, CompactionReport) {
    let budget = match level {
        CompactLevel::Auto => window,
        CompactLevel::Reset => (window / 2).max(1),
    };

    // 1. The ladder decides the loss budget.
    let view: Vec<crate::history_reduction::Msg> = messages.iter().map(reduction_view).collect();
    let choice =
        crate::history_reduction::choose_level(&view, ladder_budget_chars(messages, budget));

    // 2. The planner turns that choice into indices. Rung 1 must leave the
    //    caller's window alone; deeper rungs pin proportionally fewer turns.
    let plan_msgs: Vec<PlanMsg> = messages
        .iter()
        .map(|m| PlanMsg {
            role: plan_role(m.role.clone()),
            text: m.content.clone(),
            tokens: plan_tokens(m),
        })
        .collect();
    let mut keep = keep_recent;
    if choice.keep_recent_divisor > 1 && keep_recent > 2 {
        keep = (keep_recent / choice.keep_recent_divisor).max(2);
    }
    // v3.0.6 (P1): `budget` is the TRANSCRIPT target this caller already
    // reserved room for (compaction_target keeps 30% of the window for the
    // steps after the round). The planner applies its own 85% on top, so undo
    // that once here rather than discounting the same headroom twice.
    let plan_budget = crate::compact_policy::budget_for_target(budget);
    let plan = crate::compact_policy::plan(&plan_msgs, plan_budget, keep);
    let mut out = apply_compact_plan_with_strategy(messages, &plan, strategy);

    // v1.1.0 (review B2): `keep` is a hard pin, so a recent window that is
    // itself over budget came out bigger than the budget and was sent as-is.
    // Halve the window and re-plan (bounded, floor 2) until the result fits.
    // Review R2: only keep halving while it HELPS. When one pinned message is
    // bigger than the budget on its own, halving cannot fix it and would just
    // throw away six recent turns for nothing — stop instead and let
    // `fit_request_to_window` bound the request.
    let mut prev = transcript_tokens(&out.messages);
    let mut tries = 0;
    while prev > budget && keep > 2 && tries < 3 {
        keep = (keep / 2).max(2);
        let retry = crate::compact_policy::plan(&plan_msgs, plan_budget, keep);
        let cand = apply_compact_plan_with_strategy(messages, &retry, strategy);
        let next = transcript_tokens(&cand.messages);
        if next >= prev {
            break;
        }
        out = cand;
        prev = next;
        tries += 1;
    }

    // 3. The report. `tokens_after` is measured on the transcript that will
    //    actually be kept, not on the ladder's (argument-free) candidate, so a
    //    test can assert "a round never grows the transcript" directly.
    let report = CompactionReport {
        ladder_level: choice.level_label(),
        ladder_fits: choice.fits,
        ladder_overflow_chars: choice.overflow_chars,
        ladder_violations: choice.violations.len(),
        tokens_before: transcript_tokens(messages),
        tokens_after: transcript_tokens(&out.messages),
        summarized: out.summarized,
        dropped: out.dropped,
        truncated: out.truncated,
        kept: out.kept,
    };
    (out, report)
}

/// v1.1.0 (review R2): bound the OUTGOING request.
///
/// `compact_messages` cannot shrink a single message that is larger than the
/// whole window (the newest user message is pinned by design). Sending it as-is
/// gets a 400 from the provider and burns the turn. This trims the request COPY
/// (never the transcript) around a visible marker, keeping the head - where the
/// instructions are - and the tail - where the question usually is.
///
/// v3.0 R2-A: it now LOOPS. Trimming only the largest message left the request
/// over the window whenever the overflow was spread across several messages or
/// the largest one was already at its 200-char floor; the request then went out
/// over budget and the provider rejected it. Each pass trims the current
/// largest message; the loop stops when the request fits OR when no message can
/// give more - in which case it returns false and the caller must not send it.
///
/// Returns true when the request now fits and was trimmed.
pub fn fit_request_to_window(messages: &mut [ChatMessage], window: usize) -> bool {
    if window == 0 || messages.is_empty() {
        return false;
    }
    let total: usize = messages.iter().map(plan_tokens).sum();
    if total <= window {
        return false;
    }
    const MIN_CHARS: usize = 200;
    const NOTICE_RESERVE_TOKENS: usize = 64;
    let mut trimmed_any = false;
    for _ in 0..messages.len().saturating_mul(2).max(1) {
        let total: usize = messages.iter().map(plan_tokens).sum();
        if total <= window {
            return trimmed_any;
        }
        let mut biggest: Option<usize> = None;
        let mut biggest_tokens = 0usize;
        for (i, m) in messages.iter().enumerate() {
            // The system prompt IS the floor: trimming it would silently drop
            // the contract the model runs under. If the request cannot fit
            // without cutting it, the answer is "does not fit", not "cut it".
            if m.role == crate::provider::Role::System {
                continue;
            }
            let chars = m.content.chars().count();
            if chars <= MIN_CHARS {
                continue;
            }
            let t = plan_tokens(m);
            if t > biggest_tokens {
                biggest_tokens = t;
                biggest = Some(i);
            }
        }
        let Some(biggest) = biggest else {
            return false;
        };
        let overflow = total.saturating_sub(window);
        let keep_tokens = biggest_tokens
            .saturating_sub(overflow + NOTICE_RESERVE_TOKENS)
            .max(1);
        let chars = messages[biggest].content.chars().count();
        let keep_chars = (chars * keep_tokens / biggest_tokens)
            .max(MIN_CHARS)
            .min(chars);
        if keep_chars >= chars {
            continue;
        }
        let head_len = keep_chars * 2 / 3;
        let tail_len = keep_chars - head_len;
        let content = &messages[biggest].content;
        let head: String = content.chars().take(head_len).collect();
        let tail: String = content
            .chars()
            .rev()
            .take(tail_len)
            .collect::<Vec<char>>()
            .into_iter()
            .rev()
            .collect();
        messages[biggest].content = format!(
            "{head}\n\n[... truncated to fit the context window: {chars} chars -> {} kept ...]\n\n{tail}",
            head_len + tail_len
        );
        trimmed_any = true;
    }
    let total: usize = messages.iter().map(plan_tokens).sum();
    trimmed_any && total <= window
}

/// v1.1.0 (review B1/B2-R2): may a tool-free round end the turn on evidence?
///
/// ONE tool-free round is not proof the task is over — a model that writes
/// "a.txt is done; next I will edit b.txt" used to settle Done right there,
/// half-finished. Requiring the SECOND consecutive tool-free round gives the
/// turn one nudge to either continue or say it is finished. A tool call in
/// between resets idle_rounds, so a working turn keeps going.
///
/// Extracted so the gate itself is testable: it is the only thing standing
/// between "the model stopped talking" and "the task is done".
pub fn may_settle_on_evidence(idle_rounds: usize, turn_text: &str, has_verification: bool) -> bool {
    idle_rounds >= 2 && !turn_text.trim().is_empty() && has_verification
}

/// Token total of a transcript, using the same per-message accounting the plan
/// is built from. Used to verify that a compaction actually fits the budget.
pub(super) fn transcript_tokens(messages: &[ChatMessage]) -> usize {
    messages.iter().map(plan_tokens).sum()
}

/// Apply a plan to a transcript: keep verbatim, truncate tool output to its
/// head+tail window, merge the summarised range into ONE message, drop the rest.
///
/// The merged summary is inserted where the first summarised message was, so the
/// surviving conversation keeps its chronology. An older summary (our own
/// [compacted] system message) is folded into the new one rather than kept:
/// otherwise every round would pin another summary and the transcript would grow
/// by one summary per compaction forever.
pub fn apply_compact_plan(messages: &[ChatMessage], plan: &CompactPlan) -> Compacted {
    apply_compact_plan_with_strategy(messages, plan, None)
}

/// v3.0.6: the same round, with the turn's dead-end ledger folded into the
/// checkpoint it emits. Callers that know about the ledger use this one; the
/// contract of the emitted message is unchanged (still one role=system message
/// with the COMPACT_MARKER prefix and the eight sections).
pub fn apply_compact_plan_with_strategy(
    messages: &[ChatMessage],
    plan: &CompactPlan,
    strategy: Option<&crate::strategy::StrategyLedger>,
) -> Compacted {
    use std::collections::{HashMap, HashSet};

    let keep: HashSet<usize> = plan.keep.iter().copied().collect();
    // v3.0.6 (P0): a message the plan DROPS leaves the transcript exactly like a
    // summarised one, so the checkpoint has to stand for it too.
    //
    // Before this, the round's checkpoint was emitted only when the SUMMARIZE
    // list was non-empty. A transcript whose recent window already filled the
    // budget got an empty summarize list and a drop list holding everything
    // older, so dozens of messages vanished with no checkpoint at all — and
    // CompactionReport::folded() went on counting them as folded. Measured on
    // the pre-fix tree: window=1000 keep_recent=12 ->
    // summarized=0 dropped=37 has_checkpoint=false.
    let mut folded: HashSet<usize> = plan.summarize.iter().copied().collect();
    folded.extend(plan.drop.iter().copied());
    let truncate: HashMap<usize, (usize, usize)> = plan
        .truncate_tool
        .iter()
        .map(|(i, h, t)| (*i, (*h, *t)))
        .collect();
    let folding = !folded.is_empty();

    // Everything the summary must stand for: what disappears plus any earlier
    // summary being folded in.
    //
    // When there IS a summarize set, only those messages feed the checkpoint's
    // narrative sections; messages the planner dropped as overflow must stay
    // dropped (quoting their last line as "Current State" was leaking text the
    // budget deliberately discarded — v110_loop_wiring pins this). A drop-only
    // round (summarize empty) still feeds the dropped messages into the
    // checkpoint, because otherwise nothing of them would be recorded.
    let mut summary_indices: Vec<usize> = if plan.summarize.is_empty() {
        plan.drop.iter().copied().collect()
    } else {
        plan.summarize.iter().copied().collect()
    };
    if folding {
        for (i, m) in messages.iter().enumerate() {
            // v3.0.6 M3: role-agnostic — the checkpoint is a User note now.
            if m.content.starts_with(COMPACT_MARKER) {
                summary_indices.push(i);
            }
        }
    }
    summary_indices.sort_unstable();
    summary_indices.dedup();

    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len());
    let mut kept = 0usize;
    let mut truncated = 0usize;
    let mut summary_emitted = false;

    for (i, message) in messages.iter().enumerate() {
        if keep.contains(&i) {
            // An old summary that is being folded in is not copied.
            if folding && message.content.starts_with(COMPACT_MARKER) {
                continue;
            }
            out.push(message.clone());
            kept += 1;
            continue;
        }
        if let Some((head, tail)) = truncate.get(&i) {
            out.push(truncate_tool_message(message, *head, *tail));
            truncated += 1;
            continue;
        }
        if folded.contains(&i) {
            if !summary_emitted {
                // The transcript form stays a System message (callers and tests
                // pin that). M3 changes the ROLE only on the wire, where position
                // actually matters — see `surface_checkpoint_on_the_wire`.
                // v3.0.6 (strategy): the summary also carries the strategy
                // ledger, so a fold does not erase the plan it was told about;
                // `local_summary_with_strategy` is the same checkpoint function
                // with that ledger folded in (`strategy` is None-safe).
                out.push(ChatMessage::system(local_summary_with_strategy(
                    messages,
                    &summary_indices,
                    strategy,
                )));
                summary_emitted = true;
            }
            continue;
        }
        // Not in any list means drop: nothing is pushed.
    }

    Compacted {
        messages: sanitize_tool_pairing(out),
        kept,
        summarized: plan.summarize.len(),
        dropped: plan.drop.len(),
        truncated,
    }
}

/// Replace content with its first head and last tail characters.
pub(super) fn truncate_tool_message(
    message: &ChatMessage,
    head: usize,
    tail: usize,
) -> ChatMessage {
    let chars: Vec<char> = message.content.chars().collect();
    if head.saturating_add(tail) >= chars.len() {
        return message.clone();
    }
    let mut shortened: String = chars[..head].iter().collect();
    let omitted = chars.len() - head - tail;
    shortened.push_str(&format!(
        "\n[... {omitted} characters truncated by context compaction ...]\n"
    ));
    shortened.extend(chars[chars.len() - tail..].iter());
    let mut out = message.clone();
    out.content = shortened;
    out
}

impl Agent {
    /// P26: one-shot, tool-free LLM summary for chained compaction. Returns
    /// `None` when the provider returns empty text; errors propagate so the
    /// caller can fall back to a mechanical summary (compaction is never fatal).
    pub fn summarize(
        &self,
        conversation: &str,
        previous_summary: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let provider = self
            .providers
            .get(&self.config.provider_id)
            .ok_or_else(|| {
                anyhow::anyhow!("Provider not registered: {}", self.config.provider_id)
            })?;
        let prompt = crate::prompts::build_summary_prompt(conversation, previous_summary);
        let req = ChatRequest {
            model: provider.model().to_string(),
            messages: vec![ChatMessage::user(prompt)],
            tools: Vec::new(),
            max_tokens: Some(crate::prompts::SUMMARY_OUTPUT_TOKENS),
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let resp = provider.chat(req)?;
        let text = resp.content.trim();
        if text.is_empty() {
            Ok(None)
        } else {
            Ok(Some(text.to_string()))
        }
    }
}
