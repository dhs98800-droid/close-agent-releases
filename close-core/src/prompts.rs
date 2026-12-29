//! Prompt engineering assets for Close Agent: the compaction summary template,
//! the maximum-steps wrap-up prompt, the plan-mode reminder and the
//! plan->build switch reminder. Every line here is written for Close.

/// P26: compaction summary template. The model must reproduce this Markdown
/// structure exactly; used both for the first compaction and for every chained
/// update.
pub const SUMMARY_TEMPLATE: &str = "Output the Markdown structure inside <template>, keeping the section order and omitting the tags.
<template>
## Objective
- [one or two sentences on what the user is trying to accomplish]

## Important Details
- [constraints, decisions, facts needed to continue, or \"(none)\"]

## Work State
### Completed
- [finished work (note which checks ran or were not run), or \"(none)\"]

### Active
- [current work or investigation, or \"(none)\"]

### Blocked
- [blockers, failing commands or unknowns, or \"(none)\"]

## Next Move
1. [immediate concrete action, or \"(none)\"] 
2. [next action if known, or \"(none)\"]

## Relevant Files
- [path: why it matters, or \"(none)\"] 
</template>

Rules:
- Keep every section, even when empty. Use terse bullets, not prose.
- Preserve exact paths, symbols, commands, error strings, URLs and identifiers.
- Do not mention the summary process or compaction.";

/// P26: chained-update instructions. `<prior-summary>` is discarded after each
/// compaction — anything the model does not carry forward is lost.
pub const SUMMARY_UPDATE_INSTRUCTIONS: &str = "The <prior-summary> covers everything before the <conversation>. Write a new summary combining both; anything not carried forward is lost.
- Carry forward objectives, constraints, decisions and parallel workstreams from <prior-summary> even if the conversation omits them. Drop only what is finished and no longer needed.
- The conversation is newer: where they conflict, the conversation wins.
- Add new progress, decisions and context. Move completed work to Completed. Update Objective and Next Move.";

/// P26: output-token cap for one summary generation.
pub const SUMMARY_OUTPUT_TOKENS: u32 = 4_096;
/// P26: tool-result text is truncated to this many chars inside the compaction
/// conversation.
pub const SUMMARY_TOOL_OUTPUT_MAX_CHARS: usize = 2_000;

/// Build the compaction prompt for one LLM call.
///
/// First compaction: `<conversation>` + a "create a new summary" instruction +
/// the template. Chained compaction: same conversation + `<prior-summary>` +
/// update instructions + the template.
pub fn build_summary_prompt(conversation: &str, previous_summary: Option<&str>) -> String {
    let conv = format!(
        "Here is the conversation so far:\n- [user constraints, granted or refused approvals, and paths/actions the user forbade - preserve across compaction, or \"(none)\"]\n\n<conversation>\n{conversation}\n</conversation>"
    );
    match previous_summary {
        None => format!(
            "{conv}\n\nCreate a new anchored summary from the conversation history in the <conversation> tags above so another coding agent can continue the work.\n\n{SUMMARY_TEMPLATE}"
        ),
        Some(prior) => format!(
            "{conv}\n\nHere is the summary of the conversation before the <conversation> above:\n\n<prior-summary>\n{prior}\n</prior-summary>\n\n{SUMMARY_UPDATE_INSTRUCTIONS}\n\n{SUMMARY_TEMPLATE}"
        ),
    }
}

/// v1.0.57: authoritative termination contract. The agent loop ends a turn ONLY
/// when the model emits the explicit `[DONE]` marker; every other turn continues.
/// Injected by `build_system_prompt` so the rule is always present, even when a
/// caller overrides the default system prompt text. This is the ONE place the
/// rule is stated for the model — there is deliberately no keyword word-list.
///
/// v1.0.104 (audit **C-02 / P3-1 / PROMPT-AUDIT §2**): the grammar here, the
/// parser in `close-core/src/verdict.rs` and the manual's §3 are now ONE
/// grammar, quoted verbatim. 1.0.104's parser matched the token ANYWHERE in
/// the reply, so `"the task is [done]"` and `"I will now output [DONE] as
/// instructed."` both settled the turn — a false positive that ends the task
/// silently. The marker must be the LAST non-empty line, ALONE.
///
/// `tests/prompt_parity.rs` extracts the literal from this constant and asserts
/// that the parser accepts that exact literal and rejects every near-miss, so
/// prompt/parser drift becomes a test failure instead of a production bug.
pub const DONE_CONTRACT: &str = "Last non-empty line, alone: [DONE] when the request is handled, [BLOCKED] when only the user can unblock it, [FAILED] when you could not finish. [DONE] marks only that your reply is finished, not that checks ran.";

/// v1.0.104 (audit **C-09 / P3-3**): the maximum-steps wrap-up prompt.
///
/// 1.0.104 asserted a FALSE premise ("You have completed your work") and
/// threatened the model ("Any attempt to use tools is a critical violation").
/// It was also unreachable, because `max_steps` was `usize::MAX` — so it was
/// pure latent risk. It now states what is actually true (the step limit was
/// reached) and asks for an honest account of what is done and what is not.
/// A model that is told "you have completed your work" produces a summary that
/// claims completion — the exact fabrication the contract forbids.
pub const MAX_STEPS_PROMPT: &str = "STEP LIMIT REACHED

The step limit for this task is reached; the task may not be finished. State honestly what is done and what is not.

1. Do NOT make any tool calls.
2. Reply with a final summary of the real state:
## Completed
- [what is actually done, and which checks ran (if any)]

## Remaining
- [what is not done]

## Next
- [what the user can do next]

Do not fabricate tool errors.";

/// P26: plan-mode system reminder for Close's toolset (`spawn_agent`
/// explore/general, `ask_user`, `write_file` to `plans/*.md`,
/// `[PLAN_COMPLETE: path]` marker). `{plan_info}` is replaced with the plan-file
/// path guidance.
pub fn plan_mode_prompt(plan_info: &str) -> String {
    format!(
        "<system-reminder>\nPlan mode is active. Do not execute yet: no edits except the plan file, no non-read-only tools, no system changes. This overrides other instructions.\n\n## Plan File Info:\n{plan_info}\nBuild the plan by writing or editing this file; it is the only writable file. All other actions are READ-ONLY.\n\n## Workflow\n1. Understand: read the code and use ask_user for ambiguity. Use up to 3 explore agents in parallel when scope is unclear, or 1 when the files are known.\n2. Design: launch 1 general agent with context, requirements and constraints to draft an implementation plan.\n3. Review: read the critical files, check the plan against the user's request, and raise open questions.\n4. Write the final plan to the plan file: the chosen approach, critical files to modify, and a verification section.\n5. Finish: end your turn with the marker [PLAN_COMPLETE: plans/xxx.md]. End your turn only after a question or that marker.\n</system-reminder>"
    )
}

/// P26: plan→build transition reminder.
pub const BUILD_SWITCH_PROMPT: &str = "<system-reminder>
The operational mode changed from plan to build. You are no longer in read-only mode: file changes, shell commands and tools are available.
</system-reminder>";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_compaction_prompt_has_template_no_prior() {
        let p = build_summary_prompt("conversation here", None);
        assert!(p.contains("<conversation>"));
        assert!(p.contains("conversation here"));
        assert!(p.contains("Create a new anchored summary"));
        assert!(p.contains(SUMMARY_TEMPLATE));
        assert!(!p.contains("<prior-summary>"), "no prior on first compaction");
        assert!(!p.contains(SUMMARY_UPDATE_INSTRUCTIONS), "no update instructions on first compaction");
    }

    #[test]
    fn chained_compaction_prompt_has_prior_and_update() {
        let p = build_summary_prompt("more conversation", Some("old summary text"));
        assert!(p.contains("<prior-summary>"));
        assert!(p.contains("old summary text"));
        assert!(p.contains(SUMMARY_UPDATE_INSTRUCTIONS));
        assert!(p.contains(SUMMARY_TEMPLATE));
        assert!(p.contains("more conversation"));
        // The conversation must precede the prior-summary.
        let c = p.find("<conversation>").unwrap();
        let u = p.find("<prior-summary>").unwrap();
        assert!(c < u, "conversation must come before prior-summary");
    }

    #[test]
    fn summary_template_keeps_all_sections() {
        for section in [
            "## Objective",
            "## Important Details",
            "## Work State",
            "### Completed",
            "### Active",
            "### Blocked",
            "## Next Move",
            "## Relevant Files",
        ] {
            assert!(SUMMARY_TEMPLATE.contains(section), "template missing {section}");
        }
    }

    #[test]
    fn plan_mode_prompt_injects_plan_info_and_keeps_rules() {
        let p = plan_mode_prompt("Default plan file: plans/x.md");
        assert!(p.contains("plans/x.md"), "plan info injected");
        assert!(p.contains("READ-ONLY"), "read-only rule present");
        assert!(p.contains("[PLAN_COMPLETE: plans/xxx.md]"), "completion marker present");
        assert!(p.contains("explore"), "explore agents present");
        assert!(p.contains("ask_user"), "ask_user present");
    }

    #[test]
    fn max_steps_prompt_bans_tools() {
        assert!(MAX_STEPS_PROMPT.contains("Do NOT make any tool calls"));
        assert!(MAX_STEPS_PROMPT.contains("final summary"));
    }

    #[test]
    fn build_switch_prompts_mode_change() {
        assert!(BUILD_SWITCH_PROMPT.contains("plan to build"));
        assert!(BUILD_SWITCH_PROMPT.contains("no longer in read-only mode"));
    }
}
