use super::*;

/// Char-safe clip: slicing a &str by byte index panics on a multi-byte
/// boundary, and this runs on transcripts full of Chinese.
pub(super) fn clip_chars(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut out: String = t.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

pub(super) fn push_unique(bucket: &mut Vec<String>, value: String, cap: usize) {
    let v = value.trim().to_string();
    if v.is_empty() || bucket.len() >= cap || bucket.iter().any(|x| x == &v) {
        return;
    }
    bucket.push(v);
}

pub(super) fn first_line(s: &str) -> String {
    s.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Tokens that look like filesystem paths, so the resumed turn knows which files
/// were in play without re-reading the transcript.
pub(super) fn collect_paths(text: &str, out: &mut Vec<String>) {
    for raw in text.split(|c: char| {
        c == ' '
            || c == '\n'
            || c == '"'
            || c == ','
            || c == ':'
            || c == ';'
            || c == '('
            || c == ')'
    }) {
        let t = raw.trim();
        let looks = t.chars().count() > 3
            && t.contains('/')
            && !t.starts_with("http")
            && !t.contains("://")
            && t.chars()
                .next()
                .map(|c| c == '/' || c == '.' || c.is_ascii_alphabetic())
                .unwrap_or(false);
        if looks {
            // v3.0.6: the collector's cap and the ledger's cap (LEDGER_MAX_FILES)
            // disagreed - 12 vs 16 - so the file ledger could never hold the
            // sixteen files it is documented to hold: push_unique refuses once
            // the SHARED bucket reaches 12, whatever the caller asked for.
            push_unique(out, t.to_string(), LEDGER_MAX_FILES);
        }
    }
}

pub(super) fn cp_section(label: &str, body: &str) -> String {
    let b = body.trim();
    let body = if b.is_empty() { "(none)" } else { b };
    format!("## {label}\n{body}\n\n")
}

impl DecisionLedger {
    /// Fold one more message in. `Role::System` messages are handled by
    /// [`Self::parse`] — a checkpoint is parsed, never scanned for keywords,
    /// because its text is already a ledger.
    pub(super) fn absorb(&mut self, message: &ChatMessage) {
        let text = message.content.trim();
        if text.is_empty() {
            return;
        }
        match message.role {
            crate::provider::Role::User => {
                for line in directive_lines(text) {
                    push_ledger(&mut self.decisions, line, LEDGER_MAX_DECISIONS);
                }
                // An unanswered question is a decision the model must not
                // re-litigate: keep the user's own words.
                if text.ends_with('?') || text.ends_with('\u{ff1f}') {
                    push_ledger(
                        &mut self.open_questions,
                        first_line(text),
                        LEDGER_MAX_QUESTIONS,
                    );
                }
            }
            crate::provider::Role::Assistant => {
                for line in decision_lines(text) {
                    push_ledger(&mut self.decisions, line, LEDGER_MAX_DECISIONS);
                }
                for call in &message.tool_calls {
                    collect_paths(&call.arguments.to_string(), &mut self.files);
                }
            }
            crate::provider::Role::Tool => {
                collect_paths(text, &mut self.files);
            }
            crate::provider::Role::System => {}
        }
        self.files.truncate(LEDGER_MAX_FILES);
    }

    /// Read a previous checkpoint back out of its text.
    ///
    /// This is what makes the ledger survive a SECOND round: the checkpoint is a
    /// message like any other when the next round folds it, and losing it would
    /// mean a long task forgets everything older than the last fold.
    pub fn parse(checkpoint: &str) -> Self {
        let mut out = Self::default();
        let mut in_section = false;
        let mut section = "";
        for line in checkpoint.lines() {
            let trimmed = line.trim();
            if let Some(label) = trimmed.strip_prefix("## ") {
                section = match label.trim() {
                    "Key Decisions" => "d",
                    "Pending User Asks" => "q",
                    "Critical Context & Relevant Files" => "f",
                    _ => "",
                };
                in_section = !section.is_empty();
                continue;
            }
            if !in_section {
                continue;
            }
            if trimmed.is_empty() || trimmed == "(none)" {
                continue;
            }
            let body = ledger_entry_body(trimmed);
            if body.is_empty() {
                continue;
            }
            match section {
                "d" => push_ledger(&mut out.decisions, body, LEDGER_MAX_DECISIONS),
                "q" => push_ledger(&mut out.open_questions, body, LEDGER_MAX_QUESTIONS),
                "f" => push_ledger(&mut out.files, body, LEDGER_MAX_FILES),
                _ => {}
            }
        }
        out
    }

    /// Merge another ledger in, keeping this one's order and dropping repeats.
    pub(super) fn merge(&mut self, other: Self) {
        for d in other.decisions {
            push_ledger(&mut self.decisions, d, LEDGER_MAX_DECISIONS);
        }
        for q in other.open_questions {
            push_ledger(&mut self.open_questions, q, LEDGER_MAX_QUESTIONS);
        }
        for f in other.files {
            push_ledger(&mut self.files, f, LEDGER_MAX_FILES);
        }
    }

    /// The three section bodies, in the checkpoint's own order.
    pub(super) fn render(&self) -> (String, String, String) {
        (
            render_ledger(&self.decisions, LEDGER_DECISION_PREFIX),
            render_ledger(&self.open_questions, LEDGER_QUESTION_PREFIX),
            render_ledger(&self.files, LEDGER_FILE_PREFIX),
        )
    }
}

/// One ledger line: `D1: <verbatim text>`. The index makes the order visible and
/// lets a reader (or a test) count entries without guessing.
pub(super) fn render_ledger(entries: &[String], prefix: &str) -> String {
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| format!("{prefix}{}: {}", i + 1, e))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Strip the `D1: ` / `Q2: ` / `F3: ` marker from a checkpoint line.
pub(super) fn ledger_entry_body(line: &str) -> String {
    let mut chars = line.chars();
    let Some(prefix) = chars.next() else {
        return String::new();
    };
    if !matches!(prefix, 'D' | 'Q' | 'F') {
        return line.to_string();
    }
    let rest: String = chars.collect();
    let Some((index, body)) = rest.split_once(':') else {
        return line.to_string();
    };
    if index.trim().parse::<usize>().is_ok() {
        body.trim().to_string()
    } else {
        line.to_string()
    }
}

/// Add one entry, verbatim, clipped only at the entry cap.
pub(super) fn push_ledger(bucket: &mut Vec<String>, value: impl AsRef<str>, cap: usize) {
    let v = clip_chars(value.as_ref().trim(), LEDGER_ENTRY_CHARS);
    if v.is_empty() || bucket.iter().any(|x| x == &v) {
        return;
    }
    // v3.0.6 (P1): a full ledger used to REFUSE new entries, so the twelve it
    // kept were the twelve OLDEST decisions and every decision taken since then
    // was silently dropped — on a long turn, exactly the ones the next step
    // needs. Evict the oldest instead: the ledger is a rolling record, not a
    // first-twelve museum.
    while bucket.len() >= cap && !bucket.is_empty() {
        bucket.remove(0);
    }
    bucket.push(v);
}

/// Lines in a USER message that state a rule or a decision.
pub(super) fn directive_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let low = line.to_ascii_lowercase();
        let hit = [
            "\u{5fc5}\u{987b}",
            "\u{4e0d}\u{8981}",
            "\u{7981}\u{6b62}",
            "\u{53ea}\u{80fd}",
            "\u{52a1}\u{5fc5}",
            "\u{5c31}\u{7528}",
            "\u{7528}\u{8fd9}\u{4e2a}",
            "\u{51b3}\u{5b9a}",
            "\u{6539}\u{6210}",
            "\u{6539}\u{4e3a}",
        ]
        .iter()
        .any(|k| line.contains(k))
            || [
                "must",
                "never",
                "only use",
                "do not",
                "don't",
                "let's use",
                "use this",
                "decided",
            ]
            .iter()
            .any(|k| low.contains(k));
        if hit {
            push_ledger(&mut out, line, 6);
        }
    }
    out
}

