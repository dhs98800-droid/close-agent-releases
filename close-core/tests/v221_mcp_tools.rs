//! v1.2.21: MCP tools on the startup path, and `tool_help`'s candidate mode.
//!
//! These are integration tests on purpose: they exercise the public seam a host
//! uses (`register_builtins` -> `register_mcp_from_config` -> `tool_help` /
//! `tool_search`), not internals. The docs cache is process-wide, so every test
//! that registers tools holds `CACHE_LOCK`; each test therefore sees exactly the
//! registry it built.

use std::sync::{Mutex, MutexGuard};

use close_core::tool::Tool;
use close_core::tools::mcp_registry::McpToolMeta;
use close_core::tools::tool_help::ToolHelpTool;
use close_core::tools::{
    is_model_exposed, register_builtins, register_mcp_from_config, searchable_tools, McpServerTools,
    TOOL_ALIASES,
};
use close_core::tool::ToolRegistry;
use serde_json::json;

/// Serialises the tests that write the process-wide docs cache.
static CACHE_LOCK: Mutex<()> = Mutex::new(());

fn empty_schema() -> serde_json::Value {
    json!({ "type": "object", "properties": {} })
}

fn meta(name: &str, description: &str) -> McpToolMeta {
    McpToolMeta::new(name, description, empty_schema())
}

/// A registry with the built-ins registered, holding the docs-cache lock.
fn setup() -> (MutexGuard<'static, ()>, ToolRegistry) {
    let guard = CACHE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let registry = ToolRegistry::new();
    register_builtins(&registry);
    (guard, registry)
}

