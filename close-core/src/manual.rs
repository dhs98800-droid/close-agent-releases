//! P20 task 4: the embedded, immutable technical manual ("factory memory").
//!
//! The manual prose is compiled into the binary via `include_str!`. Its tool
//! table is a `{{TOOL_TABLE}}` placeholder that is rendered from the live tool
//! registry at runtime ([`crate::tool_docs`]) — so the manual can never list a
//! stale tool name or parameter. `read_file` serves it at the virtual path
//! `/manual` (and `TOOL_REFERENCE.md`); write/delete/edit refuse it.

/// The manual template, embedded at compile time. Contains `{{TOOL_TABLE}}`.
pub const MANUAL_TEMPLATE: &str = include_str!("../manual.md");

/// Backwards-compatible alias for the raw template.
pub const MANUAL: &str = MANUAL_TEMPLATE;

/// The virtual path the model uses to read the manual.
pub const MANUAL_PATH: &str = "/manual";

/// Placeholder replaced by the registry-rendered tool table.
const TOOL_TABLE_PLACEHOLDER: &str = "{{TOOL_TABLE}}";

/// The manual with its tool table rendered from the live registry. Falls back
/// to an accurate (registry-derived) table even before a registry is set.
///
/// Render guard: if any `{{...}}` token survives substitution it is replaced
/// with a visible marker (and logged) so the model never receives literal
/// template syntax.
pub fn manual_rendered() -> String {
    // v1.0.97: the prompt carries the COMPACT index, not the wide table.
    // The full table (every description + schema) is ~11k tokens, was paid on
    // every request, and mostly went unread. The detail now lives behind
    // `tool_help`, which renders from this same registry snapshot.
    let table = crate::tool_docs::tool_index_or_default();
    let rendered = MANUAL_TEMPLATE.replace(TOOL_TABLE_PLACEHOLDER, &table);
    if crate::tool_docs::has_unrendered_placeholder(&rendered) {
        tracing::error!("manual rendering left an unrendered {{{{...}}}} placeholder; sanitizing");
        return crate::tool_docs::strip_unrendered_placeholders(&rendered);
    }
    rendered
}

/// Whether a path refers to the immutable manual.
///
/// v1.0.104: this used to match any path ending in `/manual.md`, which made the
/// guard fire on a PROJECT file with that name (`close-core/manual.md`,
/// `docs/manual.md`): `read_file` returned the built-in manual instead of the
/// file, and `write_file`/`edit_file`/`delete_file` refused to touch a file the
/// user was allowed to edit. The virtual manual only exists at the root of the
/// virtual namespace, so a path that carries a directory component is a real
/// file and must be handled as one.
pub fn is_manual_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let p = p.trim_start_matches("./");
    matches!(p, "/manual" | "/manual.md" | "/MANUAL.md" | "/Manual.md"
        | "manual.md" | "MANUAL.md" | "Manual.md")
}

/// Whether a path refers to the generated tool reference document.
pub fn is_tool_reference_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let base = p.rsplit('/').next().unwrap_or(&p);
    base.eq_ignore_ascii_case("TOOL_REFERENCE.md")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolRegistry;

    #[test]
    fn rendered_manual_has_no_placeholders() {
        // Register builtins so the table is real, then render.
        {
            let reg = ToolRegistry::new();
            crate::tools::register_builtins(&reg);
        }
        let rendered = manual_rendered();
        assert!(
            !crate::tool_docs::has_unrendered_placeholder(&rendered),
            "rendered manual must not leak {{{{...}}}} tokens"
        );
        // v1.0.97: the manual carries the compact INDEX (name — purpose), not
        // the wide table; parameters live behind `tool_help`. The intent of this
        // assertion is unchanged: the rendered manual must contain real rows.
        // v1.0.104: tools already on the wire are no longer repeated in the
        // index, so the row count is "everything except the core set".
        assert!(
            rendered.contains("load a tool's schema onto the wire"),
            "the v1.0.128 lookup contract must be present"
        );
        assert!(rendered.contains("`read_file`"), "tool rows must be present");
        let rows = rendered.matches("\n- `").count();
        assert!(rows >= 12, "the index should list the long-tail tools, found {rows} rows");
    }

    #[test]
    fn placeholder_detector_works() {
        assert!(crate::tool_docs::has_unrendered_placeholder("a {{TOOL_TABLE}} b"));
        assert!(!crate::tool_docs::has_unrendered_placeholder("a plain table b"));
        assert!(!crate::tool_docs::has_unrendered_placeholder("{}"));
        let cleaned = crate::tool_docs::strip_unrendered_placeholders("x {{FOO}} y");
        assert!(!crate::tool_docs::has_unrendered_placeholder(&cleaned));
        assert!(cleaned.contains("[unrendered-template]"));
    }
}