/// Lines in an ASSISTANT message that record a decision.
pub(super) fn decision_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let low = line.to_ascii_lowercase();
        let hit = [
            "\u{51b3}\u{5b9a}",
            "\u{9009}\u{62e9}",
            "\u{91c7}\u{7528}",
            "\u{6539}\u{4e3a}",
            "\u{6539}\u{4e3a}\u{4f7f}\u{7528}",
            "\u{5b9a}\u{4e3a}",
            "\u{786e}\u{5b9a}\u{4f7f}\u{7528}",
            "\u{6539}\u{7528}",
        ]
        .iter()
        .any(|k| line.contains(k))
            || [
                "decided",
                "chose",
                "we will use",
                "instead of",
                "switching to",
                "going with",
            ]
            .iter()
            .any(|k| low.contains(k));
        if hit {
            push_ledger(&mut out, line, 6);
        }
    }
    out
}

/// A loss-aware checkpoint of the folded history.
///
/// Deterministic and offline: no model call, no clock, no filesystem. All eight
/// sections are always present, in order — a missing section is a bug the next
/// turn pays for.
pub fn checkpoint_summary(messages: &[ChatMessage], indices: &[usize]) -> String {
    checkpoint_summary_with_strategy(messages, indices, None)
}

/// v3.0.6: the checkpoint plus the turn's dead-end ledger.
///
/// The ledger is an in-memory local of the loop, so a compaction round would
/// otherwise erase the one fact the next steps need: which roads already failed.
/// Its lines ride at the TOP of the Blockers section (which is exactly what they
/// are) and are parsed back by strategy::StrategyLedger::restore — MAST's
/// "context loss" failure mode (FM-1.4, arXiv:2503.13657 §5.1) is what this
/// avoids.
pub fn checkpoint_summary_with_strategy(
    messages: &[ChatMessage],
    indices: &[usize],
    strategy: Option<&crate::strategy::StrategyLedger>,
) -> String {
    let mut goal = String::new();
    let mut constraints: Vec<String> = Vec::new();
    let mut done: Vec<String> = Vec::new();
    let mut state = String::new();
    // The strategy ledger goes first: it is machine-readable (X1: ...) and the
    // equal-share clip keeps the head, so it survives a tight budget.
    let strategy_lines: Vec<String> = strategy.map(|s| s.checkpoint_lines()).unwrap_or_default();
    let blocker_cap = 5 + strategy_lines.len();
    let mut blockers: Vec<String> = strategy_lines;
    let mut pending = String::new();
    // v3.0.6: the three lists that must survive are a LEDGER, not three local
    // vectors rebuilt from keywords each round. See `DecisionLedger`.
    let mut ledger = DecisionLedger::default();

    for i in indices {
        let Some(message) = messages.get(*i) else {
            continue;
        };
        let text = message.content.trim();
        // A previous checkpoint is PARSED, not scanned: it already is a ledger,
        // and this is the line that stops round two from forgetting round one.
        // v3.0.6 M3: any role — the checkpoint is a User note.
        if text.starts_with(COMPACT_MARKER) {
            ledger.merge(DecisionLedger::parse(text));
            continue;
        }
        ledger.absorb(message);
        let hits_ledger = false;
        let _ = hits_ledger;
        match message.role {
            crate::provider::Role::User => {
                if goal.is_empty() && !text.is_empty() {
                    goal = clip_chars(text, 400);
                }
                if !text.is_empty() {
                    pending = clip_chars(text, 400);
                }
                for line in text.lines() {
                    let low = line.to_ascii_lowercase();
                    let is_rule = ["\u{5fc5}\u{987b}", "\u{4e0d}\u{8981}", "\u{7981}\u{6b62}", "\u{53ea}\u{80fd}", "\u{52a1}\u{5fc5}"]
                        .iter()
                        .any(|k| line.contains(k))
                        || ["must", "never", "only use", "do not", "don't"]
                            .iter()
                            .any(|k| low.contains(k));
                    if is_rule {
                        push_unique(&mut constraints, clip_chars(line, 160), 6);
                    }
                }
            }
            crate::provider::Role::Assistant => {
                if text.is_empty() {
                    continue;
                }
                let low = text.to_ascii_lowercase();
                if text.contains("\u{5b8c}\u{6210}") || text.contains("\u{5df2}\u{4ea4}\u{4ed8}") || low.contains("done") {
                    push_unique(&mut done, clip_chars(&first_line(text), 160), 6);
                }
                // Decisions and files come from `ledger.absorb` above; the
                // narrative section only needs the running state.
                state = clip_chars(text, 240);
            }
            crate::provider::Role::Tool => {
                let low = text.to_ascii_lowercase();
                let failed = low.contains("error")
                    || low.contains("failed")
                    || low.contains("panic")
                    || text.contains("\u{5931}\u{8d25}")
                    || text.contains("\u{9519}\u{8bef}")
                    || text.starts_with("[not executed]");
                if failed {
                    push_unique(
                        &mut blockers,
                        clip_chars(&first_line(text), 160),
                        blocker_cap,
                    );
                }
            }
            crate::provider::Role::System => {}
        }
    }

    let (decisions_body, questions_body, files_body) = ledger.render();
    // The open questions are the ledger's; when it has none, the last thing the
    // user said is still the best answer to "what is left".
    let pending_body = if questions_body.is_empty() {
        pending
    } else {
        questions_body
    };
    let header = format!(
        "{COMPACT_MARKER} {} earlier message(s) folded into a loss-aware checkpoint\n\n",
        indices.len()
    );
    // v3.0.6: the three ledger sections are PROTECTED. The clip that keeps the
    // checkpoint inside its slot trims the narrative sections first, so a long
    // Goal can never eat the decision the next turn needs.
    let sections: [(&str, String, bool); 8] = [
        (CHECKPOINT_SECTIONS[0], goal, false),
        (CHECKPOINT_SECTIONS[1], constraints.join("\n"), false),
        (CHECKPOINT_SECTIONS[2], done.join("\n"), false),
        (CHECKPOINT_SECTIONS[3], state, false),
        (CHECKPOINT_SECTIONS[4], blockers.join("\n"), false),
        (CHECKPOINT_SECTIONS[5], decisions_body, true),
        (CHECKPOINT_SECTIONS[6], pending_body, true),
        (CHECKPOINT_SECTIONS[7], files_body, true),
    ];
    let mut out = render_checkpoint(&header, &sections, CHECKPOINT_MAX_CHARS);

    out
}