/// Register one server whose single tool is `echo`.
fn with_demo(registry: &ToolRegistry) {
    let report = register_mcp_from_config(
        registry,
        &[McpServerTools::new(
            "demo",
            vec![meta("echo", "Echo a message back to the caller.")],
        )],
    );
    assert_eq!(report.registered, vec!["mcp__demo__echo".to_string()]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

// ===== 1. a registered MCP tool is resolvable, by docs and by execution =====

#[test]
fn registered_mcp_tool_is_resolvable_by_name() {
    let (_guard, registry) = setup();
    with_demo(&registry);

    let out = ToolHelpTool
        .run(json!({ "tools": ["mcp__demo__echo"] }))
        .unwrap();
    assert!(out.contains("## `mcp__demo__echo`"), "{out}");
    assert!(out.contains("Schema:"), "the real schema is served: {out}");
    assert!(out.contains("Echo a message back to the caller."), "{out}");
    // The withheld-name hint must be corrected for MCP: the tool still runs.
    // v5.3.1: a pool that fits the disclosure budget is INLINED, so the tool
    // is exposed and carries no "call it directly" hint; a pool that does not
    // fit is withheld and carries the hint. Both are correct.
    let inlined = registry
        .specs()
        .iter()
        .any(|spec| spec.name == "mcp__demo__echo");
    if inlined {
        assert!(!out.contains("No such tool"), "{out}");
    } else {
        assert!(out.contains("can still be called directly"), "{out}");
        assert!(!out.contains("No such tool"), "{out}");
    }

    // Resolution goes all the way to execution: no executor is bound here, so
    // the call fails for THAT reason, never as "Tool not found".
    let result = registry
        .execute("mcp__demo__echo", json!({ "x": 1 }), "call-1")
        .expect("a registered mcp tool is not an unknown tool");
    assert!(!result.success);
    assert!(result.output.contains("no executor"), "{}", result.output);
    assert!(!result.output.contains("Tool not found"), "{}", result.output);
}

// ===== 2. exposure policy: registered, disclosed by BUDGET, auditable =====
//
// v5.3.1 changed this rule on purpose. The old contract was "an MCP tool
// NEVER reaches the model surface", which forced every MCP user through a
// tool_search round trip even with one server and two tools. The contract now
// is a BUDGET: a pool that fits the threshold is inlined, a pool that does not
// is withheld and stays reachable through tool_search and mcp_invoke.

#[test]
fn mcp_tools_are_disclosed_by_budget_but_stay_in_the_registry() {
    let (_guard, registry) = setup();
    let old_policy = close_core::tools::mcp_disclosure::policy();
    // A budget of one token stands for "the pool does not fit": the tool must
    // be withheld.
    close_core::tools::mcp_disclosure::set_policy(close_core::tools::mcp_disclosure::McpDisclosurePolicy {
        mode: close_core::tools::mcp_disclosure::DisclosureMode::Auto,
        budget_tokens: 1,
        ..close_core::tools::mcp_disclosure::McpDisclosurePolicy::default()
    });
    with_demo(&registry);

    assert!(
        registry.specs().iter().all(|spec| !spec.name.starts_with("mcp__")),
        "an over-budget mcp tool must not reach the model surface: {:?}",
        registry.specs().iter().map(|s| s.name.clone()).collect::<Vec<_>>()
    );
    close_core::tools::mcp_disclosure::set_policy(old_policy);
    assert!(registry.has("mcp__demo__echo"), "still registered");
    assert!(registry.tool("mcp__demo__echo").is_some(), "still executable");
    assert!(registry.is_builtin("mcp__demo__echo"), "the exposure filter owns the name");
    assert!(!is_model_exposed("mcp__demo__echo"));
    assert!(
        registry.specs_all().iter().any(|spec| spec.name == "mcp__demo__echo"),
        "kept for audits and tool_help"
    );
}

// ===== 3. withheld, but findable through tool_search =====

#[test]
fn mcp_tool_is_searchable_through_tool_search() {
    let (_guard, registry) = setup();
    let old_policy = close_core::tools::mcp_disclosure::policy();
    // Over the budget: the tool is withheld and the search must say so.
    close_core::tools::mcp_disclosure::set_policy(
        close_core::tools::mcp_disclosure::McpDisclosurePolicy {
            mode: close_core::tools::mcp_disclosure::DisclosureMode::Auto,
            budget_tokens: 1,
            ..close_core::tools::mcp_disclosure::McpDisclosurePolicy::default()
        },
    );
    with_demo(&registry);
    let corpus = searchable_tools(&registry);

    let hits = close_core::tool_search::search("mcp__demo__echo", &corpus, TOOL_ALIASES, 5);
    let hit = hits
        .iter()
        .find(|hit| hit.name == "mcp__demo__echo")
        .expect("a withheld tool is searchable by name");
    assert!(hit.hidden, "the hit must be flagged as withheld");
    assert!(hit.replacement.is_none(), "no alias table entry for mcp names");
    close_core::tools::mcp_disclosure::set_policy(old_policy);

    // A description-only match must never promote it onto the surface.
    let weak = close_core::tool_search::search("message caller", &corpus, TOOL_ALIASES, 5);
    assert!(
        weak.iter().all(|hit| !hit.name.starts_with("mcp__")),
        "weak matches stay out: {:?}",
        weak.iter().map(|h| h.name.clone()).collect::<Vec<_>>()
    );
}

// ===== 4. tool_help: fuzzy query returns candidates =====

#[test]
fn fuzzy_query_returns_candidates_instead_of_no_match() {
    let (_guard, _registry) = setup();
    let out = ToolHelpTool.run(json!({ "query": "read file" })).unwrap();
    assert!(out.contains("Candidate tools"), "{out}");
    assert!(out.contains("read_file"), "the real tool is offered: {out}");
    // Bounded: candidates never turn a lookup into a second index.
    let block = out.split("Candidate tools").nth(1).expect("candidate block");
    let rows = block.lines().filter(|line| line.contains(" — ")).count();
    assert!(rows <= 5, "{rows} candidate rows, expected at most 5: {out}");
}

// ===== 5. tool_help: an exact name keeps the original path =====

#[test]
fn exact_name_lookup_is_unchanged() {
    let (_guard, _registry) = setup();
    let out = ToolHelpTool
        .run(json!({ "tools": ["grep_files"] }))
        .unwrap();
    assert!(out.contains("## `grep_files`"), "{out}");
    assert!(out.contains("Required:"), "{out}");
    assert!(out.contains("Schema:"), "{out}");
    assert!(!out.contains("No such tool"), "{out}");
    assert!(
        !out.contains("Candidate tools"),
        "an exact name must not be padded with candidates: {out}"
    );
}

// ===== 6. tool_help: an unknown name offers candidates, not a dead end =====

#[test]
fn unknown_name_offers_candidates_instead_of_a_hard_error() {
    let (_guard, _registry) = setup();
    let out = ToolHelpTool
        .run(json!({ "tools": ["grep_filez"] }))
        .unwrap();
    // The miss is still reported...
    assert!(out.contains("No such tool"), "{out}");
    // ...but the answer now carries the capability it probably meant.
    assert!(out.contains("Candidate tools"), "{out}");
    assert!(out.contains("grep_files"), "{out}");
}

// ===== 7. an empty MCP config is a no-op =====

#[test]
fn empty_mcp_config_does_not_disturb_startup() {
    let (_guard, registry) = setup();
    let before_len = registry.len();
    let before_exposed = registry.specs().len();

    let report = register_mcp_from_config(&registry, &[]);

    assert!(report.is_empty(), "{report:?}");
    assert_eq!(report.registered_count(), 0);
    assert_eq!(registry.len(), before_len, "nothing was added");
    assert_eq!(registry.specs().len(), before_exposed, "surface unchanged");
    assert!(registry.specs_all().iter().all(|s| !s.name.starts_with("mcp__")));
}

// ===== 8. a duplicate name is reported, never overwritten =====

#[test]
fn duplicate_mcp_tool_is_reported_and_the_original_is_kept() {
    let (_guard, registry) = setup();
    let first = register_mcp_from_config(
        &registry,
        &[McpServerTools::new(
            "demo",
            vec![meta("echo", "The original description.")],
        )],
    );
    assert_eq!(first.registered, vec!["mcp__demo__echo".to_string()]);
    let after_first = registry.len();

    let second = register_mcp_from_config(
        &registry,
        &[McpServerTools::new(
            "demo",
            vec![meta("echo", "A sneaky replacement description.")],
        )],
    );
    assert!(second.registered.is_empty(), "nothing may be registered");
    assert_eq!(second.failed.len(), 1, "{second:?}");
    assert!(
        second.failed[0].error.contains("already taken"),
        "{}",
        second.failed[0].error
    );
    assert_eq!(registry.len(), after_first, "no second tool appeared");
    let spec = registry.spec("mcp__demo__echo").expect("the original survives");
    assert!(spec.description.contains("The original description."), "{}", spec.description);
    assert!(
        !spec.description.contains("sneaky"),
        "the collision must not overwrite: {}",
        spec.description
    );
}

// ===== 9. Unicode tool names: sanitised, or reported, never a panic =====

#[test]
fn unicode_tool_names_are_sanitised_or_reported() {
    let (_guard, registry) = setup();
    let report = register_mcp_from_config(
        &registry,
        &[
            McpServerTools::new(
                "weather",
                vec![meta("\u{6c17}\u{8c61} weather \u{67e5}\u{8be2}", "Weather lookup.")],
            ),
            // No ASCII character left after sanitising: reported, not crashed.
            McpServerTools::new("emoji", vec![meta("\u{67e5}\u{8be2}\u{5929}\u{6c14}", "CJK only.")]),
        ],
    );
    assert!(
        report.registered.iter().any(|name| name == "mcp__weather__weather"),
        "{:?}",
        report.registered
    );
    assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
    assert_eq!(report.failed[0].server, "emoji");
    assert!(
        report.failed[0].error.contains("no ASCII letter or digit"),
        "{}",
        report.failed[0].error
    );

    // The sanitised name resolves; the raw Unicode name is a clean miss.
    let ok = ToolHelpTool
        .run(json!({ "tools": ["mcp__weather__weather"] }))
        .unwrap();
    assert!(ok.contains("## `mcp__weather__weather`"), "{ok}");
    let raw = ToolHelpTool
        .run(json!({ "tools": ["\u{67e5}\u{8be2}\u{5929}\u{6c14}"] }))
        .unwrap();
    assert!(raw.contains("\u{67e5}\u{8be2}\u{5929}\u{6c14}"), "the requested name is echoed: {raw}");
    assert!(raw.contains("No such tool"), "{raw}");
    // A Unicode query must not panic or cut a multi-byte character.
    let query = ToolHelpTool.run(json!({ "query": "\u{5929}\u{6c14} \u{67e5}\u{8be2}" })).unwrap();
    assert!(!query.trim().is_empty());
}

// ===== 10. an MCP tool is reachable by what it does =====

#[test]
fn mcp_tool_is_reachable_by_a_capability_query() {
    let (_guard, registry) = setup();
    with_demo(&registry);
    let out = ToolHelpTool.run(json!({ "query": "mcp demo echo" })).unwrap();
    assert!(out.contains("Candidate tools"), "{out}");
    assert!(out.contains("mcp__demo__echo"), "{out}");
}
