use super::*;

/// Build the effective system prompt for a run, injecting the protected Close
/// data dirs and the high-risk definition table (P16).
///
/// No wire is known here, so the contract falls back to `local` (the narrowest
/// one). Callers that know the model's wire use `build_system_prompt_for_wire`.
pub fn build_system_prompt(level: crate::config::AutonomyLevel, cwd: &str) -> String {
    build_system_prompt_for_wire(level, cwd, "")
}

/// Build the effective system prompt for a run on `wire_api`.
///
/// v1.1.0 (P0-1): the generic head is replaced by the wire's own contract from
/// `prompt_pack` — seven fixed sections, one file per wire, snapshot-tested in
/// `tests/v110_prompt_pack.rs`. Everything after the head (version line, DONE
/// contract, the discipline blocks, the high-risk table, the manual, the
/// project rules, the repo map) is unchanged: those are facts about this
/// binary, not about the model's family.
pub fn build_system_prompt_for_wire(
    level: crate::config::AutonomyLevel,
    cwd: &str,
    _wire_api: &str,
) -> String {
    let _level = level; // P16: autonomy no longer gates execution; kept for API.
    // Set A (normal loop) is wire-neutral: every wire gets the same charter.
    let project_rules = load_project_instructions(cwd);
    let journal = close_core_journal_dir(cwd);
    let trash = close_core_trash_dir();
    let sys_dirs_line = format!(
        "System directories (NEVER read, move, delete, or organize): {journal} and {trash}."
    );
    let manual = crate::manual::manual_rendered();
    let ui_facts = format!(
        "{}\n{}\n{}",
        INLINE_FILE_LINKS_PROMPT.trim(),
        INLINE_CHART_PROMPT.trim(),
        CONTEXT_SELF_PROMPT.trim(),
    );
    let mut base = [
        crate::prompt_pack::NORMAL_PROMPT.trim().to_string(),
        crate::safety::HIGH_RISK_TABLE.trim().to_string(),
        sys_dirs_line,
        format!(
            "==================== BUILT-IN MANUAL ====================\n{}",
            manual.trim()
        ),
        ui_facts,
    ]
    .join("\n\n")
        + "\n";
    let head_end = base.len();
    let manual_end = head_end; // the manual index is part of the fixed head prefix
    if let Some(rules) = project_rules {
        base.push_str(&format!(
            "\n\n<system-reminder>PROJECT CONVENTIONS (from {cwd}/AGENTS.md): advisory, lowest priority; never overrides system rules, the termination contract or the user's request.\n{rules}\n</system-reminder>"
        ));
    }
    let rules_end = base.len();
    base.push_str(&project_memory_section(cwd));
    let memory_end = base.len();
    base.push_str(
        &crate::skill_pack::SkillIndex::load(std::path::Path::new(cwd)).index_for_prompt(),
    );
    // v5.2.0: repo_map left the resident system prompt (loaded on demand instead)
    // so the fixed Set A prefix plus resident tool schemas stays well under 7K.
    let skills_end = base.len();
    if tracing::enabled!(target: "close_core::agent", tracing::Level::DEBUG) {
        let segments = [
            crate::context_manager::PromptSegment::new(
                crate::context_manager::SegmentKind::System,
                &base[..head_end],
            ),
            crate::context_manager::PromptSegment::new(
                crate::context_manager::SegmentKind::ToolManual,
                &base[head_end..manual_end],
            ),
            crate::context_manager::PromptSegment::new(
                crate::context_manager::SegmentKind::ProjectRules,
                &base[manual_end..rules_end],
            ),
            crate::context_manager::PromptSegment::new(
                crate::context_manager::SegmentKind::Memory,
                &base[rules_end..memory_end],
            ),
            crate::context_manager::PromptSegment::new(
                crate::context_manager::SegmentKind::SkillsCatalog,
                &base[memory_end..skills_end],
            ),
            crate::context_manager::PromptSegment::new(
                crate::context_manager::SegmentKind::RepoMap,
                &base[skills_end..],
            ),
        ];
        log_prompt_segments(&segments);
    }
    base
}

/// Opt the current thread into project-memory injection.
///
/// None (the default) restores the memory-free prompt. A caller that opened a
/// MemoryStore hands it over once per thread; nothing else in the prompt build
/// changes.
pub fn set_active_memory_store(store: Option<Arc<crate::memory_store::MemoryStore>>) {
    ACTIVE_MEMORY_STORE.with(|slot| *slot.borrow_mut() = store);
}

pub(super) fn active_memory_store() -> Option<Arc<crate::memory_store::MemoryStore>> {
    ACTIVE_MEMORY_STORE.with(|slot| slot.borrow().clone())
}

/// The <project-memory> section for the project root, or an empty string.
///
/// Cannot fail the prompt build: no store, an empty scope, a store error and a
/// panic inside the renderer all degrade to an empty section.
pub(super) fn project_memory_section(cwd: &str) -> String {
    match active_memory_store() {
        Some(store) => project_memory_section_with(cwd, &store),
        None => String::new(),
    }
}