/// v3.0.6 M1 — the checkpoint text a MODEL-written fold produces.
///
/// The model supplies the four sections AgentFold §3.3 and HiAgent §3.2 ask a
/// folding step to carry (what was done, what it concluded, what is next, what
/// must not be lost); the deterministic ledger is APPENDED, so the files and
/// decisions it collected are still parseable by the NEXT fold
/// (`DecisionLedger::parse` reads those three sections back).
pub fn model_checkpoint_text(
    checkpoint: &crate::tools::context_window::ModelCheckpoint,
    ledger: &DecisionLedger,
    folded: usize,
) -> String {
    let header = format!(
        "{COMPACT_MARKER} {folded} earlier message(s) folded by the model at a subtask boundary\n\n"
    );
    // The deterministic half: a fold must never lose what the ledger already
    // knows, even when the model's summary is terse.
    let (decisions, questions, files) = ledger.render();
    // v3.0.6 (P0): the four model sections and the three ledger sections go
    // through the SAME allocator the deterministic checkpoint uses.
    //
    // The old code assembled the text and then clipped it to CHECKPOINT_MAX_CHARS
    // from the TAIL. A model that wrote a long Done/Conclusion/Next therefore lost
    // exactly what the fold exists to preserve: must_keep and all three ledger
    // sections (measured: sections=1, decisions read back as 0). must_keep is a
    // PROTECTED section here — "do not touch this file" has to survive the fold.
    let sections: [(&str, String, bool); 7] = [
        ("Done", checkpoint.done.clone(), false),
        ("Conclusion", checkpoint.conclusion.clone(), false),
        ("Next", checkpoint.next.clone(), false),
        ("Must keep", checkpoint.must_keep.join("\n"), true),
        (CHECKPOINT_SECTIONS[5], decisions, true),
        (CHECKPOINT_SECTIONS[6], questions, true),
        (CHECKPOINT_SECTIONS[7], files, true),
    ];
    render_checkpoint(&header, &sections, CHECKPOINT_MAX_CHARS)
}

