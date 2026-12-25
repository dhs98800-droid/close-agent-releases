//! v3.0.6 — the tool surface, the manual and the aliases must agree.
//!
//! The review that started this round found the two halves disagreeing in a way
//! that costs a model two failed calls at the start of a task:
//!
//! * `manual.md` taught `smart_context` / `smart_grep` / `smart_read`, which are
//!   HIDDEN names (re-routed, but not in the index the model sees);
//! * the re-route passed the OLD parameters through unchanged, so the exposed
//!   tool answered missing-parameter errors — blaming the model for speaking the
//!   dialect the manual taught it.
//!
//! What is pinned here:
//!
//! 1. the manual mentions NO hidden built-in name;
//! 2. every exposed name has a schema in the registry (the manual's table is
//!    rendered from it, so a name in the manual without a spec would be a lie);
//! 3. an old name with OLD parameters really reads and really searches;
//! 4. a hidden `edit_file` call with its own parameters really edits a file;
//! 5. a schema discovered on one Agent is still on the wire for the NEXT Agent
//!    of the same session (the GUI builds a fresh Agent per turn).

use std::sync::Arc;

use close_core::tools::{
    self, alias_hit_count, is_model_exposed, ALIAS_PARAM_MAP, BUILTIN_TOOL_NAMES,
    MODEL_EXPOSED_TOOLS, TOOL_ALIASES,
};
use parking_lot::RwLock;
use serde_json::json;

/// `sandbox::set_workspace` is process-global, so the tests that need a real
/// workspace must not run beside each other. One lock, held for the body.
static WORKSPACE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_workspace() -> std::sync::MutexGuard<'static, ()> {
    WORKSPACE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn registry() -> close_core::tool::ToolRegistry {
    let reg = close_core::tool::ToolRegistry::new();
    tools::register_builtins(&reg);
    reg
}

/// The manual is injected verbatim, so a hidden name in it is a detour: the model
/// would call a name that is not in the index it reads.
#[test]
fn the_manual_teaches_only_names_the_model_can_call() {
    let manual = include_str!("../manual.md");
    let mut offenders: Vec<&str> = Vec::new();
    for name in BUILTIN_TOOL_NAMES {
        if is_model_exposed(name) {
            continue;
        }
        if manual.contains(&format!("`{name}`")) {
            offenders.push(name);
        }
    }
    assert!(
        offenders.is_empty(),
        "manual.md teaches hidden tool names: {offenders:?}"
    );
}

/// The manual's tool table is rendered from the registry, so every exposed name
/// must have a registered schema — otherwise the manual lists a tool that cannot
/// run.
#[test]
fn every_exposed_name_has_a_schema_in_the_registry() {
    let reg = registry();
    let specs = reg.specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    for want in MODEL_EXPOSED_TOOLS {
        assert!(
            names.contains(want),
            "{want} is on the model surface but has no registered schema"
        );
    }
    // And nothing hidden leaks onto the surface.
    for hidden in BUILTIN_TOOL_NAMES {
        if !is_model_exposed(hidden) {
            assert!(
                !names.contains(&hidden),
                "{hidden} is hidden but still on the wire surface"
            );
        }
    }
}

/// The alias table must stay one hop and deterministic, and every mapped alias
/// must actually be hidden (a map for an exposed name would be dead code that
/// looks live).
#[test]
fn every_alias_parameter_map_targets_a_hidden_name_and_a_real_parameter() {
    let reg = registry();
    for (alias, pairs) in ALIAS_PARAM_MAP {
        assert!(
            !is_model_exposed(alias),
            "{alias} has a parameter map but is still exposed"
        );
        let target = tools::alias_target(alias)
            .unwrap_or_else(|| panic!("{alias} has a parameter map but no re-route"));
        let spec = reg.spec(&target).expect("the target must be registered");
        let props = spec.parameters.get("properties").and_then(|v| v.as_object());
        for (from, to) in *pairs {
            let has = props.map(|p| p.contains_key(*to)).unwrap_or(false);
            assert!(
                has,
                "{alias}: maps {from} to {to}, but {target} has no such parameter"
            );
        }
    }
    // Every entry of TOOL_ALIASES points at an exposed name (no chains).
    for (from, to) in TOOL_ALIASES {
        assert!(is_model_exposed(to), "{from} -> {to} is not an exposed name");
    }
}

