//! `tool_help` — on-demand tool documentation (v1.0.97).
//!
//! Why this exists: the full manual used to be injected into the system prompt
//! and the full tool descriptions rode along on every request. That was ~11k
//! tokens of mostly-unread prose, paid on every single turn. The manual is now
//! a compact index (name + required args + one sentence) and the detail is one
//! tool call away.
//!
//! The doc bundle is rendered from the LIVE registry (`tool_docs`), so this
//! tool can never describe a schema that the tools do not actually have.
//!
//! v1.2.21: a name lookup that resolves nothing, and a `query` that the
//! substring search misses, are no longer dead ends. Both now continue with up
//! to [`MAX_CANDIDATES`] capability-level candidates produced by
//! [`crate::tool_search::search`], built from the same cached docs — so the
//! withheld surface (replaced built-ins and callable-but-unadvertised MCP tools)
//! is reachable by what it does, not only by a name the model had to remember.

use crate::tool::{ToolArgs, ToolOutput, ToolSpec};

pub struct ToolHelpTool;

impl crate::tool::Tool for ToolHelpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "tool_help".to_string(),
            description: "Show full documentation for one or more tools. Returns what the tool \
                          does, every parameter, which are required, and the exact JSON schema. \
                          Call this before using a tool you have not used in this session, and \
                          whenever a tool call failed because of its arguments. With no arguments \
                          it lists every tool with a one-line summary; with `query` it searches \
                          tool names and descriptions. A name that does not resolve exactly, or a \
                          query with no substring hit, still answers with up to 5 capability-level \
                          candidates instead of a dead end."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "tools": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Tool names to document, e.g. [\"grep_files\", \"read_file\"]."
                    },
                    "query": {
                        "type": "string",
                        "description": "Keyword to search tool names and descriptions when you do not know the tool name."
                    }
                }
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let names: Vec<String> = args
            .get("tools")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        if names.is_empty() {
            // No names: an explicit query searches, otherwise re-print the index.
            return Ok(match args.get("query").and_then(|v| v.as_str()) {
                Some(q) if !q.trim().is_empty() => search_answer(q),
                // v1.x: the tool's own index is the exposed surface, stable
                // ordered and capped (tool_docs::help_index), so a long tail
                // can never turn a lookup into a second manual.
                _ => crate::tool_docs::help_index(),
            });
        }
        let mut out = crate::tool_docs::help_for(&names);
        // An unknown name is still reported — the caller did guess — but it is
        // no longer a dead end: the same answer carries the closest candidates.
        if let Some(missing) = unknown_names(&names) {
            append_candidates(&mut out, &missing.join(" "));
        }
        if let Some(note) = mcp_note(&names) {
            out.push('\n');
            out.push_str(&note);
        }
        Ok(out)
    }
}

/// Up to how many capability-level candidates `tool_help` returns.
///
/// Five is enough to cover the sibling tools of one capability (the file
/// family, the run family) without turning a lookup into a second index, which
/// is the cost this tool exists to avoid.
pub const MAX_CANDIDATES: usize = 5;

/// The phrase `tool_docs::search` prints when the exposed surface has no hit.
///
/// Matched as a marker on purpose: `render_search` is the one place that
/// decides "miss", and re-deriving that decision here would let the two drift.
const NO_MATCH_MARKER: &str = "No tool matches";

/// One `query` lookup: the existing substring search, continued with capability
/// retrieval when it finds nothing.
///
/// `tool_docs::search` is the shortest path when the caller nearly knows the
/// name (it matches names and descriptions as substrings over the EXPOSED
/// surface). It misses on a spaced name (`read file`), a typo and a pure
/// capability phrase — exactly the cases where a model needs candidates rather
/// than "No tool matches".
fn search_answer(query: &str) -> String {
    let mut out = crate::tool_docs::search(query);
    if out.contains(NO_MATCH_MARKER) {
        append_candidates(&mut out, query);
    }
    out
}