/// P2-61: the UNCLIPPED length of the text `model_checkpoint_text` will build
/// for this checkpoint — header, all section labels, the four model sections
/// and the appended ledger. The `context_checkpoint` tool checks THIS number,
/// not just the sum of the four fields, so a checkpoint it accepts is never
/// silently shortened by the renderer's header/label overhead.
pub fn model_checkpoint_assembled_len(
    checkpoint: &crate::tools::context_window::ModelCheckpoint,
    ledger: &DecisionLedger,
    folded: usize,
) -> usize {
    let header = format!(
        "{COMPACT_MARKER} {folded} earlier message(s) folded by the model at a subtask boundary\n\n"
    );
    let (decisions, questions, files) = ledger.render();
    let sections: [(&str, String); 7] = [
        ("Done", checkpoint.done.clone()),
        ("Conclusion", checkpoint.conclusion.clone()),
        ("Next", checkpoint.next.clone()),
        ("Must keep", checkpoint.must_keep.join("\n")),
        (CHECKPOINT_SECTIONS[5], decisions),
        (CHECKPOINT_SECTIONS[6], questions),
        (CHECKPOINT_SECTIONS[7], files),
    ];
    let mut n = header.chars().count();
    for (label, body) in &sections {
        let b = body.trim();
        let body = if b.is_empty() { "(none)" } else { b };
        n += format!("## {label}\n{body}\n\n").chars().count();
    }
    n
}

