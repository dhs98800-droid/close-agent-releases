//! v4.0.1 — the model-visible surface is English and every tool description
//! carries at least one complete English sentence.
//!
//! The model reads: the per-wire contract, the injected manual, the tool index,
//! the `tool_help` answers, the wire summary on every request, the compaction /
//! plan / termination prompts and the skill packs. None of it may contain CJK
//! (the user's own UI and the CLI keep their localized copy; this file covers
//! only what the MODEL sees).
//!
//! Second contract: a tool description is never cut into a fragment or down to
//! a bare name. Every row / summary / help answer keeps the complete first
//! sentence of its description.

use close_core::tool::ToolRegistry;
use close_core::tool_docs::{self, first_sentence, wire_summary, HELP_INDEX_MAX_CHARS};

/// CJK ideographs + CJK symbols/punctuation + full-width forms.
fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3400..=0x4DBF).contains(&u)
            || (0x4E00..=0x9FFF).contains(&u)
            || (0xF900..=0xFAFF).contains(&u)
            || (0x3000..=0x303F).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u)
    })
}

fn assert_english(label: &str, text: &str) {
    assert!(!text.trim().is_empty(), "{label}: empty model-visible text");
    assert!(
        !has_cjk(text),
        "{label}: CJK found in model-visible text: {text}"
    );
}

fn complete_sentence(s: &str) -> bool {
    let t = s.trim_end();
    !t.is_empty()
        && !t.ends_with("...")
        && t.chars()
            .next_back()
            .map(|c| matches!(c, '.' | '!' | '?' | ')' | '`'))
            .unwrap_or(false)
}

fn registry() -> ToolRegistry {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    reg
}

fn walk_descriptions(v: &serde_json::Value, label: &str, out: &mut Vec<String>) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map {
                if k == "description" {
                    if let Some(s) = val.as_str() {
                        assert_english(&format!("{label} parameter description"), s);
                        out.push(s.to_string());
                    }
                }
                walk_descriptions(val, label, out);
            }
        }
        serde_json::Value::Array(items) => {
            for i in items {
                walk_descriptions(i, label, out);
            }
        }
        _ => {}
    }
}

#[test]
fn every_registered_tool_description_is_english_and_a_complete_sentence() {
    let reg = registry();
    let all = reg.specs_all();
    assert_eq!(
        all.len(),
        close_core::tools::BUILTIN_TOOL_NAMES.len(),
        "every built-in (exposed AND hidden) must be covered"
    );
    for spec in &all {
        let label = format!("tool {}", spec.name);
        assert_english(&label, &spec.description);
        let first = first_sentence(&spec.description);
        assert_english(&format!("{label} first sentence"), &first);
        assert!(
            complete_sentence(&first),
            "{label}: first sentence is not complete: {first:?}"
        );
        assert!(
            !first.ends_with('…') && !first.ends_with("..."),
            "{label}: first sentence is truncated: {first:?}"
        );
        let wire = wire_summary(&spec.name, &spec.description);
        assert_english(&format!("{label} wire summary"), &wire);
        assert!(
            wire.chars().count() <= 400,
            "{label}: wire summary is {} chars (cap 400): {wire}",
            wire.chars().count()
        );
        assert!(wire.starts_with(&first), "{label}: wire summary must start with the complete first sentence: {wire}");
        assert!(complete_sentence(&wire), "{label}: wire summary must end on a complete sentence: {wire}");
        assert!(!wire.ends_with("..."), "{label}: wire summary ends with ellipsis: {wire}");
        let mut params = Vec::new();
        walk_descriptions(&spec.parameters, &label, &mut params);
    }
}

#[test]
fn exposed_tool_purposes_fit_the_index_budget_and_keep_their_sentence() {
    let reg = registry();
    for name in close_core::tools::MODEL_EXPOSED_TOOLS {
        let spec = reg.spec(name).unwrap_or_else(|| panic!("{name} is not registered"));
        let first = first_sentence(&spec.description);
        let n = first.chars().count();
        assert!(
            n <= 96,
            "{name}: first sentence is {n} chars (index budget 96): {first}"
        );
        assert!(
            complete_sentence(&first),
            "{name}: first sentence is not complete: {first}"
        );
    }
}

#[test]
fn rendered_tool_catalog_never_truncates_a_purpose() {
    let reg = registry();
    close_core::tool_docs::set_from_registry(&reg);
    let docs = tool_docs::render(&reg);
    assert_english("tool table", &docs.table);
    assert_english("tool index", &docs.index);
    assert_english("tool reference", &docs.reference);

    for spec in &docs.specs {
        let first = first_sentence(&spec.description);
        let label = first.replace('|', "\\|");
        let row = format!("| `{}` | {} |", spec.name, label);
        assert!(
            docs.table.contains(&row),
            "{}: table row is not the complete first sentence (row wanted {row:?})",
            spec.name
        );
        let idx_row = format!("- `{}` — {}", spec.name, first);
        assert!(
            docs.index.contains(&idx_row),
            "{}: index row must carry the full first sentence: {idx_row:?}",
            spec.name
        );
        assert!(
            docs.index.contains(&format!("- `{}` — ", spec.name)),
            "{}: missing purpose in index",
            spec.name
        );
    }
    // No row anywhere is a bare name with no purpose.
    for line in docs.index.lines().filter(|l| l.starts_with("- `")) {
        let (_, purpose) = line
            .split_once(" — ")
            .unwrap_or_else(|| panic!("name-only index row: {line}"));
        assert!(
            complete_sentence(purpose),
            "index row purpose is not a complete sentence: {line}"
        );
    }
}

