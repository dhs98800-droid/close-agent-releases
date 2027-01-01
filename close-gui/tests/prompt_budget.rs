//! v4.0.0 (P1-4) — prompt budget measured on the REAL shared tool surface.
//!
//! The model sees 78 tools in the GUI, CLI and TUI: the 61 built-in exposed
//! tools plus the 17 host tools registered by
//! `close_gui::tool_surface::register_shared_tools` (recall, memory_*,
//! close_*, bg_*, bridges, fork_agent, delegate_external_agent). The legacy
//! close-core prompt_budget test only built register_builtins (61) and so
//! could not see those 17 rows. This suite builds the shared registry and
//! pins the real surface and its per-turn cost.
//!
//! Run with `cargo test -p close-gui --test prompt_budget -- --nocapture`.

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
        let base = std::env::temp_dir().join(format!("close-v400-prompt-budget-{pid}"));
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
    let dir = std::env::temp_dir().join(format!("close-v400-pb-db-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::open_at(&dir.join("pb.db")).expect("temp db");
    let state = Arc::new(ServerState::headless(db));
    close_gui::tool_surface::build_shared_registry(state, Arc::new(ProviderRegistry::new()))
}

fn chars_of_wire_tools(reg: &ToolRegistry) -> usize {
    let specs = reg.specs();
    let mut n = 0usize;
    for s in &specs {
        n += close_core::tool_docs::wire_summary(&s.name, &s.description).chars().count();
        n += serde_json::to_string(&close_core::tool_docs::compact_schema(&s.parameters))
            .map(|v| v.chars().count())
            .unwrap_or(0);
        n += s.name.chars().count() + 40; // wrapper keys
    }
    n
}

fn chars_of_core_wire(reg: &ToolRegistry) -> (usize, usize) {
    let specs = reg.specs();
    let core: Vec<_> = specs
        .iter()
        .filter(|s| close_core::agent::CORE_WIRE_TOOLS.contains(&s.name.as_str()))
        .collect();
    let mut n = 0usize;
    for s in &core {
        n += close_core::tool_docs::wire_summary(&s.name, &s.description).chars().count();
        n += serde_json::to_string(&close_core::tool_docs::compact_schema(&s.parameters))
            .map(|v| v.chars().count())
            .unwrap_or(0);
        n += s.name.chars().count() + 40;
    }
    (core.len(), n)
}

#[test]
fn shared_surface_counts_match_the_visible_constant() {
    let tools = shared_registry("count");
    let reg = tools.read();
    let names: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
    assert_eq!(
        names.len(),
        MODEL_VISIBLE_TOOLS_COUNT,
        "shared model surface must equal MODEL_VISIBLE_TOOLS_COUNT: {names:?}"
    );
    assert_eq!(names.len(), 86, "the 5.3.1 surface is 68 built-ins + 18 host tools");
    for name in MODEL_EXPOSED_TOOLS.iter().chain(HOST_SURFACE_TOOLS.iter()) {
        assert!(names.iter().any(|n| n == name), "missing {name} from shared surface");
    }
    assert!(MODEL_EXPOSED_TOOLS.len() == 68);
    assert!(HOST_SURFACE_TOOLS.len() == 18);
}

#[test]
fn real_shared_surface_fits_the_recorded_prompt_budget() {
    let tools = shared_registry("budget");
    let reg = tools.read();
    // The shared registry render replaced the global tool docs with the full
    // 78-tool index; measure what a real cold turn ships.
    let empty = tempfile::tempdir().expect("tempdir");
    let prompt = close_core::agent::build_system_prompt(
        close_core::config::AutonomyLevel::Full,
        empty.path().to_str().expect("utf8 path"),
    );
    let prompt_chars = prompt.chars().count();
    let wire_chars = chars_of_wire_tools(&reg);
    let (core_n, core_chars) = chars_of_core_wire(&reg);
    let real = prompt_chars + core_chars;

    println!("shared surface: {} tools", reg.specs().len());
    println!("system prompt: {prompt_chars} chars");
    println!("  tool index: {} chars", close_core::tool_docs::tool_index_or_default().chars().count());
    println!("core tools on the wire: {core_n} → {core_chars} chars");
    println!("wire tool docs (78, compact): {wire_chars} chars");
    println!("REAL per-request static: {real} chars (~{} tokens)", real * 10 / 35);

    // v4.0.0 (P1-4): re-recorded from the REAL shared registry (78 tools),
    // not the 61-tool built-in subset. Measured on this tree:
    //   prompt 20_778 chars (61-tool close-core budget was 18_953),
    //   wire docs 42_769 chars (was 34_334),
    //   REAL fixed per-turn 21_254 chars (was 19_429).
    // Headroom stays the same ~700 chars as before; no row was deleted or
    // shortened to game the number.
    // v5.3.1: SEVEN new built-in tools (mcp_invoke, enter_worktree,
    // exit_worktree, list_agents, send_message, wait_agent, interrupt_agent)
    // reach the shared surface. Measured on this tree: prompt 12_567 chars
    // (unchanged ceiling), wire docs 43_919 chars (was 42_769, +1_150 for the
    // seven schemas). The wire ceiling moves by the measured cost with the
    // same ~580-char headroom; the REAL per-turn ceiling stays 22_000 and the
    // measured 18_451 chars is under 7_000 tokens (18_451 * 10 / 30 = 6_150).
    assert!(prompt_chars < 14_000, "system prompt grew to {prompt_chars} chars (ceiling tightened from 21_500 to 14_000)");
    assert!(wire_chars < 44_500, "wire tool docs grew to {wire_chars} chars");
    assert!(real < 22_000, "fixed per-turn cost grew to {real} chars");
    assert!(real * 10 / 30 < 7_000, "real static prefix c3 must stay under 7_000 tokens, got {real} chars");
}

#[test]
fn trimming_did_not_hide_any_shared_tool() {
    let tools = shared_registry("hidden");
    let reg = tools.read();
    let empty = tempfile::tempdir().expect("tempdir");
    let prompt = close_core::agent::build_system_prompt(
        close_core::config::AutonomyLevel::Full,
        empty.path().to_str().expect("utf8 path"),
    );
    let index = close_core::tool_docs::tool_index_or_default();
    for s in reg.specs() {
        assert!(
            index.contains(&format!("- `{}`", s.name)),
            "tool `{}` has no row in the shared manual index",
            s.name
        );
    }
    assert!(prompt.contains("load a tool's schema onto the wire"));
}

#[test]
fn every_shared_tool_still_reachable_through_tool_help() {
    let tools = shared_registry("help");
    let reg = tools.read();
    let names: Vec<String> = reg.specs().iter().map(|s| s.name.clone()).collect();
    let help = close_core::tool_docs::help_for(&names);
    for n in &names {
        assert!(help.contains(&format!("## `{n}`")), "tool_help does not document {n}");
    }
    assert_eq!(help.matches("Schema:").count(), names.len());
}