/// The registry's retrieval corpus, taken from the cached docs.
///
/// `docs.specs` is the exposed surface and `docs.hidden` everything withheld:
/// replaced built-ins (which `tool_search` flags with their replacement) and MCP
/// tools (callable by name, with no replacement). Both are searchable here — the
/// scorer guarantees a hidden hit never displaces an exposed one.
fn corpus() -> Vec<crate::tool_search::ToolMeta> {
    match crate::tool_docs::current() {
        Some(docs) => crate::tools::searchable_meta(&docs.specs, &docs.hidden),
        // No registry yet: `help_for`/`search` already answer with the
        // "still starting" text, and inventing candidates here would be a lie.
        None => Vec::new(),
    }
}

/// Capability-level candidates for `query`, or `None` when nothing matches.
fn candidates_block(query: &str) -> Option<String> {
    if query.trim().is_empty() {
        return None;
    }
    let corpus = corpus();
    if corpus.is_empty() {
        return None;
    }
    let hits = crate::tool_search::search(query, &corpus, crate::tools::TOOL_ALIASES, MAX_CANDIDATES);
    if hits.is_empty() {
        return None;
    }
    Some(format!(
        "Candidate tools (capability search, up to {MAX_CANDIDATES}; look up a name again for the full schema):\n{}",
        crate::tool_search::format_hits(&hits)
    ))
}

/// Append the candidate block to `out`, keeping one blank line between it and
/// whatever the existing answer already said.
fn append_candidates(out: &mut String, query: &str) {
    let Some(block) = candidates_block(query) else { return };
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str(&block);
}

/// Names that neither the exposed surface nor the hidden set knows.
///
/// `None` when every requested name resolved, and when no registry is cached yet
/// (`help_for` already answers that case with its "still starting" text).
fn unknown_names(names: &[String]) -> Option<Vec<String>> {
    let docs = crate::tool_docs::current()?;
    let missing: Vec<String> = names
        .iter()
        .map(|raw| raw.trim().trim_matches('`'))
        .filter(|name| !name.is_empty())
        .filter(|name| {
            !docs.specs.iter().any(|spec| spec.name.eq_ignore_ascii_case(name))
                && !docs.hidden.iter().any(|spec| spec.name.eq_ignore_ascii_case(name))
        })
        .map(|name| name.to_string())
        .collect();
    (!missing.is_empty()).then_some(missing)
}