#[test]
fn tool_help_index_keeps_a_complete_purpose_on_every_row() {
    let reg = registry();
    close_core::tool_docs::set_from_registry(&reg);
    let out = tool_docs::help_index();
    assert_english("tool_help index", &out);
    assert!(out.chars().count() <= HELP_INDEX_MAX_CHARS);
    assert!(!out.contains("name only") && !out.contains("listed by name"), "{out}");
    for name in close_core::tools::MODEL_EXPOSED_TOOLS {
        let spec = reg.spec(name).unwrap();
        let first = first_sentence(&spec.description);
        let row = format!("- `{name}` — {first}");
        assert!(out.contains(&row), "{name}: help index row is not complete: wanted {row:?}\n{out}");
    }
    for line in out.lines().filter(|l| l.starts_with("- `")) {
        let (_, purpose) = line
            .split_once(" — ")
            .unwrap_or_else(|| panic!("name-only help index row: {line}"));
        assert!(
            complete_sentence(purpose),
            "help index purpose is not a complete sentence: {line}"
        );
    }
    // A full schema lookup carries the whole description and no CJK.
    let all: Vec<String> = reg.specs().iter().map(|s| s.name.clone()).collect();
    let help = tool_docs::help_for(&all);
    assert_english("tool_help full answer", &help);
    for spec in reg.specs() {
        assert!(help.contains(&format!("## `{}`", spec.name)), "{} missing", spec.name);
    }
    // Hidden-name redirects are English too.
    let hidden = tool_docs::help_for(&["edit_file".to_string()]);
    assert_english("hidden redirect", &hidden);
    assert!(hidden.contains("no longer available"), "{hidden}");
    assert!(hidden.contains("apply_patch"), "{hidden}");
    let search = tool_docs::search("read");
    assert_english("tool_docs::search", &search);
}

#[test]
fn system_prompts_are_english_and_list_every_tool_with_its_purpose() {
    let reg = registry();
    close_core::tool_docs::set_from_registry(&reg);
    let empty = tempfile::tempdir().expect("tempdir");
    let cwd = empty.path().to_str().expect("utf8 path");
    for wire in ["", "openai", "anthropic", "local"] {
        let prompt = close_core::agent::build_system_prompt_for_wire(
            close_core::config::AutonomyLevel::Full,
            cwd,
            wire,
        );
        assert_english(&format!("system prompt (wire={wire:?})"), &prompt);
        for name in close_core::tools::MODEL_EXPOSED_TOOLS {
            let spec = reg.spec(name).unwrap();
            let first = first_sentence(&spec.description);
            let row = format!("- `{name}` — {first}");
            assert!(
                prompt.contains(&row),
                "wire {wire:?}: {name} is missing its complete purpose row: {row:?}"
            );
        }
        assert!(prompt.contains("load a tool's schema onto the wire"));
        assert!(!prompt.contains("{{"), "wire {wire:?}: unrendered template token");
    }
}

#[test]
fn prompt_assets_embedded_documents_and_skill_texts_are_english() {
    use close_core::prompt_pack::*;
    for (name, text) in [
        ("normal charter", close_core::prompt_pack::NORMAL_PROMPT),
        ("manual template", close_core::manual::MANUAL_TEMPLATE),
        ("summary template", close_core::prompts::SUMMARY_TEMPLATE),
        ("summary update", close_core::prompts::SUMMARY_UPDATE_INSTRUCTIONS),
        ("done contract", close_core::prompts::DONE_CONTRACT),
        ("max steps prompt", close_core::prompts::MAX_STEPS_PROMPT),
        ("build switch prompt", close_core::prompts::BUILD_SWITCH_PROMPT),
        ("compaction instruction", close_core::compaction_engine::COMPACTION_INSTRUCTION),
        ("truncated answer note", close_core::turn_outcome::TRUNCATED_ANSWER_NOTE),
        ("exhausted cause", close_core::turn_outcome::EXHAUSTED_CAUSE),
        ("no-match hint", close_core::tool_search::NO_MATCH_HINT),
        ("office skill", close_core::skill_pack::BUNDLED_OFFICE_SKILL),
        ("default system prompt", close_core::agent::DEFAULT_SYSTEM_PROMPT),
        ("inline file links", close_core::agent::INLINE_FILE_LINKS_PROMPT),
        ("inline chart", close_core::agent::INLINE_CHART_PROMPT),
        ("context self", close_core::agent::CONTEXT_SELF_PROMPT),
        ("atelier core", close_core::atelier_prompts::ATELIER_CORE),
        ("atelier planner card", close_core::atelier_prompts::ATELIER_PLANNER),
        ("atelier artisan card", close_core::atelier_prompts::ATELIER_ARTISAN),
        ("atelier inspector card", close_core::atelier_prompts::ATELIER_INSPECTOR),
        ("atelier clerk card", close_core::atelier_prompts::ATELIER_CLERK),
    ] {
        assert_english(name, text);
    }
    let summary = close_core::prompts::build_summary_prompt("user: fix it", Some("old summary"));
    assert_english("compaction summary prompt", &summary);
    let plan = close_core::prompts::plan_mode_prompt("Default plan file: plans/design.md");
    assert_english("plan mode prompt", &plan);
    // Skill index injected into the prompt (bundled + none installed).
    let idx = close_core::skill_pack::SkillIndex::load(std::path::Path::new("/nonexistent-close-v401"));
    assert_english("skill index", &idx.index_for_prompt());
}