/// v3.0.6 M3 — put the checkpoint NEAR THE END of the transcript.
///
/// AgentFold §3.2 builds its context as (1) question, (2) tools, (3) multi-scale
/// state summaries, (4) LATEST INTERACTION — the summaries sit next to the newest
/// turn, not at the front. HiAgent keeps only "the action-observation pairs
/// relevant to the current subgoal" alive. The reason is positional: a fact
/// buried at the head of a long transcript is the fact a model forgets
/// (lost-in-the-middle).
///
/// So the checkpoint message is moved to sit immediately BEFORE the kept tail:
/// the first turn boundary at or after `len - keep_recent`. It is a `Role::System`
/// message with no tool calls, so the move cannot split an assistant/tool pair —
/// but the insertion point is still snapped to a TURN boundary (a user message,
/// or an assistant message without calls) so it never lands inside one.
///
/// Returns the index the checkpoint ended up at, or `None` when the transcript
/// has no checkpoint message.
pub fn place_checkpoint_near_tail(
    messages: &mut Vec<ChatMessage>,
    keep_recent: usize,
) -> Option<usize> {
    let from = messages
        .iter()
        .position(|m| m.content.starts_with(COMPACT_MARKER))?;
    let checkpoint = messages.remove(from);
    let want = messages.len().saturating_sub(keep_recent);
    let mut at = want.min(messages.len());
    // Snap FORWARD to a turn boundary; the checkpoint must not open a turn.
    while at < messages.len() {
        let m = &messages[at];
        let boundary = m.role == crate::provider::Role::User
            || (m.role == crate::provider::Role::Assistant && m.tool_calls.is_empty());
        if boundary {
            break;
        }
        at += 1;
    }
    let at = at.min(messages.len());
    messages.insert(at, checkpoint);
    Some(at)
}

