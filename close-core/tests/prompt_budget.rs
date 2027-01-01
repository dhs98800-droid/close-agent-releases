// v1.0.97 prompt-budget measurement: how much of every request is tool docs?
//
// Run with `cargo test -p close-core --test prompt_budget -- --nocapture`.
// The numbers are asserted as upper bounds so a future change that silently
// re-inflates the prompt fails the suite instead of quietly costing the user
// tokens on every single turn.
//
// v1.0.104: the measurement now reflects what the provider ACTUALLY receives —
// the search-mode wire (core tools + whatever the model has looked up) with
// `compact_schema` applied — instead of "every registered tool, uncompacted".
// The old number was 36k chars while the real request was already ~26k, so a
// regression in either half could hide behind the other.

use close_core::tool::ToolRegistry;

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

/// What a cold turn really ships: the core wire tools only.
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
fn system_prompt_and_wire_tools_stay_compact() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    // v4.0.0 (P1-4): this suite measures the built-in half (61 exposed). The
    // REAL shared surface is 78 = 61 built-ins + 17 host tools
    // (HOST_SURFACE_TOOLS) and is pinned by close-gui/tests/prompt_budget.rs
    // with its own re-recorded ceilings. Keep both counts explicit so neither
    // half can drift silently.
    assert_eq!(
        reg.specs().len(),
        close_core::tools::MODEL_EXPOSED_TOOLS.len(),
        "built-in model surface must match MODEL_EXPOSED_TOOLS (68)"
    );
    assert_eq!(
        close_core::tools::MODEL_VISIBLE_TOOLS_COUNT,
        86,
        "shared host surface adds 18 tools to the 68 built-ins"
    );

    // v1.0.117: an EMPTY directory, on purpose. `build_system_prompt` now also
    // injects a repository map whose size depends on the working tree (capped
    // at 2k tokens, measured by repo_map's own tests). Measuring this budget in
    // /tmp made it depend on whatever code happened to be left there.
    let empty = tempfile::tempdir().expect("tempdir");
    let prompt = close_core::agent::build_system_prompt(
        close_core::config::AutonomyLevel::Full,
        empty.path().to_str().expect("utf8 path"),
    );
    let prompt_chars = prompt.chars().count();
    let wire_chars = chars_of_wire_tools(&reg);
    let (core_n, core_chars) = chars_of_core_wire(&reg);
    let real = prompt_chars + core_chars;

    println!("system prompt: {prompt_chars} chars");
    // Where does the prompt go? (manual prose vs index vs rules)
    println!("  manual.md: {} chars", close_core::manual::MANUAL_TEMPLATE.chars().count());
    println!("  tool index: {} chars", close_core::tool_docs::tool_index_or_default().chars().count());
    println!("core tools on the wire: {core_n} → {core_chars} chars");
    println!("wire tool docs (all registered, compact): {wire_chars} chars");
    println!(
        "REAL per-request static (prompt + search-mode wire): {real} chars (~{} tokens)",
        real * 10 / 35
    );

    // The prompt must carry the INDEX, not the full table.
    assert!(prompt.contains("tool_help"), "prompt must advertise tool_help");
    assert!(prompt.contains("grep_files"), "prompt must still list the tools");

    // Budget ceilings. These are ceilings, not targets: they exist to catch a
    // regression that re-inflates the prompt.
    // v1.0.109 raised this from 12_500 by 300 for exactly two additions: the
    // inline-file-reference rule and the "check against the artifact, not your
    // memory" completion rule. Both are behaviour, not prose — anything further
    // must trim something else first.
    // v1.0.112: +120 chars — one short block that names the workspace tools.
    // v1.0.125: +100 chars — the HIGH-RISK table now carries the nine
    // deterministic categories AND the two-phase-token protocol, because the
    // mechanical gate and the prompt must describe the same nine things (a
    // prompt that omits a category the gate enforces is a hidden rule). The
    // first draft was 1,631 chars; it was compressed to 747 before this ceiling
    // was touched. The REAL ceiling below was NOT raised: the same block fits
    // inside the per-turn budget once the tool index stopped truncating.
    // v1.0.128: the complete index (EVERY tool, name + 96-char purpose) replaces
    // the 19 core schemas. The prompt grows from 13.3k to ~15.1k, but the wire
    // drops from ~21.9k of schemas to one 438-char `tool_help`; REAL per-request
    // static falls from ~24.7k to ~15.6k. The ceilings are set with ~600-900
    // chars of headroom so the next copy edit is not a budget negotiation.
    // v1.1.22: +200 chars for THREE new built-in tools (consult_advisor /
    // use_skill / view_task). Each adds exactly one bounded row to the index
    // (name + one-sentence purpose), which is the same price every tool pays;
    // the alternative was shipping a capability the model cannot discover. The
    // REAL per-request ceiling below was NOT raised — it still holds at 16_500,
    // so the total static cost of a turn did not move by more than these rows.
    // v1.3.4: +100 for the anti-imitation rule ("never print tool logs as
    // prose"). It is one line, and it prevents a runaway turn that burns the
    // whole budget — the cheapest trade in this file.
    // v1.5.0: +400 for THREE orchestration tools (close_plan / close_dispatch /
    // close_status). Each pays the same bounded index row every tool pays; the
    // alternative is a Close conversation that cannot dispatch anything, which
    // is the feature. The system-prompt ceiling is unchanged.
    // v3.2: +23 reference-parity model-visible tools (terminal_*, run_code, present,
    // document_*, session_*, list_session/workspace, job_*) each pay the same
    // bounded one-line index row (name + first-sentence purpose, capped 96).
    // The ceilings move by the measured row cost (~2.3k chars), not by a blanket
    // waiver: wire/docs ceilings keep enforcing compactness.
    // v4.0.0: the 10-branch merge lands BOTH tool branches on one surface —
    // 83 registered / 61 exposed (tools-parity's 23 + automation's 13 on top
    // of the 3.1.1 47). Measured on this tree: prompt 18_955 chars, wire docs
    // 34_366 chars, REAL fixed per-turn 19_431 chars. The prompt ceiling stays
    // at 19_000 (unchanged, still met); the wire and REAL ceilings are
    // re-recorded from the measured content with the same ~700-1_000 headroom
    // as before — no tool row was deleted or shortened to game the number.
    // v5.3.1: SEVEN new built-in tools (mcp_invoke, enter_worktree,
    // exit_worktree, list_agents, send_message, wait_agent, interrupt_agent).
    // Each pays the same bounded one-line index row every tool pays (the
    // manual index row plus the compact schema in the wire docs). Measured on
    // this tree: prompt 12_655 chars (under its 12_800 ceiling), wire docs
    // 35_995 chars (was 34_366, +1_629 for the seven schemas), REAL fixed
    // per-turn 18_539 chars. The wire ceiling moves by the measured cost with
    // ~805 chars of headroom; the REAL per-turn ceiling stays 20_500 and the
    // 7_000-token static-prefix ceiling is unchanged (18_539 * 10 / 30 =
    // 6_179). No row was deleted or shortened to game the number.
    assert!(prompt_chars < 12_800, "system prompt grew to {prompt_chars} chars (ceiling tightened from 19_000)");
    assert!(wire_chars < 36_800, "wire tool docs grew to {wire_chars} chars");
    assert!(real < 20_500, "fixed per-turn cost grew to {real} chars");
    assert!(real * 10 / 30 < 7_000, "real static prefix c3 must stay under 7_000 tokens, got {real} chars");
}

