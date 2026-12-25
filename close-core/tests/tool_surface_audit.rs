//! v1.0.96 — tool-surface audit.
//!
//! Calls every registered built-in tool with `{}` and records the message it
//! returns. Two properties are asserted:
//!
//!   1. No tool panics on empty arguments (a panic kills the turn).
//!   2. Every rejection is *actionable*: it names the missing parameter or
//!      tells the caller what to pass. "missing argument" alone is not enough.
//!
//! Run with `--nocapture` to see the table.

use close_core::tool::ToolRegistry;
use close_core::tools::{
    register_builtins, ALIAS_RETIRED, BUILTIN_TOOL_NAMES, HOST_SURFACE_TOOLS, MODEL_EXPOSED_TOOLS,
    MODEL_VISIBLE_TOOLS_COUNT, TOOL_ALIASES,
};

fn find_tool<'a>(reg: &'a ToolRegistry, name: &str) -> Option<std::sync::Arc<dyn close_core::tool::Tool>> {
    reg.tool(name)
}

#[test]
fn every_builtin_rejects_empty_args_actionably() {
    let reg = ToolRegistry::new();
    register_builtins(&reg);

    let mut rows: Vec<(String, String)> = Vec::new();
    let mut bad: Vec<String> = Vec::new();

    for name in BUILTIN_TOOL_NAMES {
        let Some(tool) = find_tool(&reg, name) else {
            bad.push(format!("{name}: NOT REGISTERED"));
            continue;
        };
        let spec = tool.spec();
        let required: Vec<String> = spec
            .parameters
            .get("required")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();

        let out = tool.run(serde_json::json!({}));
        match out {
            Ok(text) => {
                rows.push((name.to_string(), format!("OK: {}", first_line(&text))));
            }
            Err(e) => {
                let msg = e.to_string();
                rows.push((name.to_string(), format!("ERR: {msg}")));
                if !required.is_empty() {
                    let names_a_param = required.iter().any(|p| msg.contains(p.as_str()));
                    if !names_a_param {
                        bad.push(format!(
                            "{name}: rejects but never names its required params {required:?} -> {msg}"
                        ));
                    }
                }
            }
        }
    }

    println!("\n=== tool surface (empty args) ===");
    for (name, line) in &rows {
        println!("{name:22} {line}");
    }

    assert!(bad.is_empty(), "unactionable tool rejections:\n{}", bad.join("\n"));
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(80).collect()
}

/// v3.0.6: the capability table in `tools/mod.rs` is the map a reader (and the
/// model's own manual prose) uses to answer "is this tool exposed?", and it had
/// drifted: `delete_file`, `find_symbol` and `find_references` were still listed
/// as hidden long after they joined `MODEL_EXPOSED_TOOLS`. Parsing the doc
/// table back out of the source and comparing it with the two consts is the
/// cheap way to keep the three in step.
#[test]
fn the_capability_table_matches_the_registry() {
    use std::collections::BTreeSet;

    let src = include_str!("../src/tools/mod.rs");
    let mut exposed: BTreeSet<String> = BTreeSet::new();
    let mut hidden: BTreeSet<String> = BTreeSet::new();
    let mut rows = 0usize;
    for line in src.lines() {
        let Some(rest) = line.trim_start().strip_prefix("/// |") else {
            continue;
        };
        let cells: Vec<&str> = rest.split('|').map(|c| c.trim()).collect();
        if cells.len() < 2 {
            continue;
        }
        if cells[0].contains("capability") || cells[0].starts_with("---") {
            continue;
        }
        // cells[0] is the capability label; [1] is the exposed column and [2]
        // the hidden one. A "—" cell simply yields no names.
        rows += 1;
        for (idx, cell) in cells.iter().enumerate() {
            let names: Vec<String> = cell
                .split('`')
                .skip(1)
                .step_by(2)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if idx == 1 {
                exposed.extend(names);
            } else if idx == 2 {
                hidden.extend(names);
            }
        }
    }
    assert!(rows >= 8, "the capability table should have one row per family, saw {rows}");

    // The module's own first line states the count in prose. It said "45" while
    // the array held 47 (v3.0.7) — the same rot `tools/README.md` and
    // `tools/HANDOFF.md` had before
    // `the_directory_docs_state_the_real_tool_count` pinned them.
    let doc_line = src
        .lines()
        .find(|l| l.contains("built-in tools registered"))
        .expect("tools/mod.rs must state the registered count in its module doc");
    assert!(
        doc_line.contains(&format!("{} built-in tools", BUILTIN_TOOL_NAMES.len())),
        "tools/mod.rs module doc must say {} built-in tools, got: {doc_line}",
        BUILTIN_TOOL_NAMES.len()
    );

    let registered: BTreeSet<String> = BUILTIN_TOOL_NAMES.iter().map(|s| s.to_string()).collect();
    let exposed_const: BTreeSet<String> =
        close_core::tools::MODEL_EXPOSED_TOOLS.iter().map(|s| s.to_string()).collect();

    assert_eq!(
        exposed, exposed_const,
        "the table's exposed column must be exactly MODEL_EXPOSED_TOOLS; table-only {:?}, const-only {:?}",
        exposed.difference(&exposed_const).collect::<Vec<_>>(),
        exposed_const.difference(&exposed).collect::<Vec<_>>()
    );
    assert!(
        hidden.is_disjoint(&exposed_const),
        "a name cannot be both exposed and hidden: {:?}",
        hidden.intersection(&exposed_const).collect::<Vec<_>>()
    );
    assert!(
        hidden.is_subset(&registered),
        "the table lists a name that is not registered: {:?}",
        hidden.difference(&registered).collect::<Vec<_>>()
    );
    let union: BTreeSet<String> = exposed.union(&hidden).cloned().collect();
    assert_eq!(
        union, registered,
        "exposed + hidden must account for every registered name"
    );
}