/// The regression the review asked for: an OLD name with OLD parameters must
/// really work — read a file, search a tree — not merely return a different error.
#[test]
fn an_old_name_with_its_old_parameters_still_reads_and_searches() {
    let _guard = lock_workspace();
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "alpha\nneedle here\nomega\n").expect("write");
    close_core::sandbox::set_workspace(dir.path());
    let reg = registry();
    let before = alias_hit_count();

    // `smart_read` sent `target`; `read_file` wants `path`.
    let out = reg
        .execute("smart_read", json!({ "target": file.to_string_lossy() }), "c1")
        .expect("smart_read must still run");
    assert!(out.success, "smart_read failed: {}", out.output);
    assert!(out.output.contains("needle here"), "got: {}", out.output);

    // `smart_grep` sent `pattern`; `grep_files` wants `query`.
    let out = reg
        .execute(
            "smart_grep",
            json!({ "pattern": "needle", "dir": dir.path().to_string_lossy() }),
            "c2",
        )
        .expect("smart_grep must still run");
    assert!(out.success, "smart_grep failed: {}", out.output);
    assert!(out.output.contains("needle here"), "got: {}", out.output);
    assert_ne!(alias_hit_count(), before, "both calls were re-routed");
}

/// `edit_file` cannot be re-routed by renaming: its old/new pair is a different
/// SHAPE. The bridge turns it into one patch, and the file really changes.
#[test]
fn a_hidden_edit_file_call_still_edits_the_file() {
    let _guard = lock_workspace();
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("edit.txt");
    std::fs::write(&file, "one\ntwo\nthree\n").expect("write");
    close_core::sandbox::set_workspace(dir.path());
    let reg = registry();
    let out = reg
        .execute(
            "edit_file",
            json!({
                "path": file.to_string_lossy(),
                "old_text": "two",
                "new_text": "TWO"
            }),
            "c3",
        )
        .expect("edit_file must still run");
    assert!(out.success, "edit_file failed: {}", out.output);
    let after = std::fs::read_to_string(&file).expect("read back");
    assert_eq!(after, "one\nTWO\nthree\n");
}

/// The cross-turn half: a schema discovered on turn 1 must be on the wire for
/// turn 2 without a second `tool_help`. The GUI builds a NEW Agent per turn, so
/// the set has to live outside the Agent.
#[test]
fn a_discovered_schema_survives_a_new_agent_for_the_same_session() {
    // `Agent::new` calls `sandbox::set_workspace`, which is process-global, so
    // this test must not run beside the ones that depend on a real workspace.
    let _guard = lock_workspace();
    let reg = Arc::new(RwLock::new(registry()));
    let shared: Arc<RwLock<std::collections::HashSet<String>>> =
        Arc::new(RwLock::new(std::collections::HashSet::new()));
    let cfg = || close_core::agent::AgentConfig {
        loaded_tools: Some(shared.clone()),
        ..Default::default()
    };
    {
        let agent = close_core::agent::Agent::new(
            Arc::new(close_core::provider::ProviderRegistry::new()),
            reg.clone(),
            cfg(),
        );
        agent.mark_loaded_for_tests("read_file");
    } // the turn ends: the Agent is dropped, exactly as the GUI drops it
    let next = close_core::agent::Agent::new(
        Arc::new(close_core::provider::ProviderRegistry::new()),
        reg,
        cfg(),
    );
    let names = next.wire_spec_names_for_tests();
    assert!(
        names.iter().any(|n| n == "read_file"),
        "a schema discovered on the previous turn must still be on the wire: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "web_search"),
        "an undiscovered tool must stay off the wire: {names:?}"
    );
}