/// v1.0.104: the trim must not have cost a single tool's discoverability.
#[test]
fn trimming_did_not_hide_any_tool() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    // v1.0.117: an EMPTY directory, on purpose. `build_system_prompt` now also
    // injects a repository map whose size depends on the working tree (capped
    // at 2k tokens, measured by repo_map's own tests). Measuring this budget in
    // /tmp made it depend on whatever code happened to be left there.
    let empty = tempfile::tempdir().expect("tempdir");
    let prompt = close_core::agent::build_system_prompt(
        close_core::config::AutonomyLevel::Full,
        empty.path().to_str().expect("utf8 path"),
    );
    let index = close_core::tool_docs::tool_index_or_default();
    // v1.0.129 (1.0.128 review B3/B4): the index is the MAP for EVERY tool —
    // the wire carries only tool_help. The old "on_wire || listed" escape let a
    // tool that was neither on the wire nor in the index pass, and it also
    // whitelisted tool_help itself, so deleting its row stayed green. Assert
    // the ROW, per registered tool, with no escape hatch.
    for s in reg.specs() {
        assert!(
            index.contains(&format!("- `{}`", s.name)),
            "tool `{}` has no row in the manual index — the model cannot discover it",
            s.name
        );
    }
    // And the prompt really ships that index (not a stale copy).
    assert!(
        prompt.contains("load a tool's schema onto the wire"),
        "the system prompt must advertise the lookup contract"
    );
}

#[test]
fn every_tool_still_reachable_through_tool_help() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    let names: Vec<String> = reg.specs().iter().map(|s| s.name.clone()).collect();
    let help = close_core::tool_docs::help_for(&names);
    for n in &names {
        // A bare name can appear in the global "Available:" trailer; require a
        // real documented SECTION with a schema for every tool.
        assert!(
            help.contains(&format!("## `{n}`")),
            "tool_help does not document {n}"
        );
    }
    assert_eq!(
        help.matches("Schema:").count(),
        names.len(),
        "every tool must come back with its JSON schema"
    );
    // And the whole thing is far larger than one on-demand answer, which is the
    // entire point of moving it off the request path.
    println!("full help dump: {} chars", help.chars().count());
}

/// v1.0.97: the request prefix must be byte-identical across processes.
///
/// `ToolRegistry` is a `HashMap`, whose iteration order is randomised per
/// instance. Before this test existed, the `tools` array on the wire (part of
/// the cached prefix) changed on every launch, so provider-side prefix caching
/// could never hit. Two registries in ONE process already disagree on HashMap
/// order, which makes this reproducible without spawning a child process.
#[test]
fn tool_order_is_deterministic() {
    let a = {
        let reg = ToolRegistry::new();
        close_core::tools::register_builtins(&reg);
        reg.specs()
    };
    let b = {
        let reg = ToolRegistry::new();
        close_core::tools::register_builtins(&reg);
        reg.specs()
    };
    let na: Vec<&str> = a.iter().map(|s| s.name.as_str()).collect();
    let nb: Vec<&str> = b.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(na, nb, "tool order differs between two registries");

    // And it must be sorted, which is what makes it stable.
    let mut sorted = na.clone();
    sorted.sort_unstable();
    assert_eq!(na, sorted, "specs() must be sorted by name");

    // The serialised schema payload is what actually gets cached.
    let ser = |v: &[close_core::tool::ToolSpec]| {
        let mut out = String::new();
        for s in v {
            out.push_str(&s.name);
            out.push_str(&serde_json::to_string(&s.parameters).unwrap_or_default());
        }
        out
    };
    assert_eq!(ser(&a), ser(&b), "wire tool payload is not byte-stable");
}
