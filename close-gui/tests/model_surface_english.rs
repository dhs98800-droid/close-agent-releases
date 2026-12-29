//! v4.0.1 — the shared 78-tool surface (GUI / CLI / TUI) is English and every
//! tool row keeps a complete first-sentence purpose.
//!
//! The system prompt copy rendered here is the one a real GUI/CLI/TUI turn
//! ships: 61 built-in exposed tools + the 17 host tools registered by
//! `register_shared_tools`. Hidden built-ins, MCP and plugin tools are covered
//! by the exhaustive sweep in `close-core/tests/model_surface_english.rs`.

use std::sync::{Arc, OnceLock};

use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;
use close_core::tools::{HOST_SURFACE_TOOLS, MODEL_EXPOSED_TOOLS, MODEL_VISIBLE_TOOLS_COUNT};
use close_gui::db::Db;
use close_gui::state::ServerState;

fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("close-v401-model-english-{pid}"));
        let data = base.join("data");
        let home = base.join("home");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::set_var("CLOSE_CODE_HOME", &home);
    });
}

fn shared_registry(tag: &str) -> Arc<parking_lot::RwLock<ToolRegistry>> {
    init_env();
    let dir = std::env::temp_dir().join(format!("close-v401-me-db-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::open_at(&dir.join("me.db")).expect("temp db");
    let state = Arc::new(ServerState::headless(db));
    close_gui::tool_surface::build_shared_registry(state, Arc::new(ProviderRegistry::new()))
}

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
    assert!(!has_cjk(text), "{label}: CJK found in model-visible text: {text}");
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

#[test]
fn every_visible_tool_on_the_shared_surface_is_english_and_has_a_sentence() {
    let tools = shared_registry("tools");
    let reg = tools.read();
    let specs = reg.specs();
    assert_eq!(specs.len(), MODEL_VISIBLE_TOOLS_COUNT);
    assert_eq!(specs.len(), 79);
    for name in MODEL_EXPOSED_TOOLS.iter().chain(HOST_SURFACE_TOOLS.iter()) {
        assert!(specs.iter().any(|s| s.name == *name), "missing {name}");
    }
    for spec in &specs {
        let label = format!("tool {}", spec.name);
        assert_english(&label, &spec.description);
        let first = close_core::tool_docs::first_sentence(&spec.description);
        assert_english(&format!("{label} first sentence"), &first);
        assert!(
            complete_sentence(&first),
            "{label}: first sentence is not a complete sentence: {first:?}"
        );
        let n = first.chars().count();
        assert!(n <= 96, "{label}: first sentence is {n} chars (budget 96): {first}");
        let wire = close_core::tool_docs::wire_summary(&spec.name, &spec.description);
        assert!(wire.starts_with(&first), "{label}: wire summary must start with complete first sentence");
        assert!(complete_sentence(&wire), "{label}: wire summary must end as complete sentence: {wire}");
        assert!(wire.chars().count() <= 400, "{label}: wire summary over 400 chars");
        assert!(
            !wire.ends_with("…") && !wire.ends_with("..."),
            "{label}: wire summary is truncated: {wire:?}"
        );
    }
}

#[test]
fn shared_tool_catalog_rows_all_carry_a_complete_purpose() {
    let tools = shared_registry("catalog");
    let reg = tools.read();
    let index = close_core::tool_docs::tool_index_or_default();
    assert_english("shared system-prompt tool index", &index);
    for spec in reg.specs() {
        let first = close_core::tool_docs::first_sentence(&spec.description);
        let row = format!("- `{}` — {}", spec.name, first);
        assert!(
            index.contains(&row),
            "{}: system-prompt index row does not carry its first sentence: {row:?}",
            spec.name
        );
    }
    for line in index.lines().filter(|l| l.starts_with("- `")) {
        let (_, purpose) = line
            .split_once(" — ")
            .unwrap_or_else(|| panic!("name-only index row: {line}"));
        assert!(complete_sentence(purpose), "incomplete purpose row: {line}");
    }

    let help = close_core::tool_docs::help_index();
    assert_english("shared tool_help index", &help);
    for spec in reg.specs() {
        let first = close_core::tool_docs::first_sentence(&spec.description);
        let row = format!("- `{}` — {}", spec.name, first);
        assert!(
            help.contains(&row),
            "{}: tool_help index row does not carry its first sentence: {row:?}",
            spec.name
        );
    }
    for line in help.lines().filter(|l| l.starts_with("- `")) {
        let (_, purpose) = line
            .split_once(" — ")
            .unwrap_or_else(|| panic!("name-only tool_help row: {line}"));
        assert!(complete_sentence(purpose), "incomplete help row: {line}");
    }
}

#[test]
fn shared_system_prompt_is_english_and_lists_every_tool_with_its_purpose() {
    let tools = shared_registry("prompt");
    let reg = tools.read();
    let empty = tempfile::tempdir().expect("tempdir");
    let prompt = close_core::agent::build_system_prompt(
        close_core::config::AutonomyLevel::Full,
        empty.path().to_str().expect("utf8 path"),
    );
    assert_english("shared system prompt", &prompt);
    for spec in reg.specs() {
        let first = close_core::tool_docs::first_sentence(&spec.description);
        let row = format!("- `{}` — {}", spec.name, first);
        assert!(
            prompt.contains(&row),
            "{}: shared system prompt is missing its complete purpose row: {row:?}",
            spec.name
        );
    }
}

#[test]
fn close_prompts_injected_into_model_turns_are_english() {
    use close_gui::{close_ops, items, runtime};
    for (name, text) in [
        ("Close orchestrator prompt", close_ops::CLOSE_PROMPT.to_string()),
        ("Close summary prompt", close_ops::SUMMARY_PROMPT.to_string()),
        ("Close task prompt", close_ops::item_task_prompt(
            "Ship the release",
            "Ship 4.0.1 safely",
            "Write the notes",
            "Notes exist and build passes",
            "Keep it short",
            "/tmp/project",
        )),
        ("Close task prompt (empty optional fields)", close_ops::item_task_prompt(
            "Ship", "", "Write", "", "", "",
        )),
        (
            "Close completion card",
            runtime::close_task_card("Write the notes", "completed", "sess-1", "done"),
        ),
        (
            "Close completion card (empty result)",
            runtime::close_task_card("Write", "completed", "sess-1", "  "),
        ),
        (
            "context handoff seed",
            runtime::handoff_message("goal: finish the release\ndone: notes written"),
        ),
        ("Close review question", items::REVIEW_QUESTION.to_string()),
    ] {
        assert_english(name, &text);
    }
    assert!(close_ops::item_task_prompt("T", "", "Task", "", "", "").contains("[Close item] T"));
    assert!(runtime::close_task_card("T", "completed", "s", "").starts_with("[Close task finished] T"));
    assert!(runtime::handoff_message("x").starts_with("[Continue from previous window]"));
    assert!(close_ops::SUMMARY_PROMPT.starts_with("[Close system notice]"));
}