/// Assemble the eight sections under `max` chars, shaving EVERY section on its
/// own boundary.
///
/// v3.0.6: the checkpoint replaces the history it stands for, so it has to fit
/// in that slot. What it must NOT do is spend the slot on the running state and
/// then cut the decisions — the exact failure a long task pays for, because the
/// decision is what the next question depends on.
///
/// v3.0.6 (P0): the trimming is water-filled across sections and line-aware
/// inside them. It used to end in a clip of the assembler's OUTPUT, which cuts
/// from the tail — and the tail is the file ledger. A section header is never
/// removed: the eight labels are the protocol, the prose beside them is not.
pub(super) fn render_checkpoint(
    header: &str,
    sections: &[(&str, String, bool)],
    max: usize,
) -> String {
    let assemble = |bodies: &[String]| {
        let mut out = String::from(header);
        for (i, (label, _, _)) in sections.iter().enumerate() {
            out.push_str(&cp_section(label, &bodies[i]));
        }
        out
    };
    let whole: Vec<String> = sections.iter().map(|(_, body, _)| body.clone()).collect();
    let full = assemble(&whole);
    if full.chars().count() <= max {
        return full;
    }

    // Budget PER SECTION, shaved by water-filling — never a clip of the
    // assembled text.
    //
    // v3.0.6 (P0): the old code gave the protected sections everything they asked
    // for and the narrative ones an equal share of what was left; when the
    // protected part alone overflowed (12 decisions plus 16 files) the share
    // became zero and the LAST RESORT clipped the assembled string from the
    // tail. The tail is exactly where Pending User Asks and Critical Context &
    // Relevant Files live, so a full ledger deleted the file ledger — measured:
    // 8 sections became 6 and the text ended in an ellipsis.
    //
    // The section LIST is the contract; the prose is not. So: start every body at
    // what it needs, re-render, and shave the LARGEST body by the overflow until
    // the text fits. A ledger keeps its entry count (fit_body clips per line), and
    // no step can delete a section header.
    let mut budget: Vec<usize> = whole.iter().map(|b| b.chars().count()).collect();
    // The smallest a body may be shaved to. Eight of these plus the header and
    // the labels stay far below a sane slot, so the loop always terminates.
    const FLOOR: usize = 24;
    for _ in 0..16 {
        let bodies: Vec<String> = whole
            .iter()
            .enumerate()
            .map(|(i, b)| fit_body(b, budget[i]))
            .collect();
        let text = assemble(&bodies);
        let len = text.chars().count();
        if len <= max {
            return text;
        }
        let mut over = len - max;
        // Shave the biggest body first: it is the one that can lose the most
        // without losing its meaning (a twelve-entry ledger, not a two-word
        // running state).
        while over > 0 {
            // P2-61: shave the narrative sections to their floor FIRST; the
            // protected ones (must_keep + the ledger) are touched only when the
            // narrative sections alone cannot make the slot fit.
            let pick_narrative = (0..budget.len())
                .filter(|i| budget[*i] > FLOOR && !sections[*i].2)
                .max_by_key(|i| budget[*i]);
            let pick = pick_narrative.or_else(|| {
                (0..budget.len())
                    .filter(|i| budget[*i] > FLOOR)
                    .max_by_key(|i| budget[*i])
            });
            let Some(i) = pick else {
                break;
            };
            let give = (budget[i] - FLOOR).min(over);
            budget[i] -= give;
            over -= give;
        }
        if over > 0 {
            // Every body is at the floor and it still does not fit: only a slot
            // too small for eight empty sections reaches this. Empty the
            // NARRATIVE bodies (they say "(none)") and keep the protocol.
            for (i, (_, _, keep)) in sections.iter().enumerate() {
                if !*keep {
                    budget[i] = 0;
                }
            }
        }
    }
    let bodies: Vec<String> = whole
        .iter()
        .enumerate()
        .map(|(i, b)| fit_body(b, budget[i]))
        .collect();
    assemble(&bodies)
}

/// Clip ONE section body to the given number of characters, keeping whole LINES.
///
/// Line-aware because the ledger sections are line-oriented: DecisionLedger::parse
/// reads one entry per line, so dropping lines would lose entries. Shortening
/// every line keeps the count and only makes each entry terser. A body that is a
/// single long line behaves like a plain clip.
pub(super) fn fit_body(body: &str, budget: usize) -> String {
    let n = body.chars().count();
    if n <= budget {
        return body.to_string();
    }
    let lines: Vec<&str> = body.lines().collect();
    if lines.len() <= 1 {
        return clip_chars(body, budget);
    }
    // One character of headroom for the newlines we re-join with.
    let per = (budget.saturating_sub(1) / lines.len()).max(2);
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.chars().count() > per {
            out.push_str(&clip_chars(line, per));
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Read the section labels back out of a checkpoint, in order.
pub fn checkpoint_sections(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("## "))
        .map(|l| l.trim().to_string())
        .collect()
}

/// Kept for callers that used the old name; the body is now a checkpoint.
pub fn local_summary(messages: &[ChatMessage], indices: &[usize]) -> String {
    checkpoint_summary(messages, indices)
}

/// v3.0.6: the summary the compaction actually emits, with the ledger folded in.
pub(super) fn local_summary_with_strategy(
    messages: &[ChatMessage],
    indices: &[usize],
    strategy: Option<&crate::strategy::StrategyLedger>,
) -> String {
    checkpoint_summary_with_strategy(messages, indices, strategy)
}

/// Answer calls that were declared but will never run.
///
/// A `break` in the middle of the tool loop used to leave the rest of
/// `assistant.tool_calls` unanswered, which strict providers reject on the NEXT
/// request (see `wire_messages`). One `role=tool` reply per skipped call, in
/// declaration order, is the smallest thing that keeps the pair whole.
pub(super) fn answer_skipped(
    messages: &mut Vec<ChatMessage>,
    calls: &[ModelToolCall],
    reason: &str,
) {
    for call in calls {
        messages.push(ChatMessage::tool(
            call.id.clone(),
            call.name.clone(),
            format!("[not executed] {reason}"),
        ));
    }
}