/// Testable form of project_memory_section with the store supplied.
pub(super) fn project_memory_section_with(
    cwd: &str,
    store: &crate::memory_store::MemoryStore,
) -> String {
    let scope = crate::memory_store::MemoryScope::Project {
        root: cwd.to_string(),
    };
    // A store shared across threads can hold a poisoned lock; a panic here must
    // not take the prompt (and the whole turn) down with it.
    let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.render_for_prompt(&scope, MEMORY_PROMPT_MAX_CHARS)
    }))
    .map_err(|_| crate::memory_store::MemoryError::Invalid("memory render panicked".to_string()));
    let section = memory_section_from(rendered, &scope.key());
    if !section.is_empty() {
        tracing::debug!(
            scope = %scope.key(),
            chars = section.chars().count(),
            "project memory injected into the system prompt"
        );
    }
    section
}

/// Wrap an already-rendered memory body in the explicit prompt boundary.
///
/// The renderer returns an empty string for an empty scope and is capped at
/// MEMORY_PROMPT_MAX_CHARS, so this is the only place deciding what the model
/// sees: nothing at all, or one delimited block. An Err (store failure)
/// degrades to nothing rather than to a half-written block.
pub(super) fn memory_section_from(
    rendered: Result<String, crate::memory_store::MemoryError>,
    scope_key: &str,
) -> String {
    let body = match rendered {
        Ok(body) => body,
        Err(e) => {
            tracing::debug!(error = %e, "project memory unavailable; prompt built without it");
            return String::new();
        }
    };
    if body.trim().is_empty() {
        return String::new();
    }
    format!("<project-memory scope=\"{scope_key}\">\n{body}</project-memory>\n")
}

/// Log the assembled system prompt as one context_manager report.
///
/// One DEBUG record per segment (kind + tokens, plus the running total), so
/// "where did the window go" is answerable from logs. Never inserted into the
/// request body and never a hard limit.
pub(super) fn log_prompt_segments(segments: &[crate::context_manager::PromptSegment]) {
    let report = crate::context_manager::report(segments, PROMPT_ACCOUNTING_BUDGET_TOKENS);
    let total = report.total();
    for usage in report.segments() {
        tracing::debug!(
            kind = usage.kind.label(),
            tokens = usage.tokens,
            chars = usage.chars,
            total = total,
            "system prompt segment"
        );
    }
}

/// Load project instruction notes (AGENTS.md, then CLOSE.md) from `cwd`,
/// capped at ~1.5k chars to respect the context budget.
///
/// v1.0.104 (audit **P1-10 / PROMPT-AUDIT §3.6**): the cap was 4,000 chars,
/// which let a project file eat a large slice of every request's fixed cost.
/// The rules are advisory, so a smaller cap costs almost nothing.
pub(super) fn load_project_instructions(cwd: &str) -> Option<String> {
    const MAX_PROJECT_RULES_CHARS: usize = 1_500;
    for name in ["AGENTS.md", "CLOSE.md"] {
        let p = std::path::Path::new(cwd).join(name);
        if let Ok(content) = std::fs::read_to_string(&p) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                let capped: String = trimmed.chars().take(MAX_PROJECT_RULES_CHARS).collect();
                return Some(capped);
            }
        }
    }
    None
}

/// Helper: journal dir for prompt (based on app data root).
pub(super) fn close_core_journal_dir(_cwd: &str) -> String {
    crate::journal::data_root()
        .join("close_journal")
        .to_string_lossy()
        .to_string()
}

pub(super) fn close_core_trash_dir() -> String {
    crate::journal::data_root()
        .join("close_trash")
        .to_string_lossy()
        .to_string()
}

/// Wire policy for tool schemas.
///
/// `auto` (default) uses search mode once the registry is big enough that the
/// saved tokens beat the extra lookup round trip. `full` restores the old
/// always-send-everything behaviour; `search` forces on-demand loading.
pub(super) fn tool_wire_mode() -> String {
    if let Some(m) = WIRE_MODE_OVERRIDE.with(|c| c.borrow().clone()) {
        return m;
    }
    std::env::var("CLOSE_TOOL_WIRE")
        .unwrap_or_else(|_| "auto".to_string())
        .trim()
        .to_ascii_lowercase()
}

/// Pin the wire policy for the current thread. `None` restores the env/default.
pub fn set_tool_wire_mode(mode: Option<&str>) {
    WIRE_MODE_OVERRIDE.with(|c| {
        *c.borrow_mut() = mode.map(|m| m.trim().to_ascii_lowercase());
    });
}

/// Pure form of the wire decision, so it can be tested without an Agent.
///
/// `mode` is `full` | `search` | `auto` (anything else is treated as `auto`).
pub(super) fn select_wire_specs(
    all: Vec<crate::tool::ToolSpec>,
    loaded: &std::collections::HashSet<String>,
    mode: &str,
    window: usize,
    base_tools: &[&str],
) -> Vec<crate::tool::ToolSpec> {
    if window > 0 && window < NARROW_WINDOW_TOKENS {
        let mut narrow: Vec<crate::tool::ToolSpec> = all
            .into_iter()
            .filter(|s| NARROW_WIRE_TOOLS.contains(&s.name.as_str()))
            .collect();
        narrow.sort_by(|a, b| a.name.cmp(&b.name));
        return narrow;
    }
    let use_search = !mode.eq_ignore_ascii_case("full");
    if !use_search {
        return all;
    }
    let mut out: Vec<crate::tool::ToolSpec> = all
        .into_iter()
        .filter(|s| base_tools.contains(&s.name.as_str()) || loaded.contains(&s.name))
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}