/// v3.0.7: the atlas states the tool surface as five numbers, in one
/// machine-readable line:
///
///     <!-- map:tool-surface exposed=25 hidden=22 aliased=4 retired=18 registered=47 -->
///
/// Prose numbers are exactly what drifts — the atlas said "45 built-in tools"
/// while the array held 47, and the crate doc said "45" in the same tree. The
/// capability table inside `tools/mod.rs` is guarded by the test above; this one
/// guards the numbers a reader sees in `AGENT_ATLAS.md`, by deriving every value
/// from the consts instead of trusting the sentence.
#[test]
fn the_atlas_states_the_real_tool_surface() {
    use std::collections::BTreeMap;

    let atlas = include_str!("../../AGENT_ATLAS.md");
    let line = atlas
        .lines()
        // The prose below the line also quotes the marker, so match the line
        // that STARTS with it instead of any line that mentions it.
        .find(|l| l.trim().starts_with("<!-- map:tool-surface"))
        .expect("AGENT_ATLAS.md must carry a <!-- map:tool-surface ... --> line");

    let mut stated: BTreeMap<String, usize> = BTreeMap::new();
    for field in line
        .trim()
        .trim_start_matches("<!--")
        .trim_end_matches("-->")
        .split_whitespace()
        .skip(1)
    {
        let (key, value) = field
            .split_once('=')
            .unwrap_or_else(|| panic!("<!-- map:tool-surface --> field {field:?} is not key=value"));
        stated.insert(
            key.to_string(),
            value
                .parse()
                .unwrap_or_else(|_| panic!("<!-- map:tool-surface --> {key}={value} is not a number")),
        );
    }

    let registered = BUILTIN_TOOL_NAMES.len();
    let exposed = MODEL_EXPOSED_TOOLS.len();
    let wanted = [
        ("registered", registered),
        ("exposed", exposed),
        ("hidden", registered - exposed),
        ("aliased", TOOL_ALIASES.len()),
        ("retired", ALIAS_RETIRED.len()),
        ("host", HOST_SURFACE_TOOLS.len()),
        ("visible", MODEL_VISIBLE_TOOLS_COUNT),
    ];
    assert_eq!(
        MODEL_VISIBLE_TOOLS_COUNT,
        exposed + HOST_SURFACE_TOOLS.len(),
        "the shared-registry model-visible surface must be built-in exposed + host surface"
    );
    for (key, value) in wanted {
        assert_eq!(
            stated.get(key).copied(),
            Some(value),
            "AGENT_ATLAS.md says {key}={:?} but the consts say {value}: \
             update the <!-- map:tool-surface --> line",
            stated.get(key)
        );
    }

    // The two hidden tiers have to partition the hidden set, otherwise the
    // numbers above would describe a surface nobody can call.
    assert_eq!(
        TOOL_ALIASES.len() + ALIAS_RETIRED.len(),
        registered - exposed,
        "aliased + retired must be exactly the hidden set (a hidden name that is \
         neither would answer \"Tool not found\" for a capability that exists)"
    );
}