/// Correction for MCP names.
///
/// `tool_docs` renders every withheld name with its "no longer available" hint,
/// because it cannot tell a replaced built-in from a callable-but-unadvertised
/// MCP tool. For `mcp__*` that hint is wrong — the tool runs fine — so the
/// answer says so instead of telling the model the capability is gone.
fn mcp_note(names: &[String]) -> Option<String> {
    let docs = crate::tool_docs::current()?;
    let asks_for_mcp = names.iter().any(|raw| {
        let name = raw.trim().trim_matches('`');
        name.starts_with(crate::tools::mcp_registry::MCP_PREFIX)
            && docs.hidden.iter().any(|spec| spec.name.eq_ignore_ascii_case(name))
    });
    asks_for_mcp.then(|| {
        "> Note: `mcp__*` tools can still be called directly; they are only outside the model tool surface. The \"no longer available\" note above applies only to replaced legacy built-in names.\n"
            .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Tool, ToolRegistry};

    fn registry() -> ToolRegistry {
        let reg = ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        reg
    }

    #[test]
    fn documents_a_named_tool_with_schema() {
        // Populates the process-wide doc cache as a side effect.
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "tools": ["grep_files"] }))
            .unwrap();
        assert!(out.contains("grep_files"), "names the tool: {out}");
        assert!(out.contains("Required:"), "lists required params: {out}");
        assert!(out.contains("Schema:"), "prints the schema: {out}");
        assert!(out.contains("\"properties\""), "schema is the real one");
    }

    #[test]
    fn unknown_tool_is_reported_with_the_real_names() {
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "tools": ["no_such_tool"] }))
            .unwrap();
        assert!(out.contains("No such tool"), "{out}");
        assert!(out.contains("read_file"), "suggests real names: {out}");
    }

    #[test]
    fn no_arguments_prints_the_index() {
        let out = ToolHelpTool.run(serde_json::json!({})).unwrap();
        // v1.x tool-surface convergence: the index documents the EXPOSED
        // surface. A hidden built-in is reachable through TOOL_ALIASES, but it
        // is not advertised — offering a name the model must not pick is worse
        // than not offering it.
        assert!(out.contains("tool_help"), "index mentions itself: {out}");
        for name in crate::tools::MODEL_EXPOSED_TOOLS {
            assert!(out.contains(name), "index is missing {name}");
        }
    }

    #[test]
    fn query_searches_names_and_descriptions() {
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "query": "todo" }))
            .unwrap();
        // v1.x: searched over the exposed surface, so the probe uses an
        // exposed tool (`screenshot` is now hidden behind workspace_read).
        assert!(out.contains("todo_write"), "{out}");
    }

    #[test]
    fn resolved_schema_matches_the_registry() {
        let reg = registry();
        let spec = reg.spec("web_search").expect("web_search registered");
        let out = ToolHelpTool
            .run(serde_json::json!({ "tools": ["web_search"] }))
            .unwrap();
        // The required-parameter list must be derived from the live schema, not
        // from a hand-written string that can drift.
        let required: Vec<String> = spec
            .parameters
            .get("required")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        for r in required {
            assert!(out.contains(&r), "missing required param {r} in {out}");
        }
    }

    // ===== v1.x tool-surface convergence: the help index is the EXPOSED surface =======

    /// Built-ins that are registered but withheld from the model.
    fn hidden_names() -> Vec<&'static str> {
        crate::tools::BUILTIN_TOOL_NAMES
            .iter()
            .copied()
            .filter(|n| !crate::tools::MODEL_EXPOSED_TOOLS.contains(n))
            .collect()
    }

    #[test]
    fn index_lists_only_the_exposed_surface() {
        let _ = registry();
        let out = ToolHelpTool.run(serde_json::json!({})).unwrap();
        for name in crate::tools::MODEL_EXPOSED_TOOLS {
            assert!(
                out.contains(&format!("- `{name}`")),
                "exposed tool {name} is missing from the index: {out}"
            );
        }
        for name in hidden_names() {
            assert!(
                !out.contains(&format!("- `{name}`")),
                "hidden tool {name} is still advertised in the index: {out}"
            );
        }
    }

    #[test]
    fn index_is_capped_at_the_documented_limit() {
        let _ = registry();
        let out = crate::tool_docs::help_index();
        let n = out.chars().count();
        assert!(
            n <= crate::tool_docs::HELP_INDEX_MAX_CHARS,
            "index is {n} chars, over the {} cap",
            crate::tool_docs::HELP_INDEX_MAX_CHARS
        );
        // v4.0.1: every exposed tool must appear WITH its complete first-sentence
        // purpose — no row may degrade to a bare name.
        for name in crate::tools::MODEL_EXPOSED_TOOLS {
            let row = out
                .lines()
                .find(|l| l.starts_with(&format!("- `{name}` — ")))
                .unwrap_or_else(|| panic!("{name} has no purpose row in the index: {out}"));
            let (_, purpose) = row.split_once(" — ").unwrap();
            assert!(
                purpose.ends_with('.') && !purpose.ends_with("..."),
                "{name}: purpose is not a complete sentence: {purpose}"
            );
        }
    }

    #[test]
    fn index_order_is_stable_and_canonical() {
        let _ = registry();
        let first = crate::tool_docs::help_index();
        let second = crate::tool_docs::help_index();
        assert_eq!(first, second, "two lookups must return identical text");
        let mut last = 0usize;
        for name in crate::tools::MODEL_EXPOSED_TOOLS {
            let pos = first
                .find(&format!("- `{name}`"))
                .unwrap_or_else(|| panic!("{name} missing from the index"));
            assert!(pos >= last, "{name} is out of canonical order");
            last = pos;
        }
    }

    #[test]
    fn empty_query_returns_the_index() {
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "query": "   " }))
            .unwrap();
        assert!(out.starts_with("Tool index"), "{out}");
        assert!(out.contains("- `read_file`"), "{out}");
    }

    #[test]
    fn hidden_tool_name_returns_its_docs_plus_the_replacement() {
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "tools": ["edit_file"] }))
            .unwrap();
        // The REAL documentation still comes back...
        assert!(out.contains("## `edit_file`"), "{out}");
        assert!(out.contains("Required:"), "{out}");
        assert!(out.contains("Schema:"), "{out}");
        // ...with the redirect, and never a bare "unknown tool".
        assert!(out.contains("no longer available"), "{out}");
        assert!(out.contains("use `apply_patch` instead"), "{out}");
        assert!(out.contains("`apply_patch`"), "{out}");
        assert!(!out.contains("No such tool"), "{out}");
    }

    /// v3.0.6 (T-P0-7): this test used to demand an EXPOSED REPLACEMENT for
    /// every hidden built-in — the very assumption that pushed 15 incapable
    /// targets into `TOOL_ALIASES` (`glob_files -> list_dir` dropped its
    /// pattern, `screenshot -> workspace_read` dropped its path). What the
    /// documentation must be able to say is now two-tiered: a re-routed name
    /// points at its replacement, and a retired name points at nothing at all,
    /// because its own body is still the answer.
    ///
    /// Note for the coordination report: `tool_docs::hidden_hint` still prints
    /// "该工具已不可用" for a retired name, which overstates it — a retired
    /// built-in is hidden from the INDEX but still callable. The wording lives
    /// in `close-core/src/tool_docs.rs`, outside this task's scope.
    #[test]
    fn every_hidden_builtin_is_documented_and_its_redirect_is_truthful() {
        let _ = registry();
        let hidden = hidden_names();
        assert!(!hidden.is_empty(), "the fixture expects hidden built-ins");
        for name in hidden {
            let out = crate::tool_docs::help_for(&[name.to_string()]);
            assert!(out.contains(&format!("## `{name}`")), "{name}: {out}");
            assert!(out.contains("no longer available"), "{name}: {out}");
            match crate::tools::TOOL_ALIASES.iter().find(|(old, _)| *old == name) {
                Some((_, target)) => {
                    assert!(out.contains(&format!("`{target}`")), "{name} must point at {target}: {out}");
                    assert!(
                        crate::tools::MODEL_EXPOSED_TOOLS.contains(target),
                        "{name} redirects to {target}, which is itself hidden"
                    );
                }
                None => assert!(
                    crate::tools::ALIAS_RETIRED.iter().any(|(r, _)| *r == name),
                    "{name} is hidden but neither re-routed nor retired — the docs cannot say what to call"
                ),
            }
        }
    }

    #[test]
    fn hidden_tools_never_appear_as_search_candidates() {
        let _ = registry();
        let out = crate::tool_docs::search("read");
        for name in hidden_names() {
            assert!(
                !out.contains(&format!("- `{name}`")),
                "hidden tool {name} was offered as a search hit: {out}"
            );
        }
    }

    #[test]
    fn unknown_tool_lists_only_exposed_names() {
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "tools": ["no_such_tool"] }))
            .unwrap();
        assert!(out.contains("No such tool"), "{out}");
        let available = out.split("Available:").nth(1).expect("available list");
        // v3.2: match whole identifier tokens, not raw substrings — the exposed
        // document_recalculate legitimately contains the hidden name calc as a
        // substring ("re-calc-ulate") while never offering the calc tool.
        let tokens: std::collections::HashSet<&str> = available
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|t| !t.is_empty())
            .collect();
        for name in hidden_names() {
            assert!(
                !tokens.contains(name),
                "the Available list offers the hidden tool {name}: {out}"
            );
        }
    }

    #[test]
    fn unicode_tool_name_is_reported_without_panicking() {
        let _ = registry();
        let out = ToolHelpTool
            .run(serde_json::json!({ "tools": ["搜索工具"] }))
            .unwrap();
        assert!(out.contains("搜索工具"), "the requested name is echoed: {out}");
        assert!(out.contains("No such tool"), "{out}");
        // A Unicode keyword search must also stay a clean miss, not a panic or
        // a broken slice.
        let hit = ToolHelpTool
            .run(serde_json::json!({ "query": "视频搜索" }))
            .unwrap();
        assert!(hit.contains("No tool matches"), "{hit}");
    }
}