#[test]
fn model_facing_runtime_messages_are_english() {
    use close_core::tool_gate::Refusal;
    for (refusal, needle) in [
        (Refusal::QueueFull { waiting: 2, queue_limit: 8 }, "[queue full]"),
        (Refusal::Timeout { waited_ms: 40, limit: 1 }, "[queue timeout]"),
    ] {
        let msg = refusal.message();
        assert_english("tool gate refusal", &msg);
        assert!(msg.starts_with(needle), "{msg}");
    }
    for err in [
        "image endpoint returned HTTP 401: nope",
        "image endpoint returned HTTP 404: no route",
        "image endpoint returned non-JSON: eof",
        "image endpoint returned an empty picture",
        "request timed out",
        "HTTP 400 bad size",
        "boom",
    ] {
        assert_english("image failure reason", close_core::tools::generate_image::classify_failure(err));
    }
    let empty: Vec<close_core::tool_search::Hit> = Vec::new();
    assert_english("empty tool_search answer", &close_core::tool_search::format_hits(&empty));
}

#[test]
fn atelier_system_prompts_are_english_and_carry_only_one_card() {
    use close_core::atelier_prompts::{build_atelier_system_prompt, AtelierRole};
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_str().unwrap();
    for role in AtelierRole::ALL {
        let p = build_atelier_system_prompt(role, cwd);
        assert_english(&format!("atelier {} system prompt", role.as_str()), &p);
        assert!(p.contains(role.card().lines().next().unwrap()));
        assert!(!p.contains("load a tool's schema onto the wire"));
    }
}

#[test]
fn prompt_charters_have_no_vendor_or_competitor_names() {
    const VENDORS: &[&str] = &[
        "openai", "anthropic", "claude", "deepseek", "gemini", "gpt", "codex",
        "minimax", "mavis", "qwen", "mistral", "llama", "ollama", "kimi", "glm",
        "grok", "google", "copilot", "cursor", "azure", "vertex", "bedrock",
    ];
    let has_vendor = |text: &str| -> Option<String> {
        for tok in text.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()) {
            let low = tok.to_lowercase();
            if VENDORS.contains(&low.as_str()) {
                return Some(low);
            }
        }
        None
    };
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let mut texts: Vec<(&str, String)> = vec![
        ("NORMAL_PROMPT", close_core::prompt_pack::NORMAL_PROMPT.to_string()),
        ("MANUAL_TEMPLATE", close_core::manual::MANUAL_TEMPLATE.to_string()),
        ("DONE_CONTRACT", close_core::prompts::DONE_CONTRACT.to_string()),
    ];
    for (name, text) in [
        ("ATELIER_CORE", close_core::atelier_prompts::ATELIER_CORE),
        ("ATELIER_PLANNER", close_core::atelier_prompts::ATELIER_PLANNER),
        ("ATELIER_ARTISAN", close_core::atelier_prompts::ATELIER_ARTISAN),
        ("ATELIER_INSPECTOR", close_core::atelier_prompts::ATELIER_INSPECTOR),
        ("ATELIER_CLERK", close_core::atelier_prompts::ATELIER_CLERK),
    ] {
        texts.push((name, text.to_string()));
        assert!(text.is_ascii(), "{name} must be pure ASCII");
    }
    assert!(close_core::prompt_pack::NORMAL_PROMPT.is_ascii());
    for wire in ["", "openai", "anthropic", "local"] {
        texts.push(("system prompt", close_core::agent::build_system_prompt_for_wire(
            close_core::config::AutonomyLevel::Balanced, cwd, wire,
        )));
    }
    use close_core::atelier_prompts::{build_atelier_system_prompt, AtelierRole};
    for role in AtelierRole::ALL {
        texts.push(("atelier system prompt", build_atelier_system_prompt(role, cwd)));
    }
    for (name, text) in texts {
        assert!(has_vendor(&text).is_none(), "{name} contains vendor token {:?}", has_vendor(&text));
    }
}
