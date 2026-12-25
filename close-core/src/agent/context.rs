use super::*;

/// v1.0.75: coarse output-token estimate for providers that do not report
/// `usage` at all (most local runtimes). Same rule the UI uses so the live
/// figure and the settled figure agree: a CJK glyph is about one token, latin
/// text about four characters per token.
pub(super) fn estimate_output_tokens(text: &str) -> u64 {
    let mut cjk = 0u64;
    let mut other = 0u64;
    for ch in text.chars() {
        if (ch as u32) >= 0x2e80 {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    cjk + other / 4
}

/// How many tokens the model can see for this run.
///
/// Precedence: an explicit caller value, then the model-name table, then
/// CONSERVATIVE_CONTEXT_WINDOW. A zero window means "not configured" here and
/// never reaches the loop as "full" (see context_budget::Budget).
pub fn resolve_context_window(explicit: usize, model: &str) -> usize {
    if explicit > 0 {
        return explicit;
    }
    crate::config::known_context_window_opt(model)
        .and_then(|w| usize::try_from(w).ok())
        .filter(|w| *w > 0)
        .unwrap_or(CONSERVATIVE_CONTEXT_WINDOW)
}

/// v3.0.6 M5 — the counter every budget number is built from.
///
/// EXACT when a BPE vocabulary is installed ([`crate::tokenizer::is_exact`]),
/// the documented character-class estimate otherwise. The measurement that
/// justifies the order of preference lives in `tests/v306_tokenizer_measure.rs`:
/// against a real vocabulary the estimate is within ~2% on this repository's
/// system prompts — but 26% LOW on a JSON/log line, and low is the direction
/// that compacts late and gets the request rejected.
///
/// No new dependency: `tokenizer` already implements the reference BPE algorithm
/// and loads a HuggingFace `tokenizer.json` the user installs (the packaging docs
/// already ship an empty `resources/tokenizers` for exactly that).
pub fn count_tokens_for_budget(text: &str) -> usize {
    if crate::tokenizer::is_exact() {
        crate::tokenizer::count_active(text)
    } else {
        crate::context_budget::estimate_tokens(text)
    }
}

/// Tokens of one message (content, name and any tool-call payload).
pub(super) fn plan_tokens(message: &ChatMessage) -> usize {
    let mut tokens = count_tokens_for_budget(&message.content);
    if let Some(name) = &message.name {
        tokens = tokens.saturating_add(count_tokens_for_budget(name));
    }
    for call in &message.tool_calls {
        tokens = tokens.saturating_add(count_tokens_for_budget(&call.name));
        tokens = tokens.saturating_add(count_tokens_for_budget(&call.arguments.to_string()));
    }
    tokens
}

/// Tokens a request spends before the first message: the system prompt, every
/// tool schema on the wire, and a small reserve for the wrap-up notice.
///
/// This is the **uncompressible floor**. Compaction only ever removes history,
/// so a window that does not exceed this floor cannot be served by any amount of
/// compaction — the loop must refuse to start rather than spin.
/// The transcript budget a compaction round should aim at.
///
/// `window - floor - 64`, and `None` when that leaves less than 512 tokens:
/// below that a "compacted" transcript cannot answer anything, so the honest
/// move is to fail the turn rather than summarise the whole task into nothing.
pub fn compaction_target(window: usize, floor: usize) -> Option<usize> {
    let fits = window.saturating_sub(floor).saturating_sub(64);
    // v3.0 R11-B1: aim BELOW the window, not at it.
    //
    // R2-A targeted `window - floor - 64`, which is the most history that can
    // still fit. That was right while a turn compacted once: nothing came
    // after it. With rounds now paced by COMPACTION_COOLDOWN_STEPS, a target
    // that close to the ceiling leaves no room for the steps between rounds,
    // so the transcript overflows again long before the next round is due and
    // the turn dies on the window anyway. Compacting to the 70% line leaves
    // the gap between 70% and the 85% trigger as headroom for exactly those
    // steps.
    let paced = window.saturating_mul(70) / 100;
    let target = fits.min(paced);
    (target >= 512).then_some(target)
}

/// v3.0 R11-B2: what the TOOL DECLARATIONS cost on the wire.
///
/// The compaction threshold used to count only the messages, so the schemas
/// every request carries were invisible: on a small window a turn of
/// lightweight steps (a 40-token write_file receipt per step) added up to
/// nothing and the 85% line was never reached. Same estimator as the floor,
/// because it is the same cost.
pub fn tool_declaration_tokens(specs: &[crate::tool::ToolSpec]) -> usize {
    let mut tokens = 0usize;
    for s in specs {
        tokens = tokens.saturating_add(count_tokens_for_budget(&s.name));
        tokens = tokens.saturating_add(count_tokens_for_budget(&s.description));
        tokens = tokens.saturating_add(count_tokens_for_budget(&s.parameters.to_string()));
    }
    tokens
}

pub fn prompt_floor_tokens(system_prompt: &str, specs: &[crate::tool::ToolSpec]) -> usize {
    let tokens =
        count_tokens_for_budget(system_prompt).saturating_add(tool_declaration_tokens(specs));
    // The wrap-up notice and the compaction marker each cost tokens; 64 covers
    // both without turning into a fudge factor for the whole budget.
    tokens.saturating_add(64)
}

/// Estimated tokens of a whole request.
///
/// An OPTIMISTIC estimate (see context_budget): the loop treats Warn as "start
/// trimming", not "plenty of room".
pub fn context_used_tokens(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(plan_tokens(m)))
}

/// The number the BUDGET DECISION uses: [`context_used_tokens`] plus the
/// documented margin.
///
/// v3.0.6. The raw estimate under-counts code, JSON and logs by about a quarter,
/// which is the wrong direction for a budget: the loop believes it has room it
/// does not have, compacts late, and the provider rejects the request at 100%.
/// `context_used_tokens` stays exactly what it was (its callers and tests pin
/// that), and everything that DECIDES uses this one.
pub fn context_used_tokens_conservative(messages: &[ChatMessage]) -> usize {
    let raw = context_used_tokens(messages);
    // v3.0.6 M5: the margin exists to cover ESTIMATE error. An exact count has
    // none to cover, so applying it there would only throw away budget.
    if crate::tokenizer::is_exact() {
        raw
    } else {
        crate::context_budget::with_margin(raw)
    }
}

/// The context_pressure event for this request, or None when calm.
///
/// This is the exact wiring point the loop calls before every request: the
/// threshold decision stays in context_budget::pressure and the wire spelling
/// in event::PressureWire; this function only joins them.
pub fn context_pressure_event(used: usize, window: usize) -> Option<LoopEvent> {
    context_pressure_event_with(used, window, &crate::context_budget::Thresholds::default())
}

/// [`context_pressure_event`] with this run's own thresholds.
pub fn context_pressure_event_with(
    used: usize,
    window: usize,
    thresholds: &crate::context_budget::Thresholds,
) -> Option<LoopEvent> {
    let pressure = crate::context_budget::pressure_with(
        used,
        &crate::context_budget::Budget::new(window),
        thresholds,
    );
    let pressure = PressureWire::from_pressure(pressure)?;
    Some(LoopEvent::ContextPressure {
        pressure,
        used: used as u64,
        window: window as u64,
    })
}

impl CompactLevel {
    /// The context_compacted reason for this level.
    pub fn reason(self) -> CompactReason {
        match self {
            // A reset is still the budget triggering it, not the user.
            Self::Auto | Self::Reset => CompactReason::Auto,
        }
    }
}

/// v3.0 R9-H3-1: cap ONE tool result for the model context, marking the cut.
///
/// The marker names both numbers, so a reader can tell "200000 of 209715200"
/// from "the tool returned nothing". A result at or under the cap is returned
/// unchanged (no marker, no copy of the body's meaning).
pub fn cap_for_context(result: &str) -> String {
    let total = result.chars().count();
    if total <= MAX_MODEL_TOOL_RESULT_CHARS {
        return result.to_string();
    }
    let kept: String = result.chars().take(MAX_MODEL_TOOL_RESULT_CHARS).collect();
    format!(
        "{kept}\n\n[Close] tool result truncated: showing the first \
         {MAX_MODEL_TOOL_RESULT_CHARS} of {total} characters. Narrow the \
         request (head/tail/grep) rather than re-reading it whole."
    )
}
