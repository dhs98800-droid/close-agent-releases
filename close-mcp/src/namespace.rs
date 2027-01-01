//! `mcp__<server>__<tool>` naming: sanitisation and collision detection.
//!
//! An MCP server chooses its tool names freely, so they can contain spaces,
//! slashes, dots or a literal `__`. Those are unusable in a registry that other
//! tools, prompts and docs index by name, and a delimiter that appears inside a
//! part makes the composite name ambiguous. Every part is therefore sanitised to
//! `[A-Za-z0-9-]_` with runs of `_` collapsed, so the composite form
//! `mcp__<server>__<tool>` has exactly one unambiguous reading.
//!
//! Sanitising can map two different servers or tools onto the same name (say a
//! server `"a b"` and a server `"a_b"`). Silently registering both would let one
//! tool shadow the other — the caller would call one and get the other. So a
//! collision is reported as a [`Collision`] and the second tool is skipped.

use std::collections::BTreeMap;

/// Prefix every MCP tool name carries.
pub const PREFIX: &str = "mcp";

/// Delimiter between the prefix, the server and the tool.
pub const SEPARATOR: &str = "__";

/// Longest sanitised part, in characters. Keeps a composite name readable in a
/// prompt, a log line and a UI row.
pub const MAX_PART_CHARS: usize = 48;

/// Sanitise one part (a server or tool name) of a composite tool name.
///
/// * ASCII letters, digits and `-` are kept as they are (tool names are
///   case-sensitive in MCP, so case is preserved).
/// * Every other character — including whitespace and non-ASCII — becomes `_`.
/// * Runs of `_` collapse to one and leading/trailing `_` are trimmed, so a part
///   can never contain [`SEPARATOR`].
/// * The result is capped at [`MAX_PART_CHARS`].
/// * A part that sanitises to nothing becomes `"unnamed"`; two such parts then
///   collide, which is reported rather than silently merged.
pub fn sanitize(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    let mut last_underscore = false;
    for ch in part.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            last_underscore = false;
        } else if !last_underscore {
            out.push('_');
            last_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_');
    let capped: String = trimmed.chars().take(MAX_PART_CHARS).collect();
    let capped = capped.trim_end_matches('_').to_string();
    if capped.is_empty() {
        "unnamed".to_string()
    } else {
        capped
    }
}

/// The registry name of one MCP tool: `mcp__<server>__<tool>`, both parts
/// sanitised.
pub fn tool_name(server: &str, tool: &str) -> String {
    format!("{PREFIX}{SEPARATOR}{}{SEPARATOR}{}", sanitize(server), sanitize(tool))
}

/// Inverse of [`tool_name`] for a name produced by it: the sanitised server and
/// tool parts.
///
/// Returns `None` when `full` is not an MCP tool name.
pub fn split(full: &str) -> Option<(&str, &str)> {
    let rest = full.strip_prefix(PREFIX)?.strip_prefix(SEPARATOR)?;
    rest.split_once(SEPARATOR)
}

/// Which server and tool own a composite name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The configured server name, as written in `mcp.json`.
    pub server: String,
    /// The tool name as the server advertised it.
    pub tool: String,
}

/// Why two names collided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionKind {
    /// The same server advertised the same tool name twice.
    DuplicateTool,
    /// Two different servers/tools sanitised onto the same composite name.
    SanitisedNameClash,
}

/// A second tool tried to claim a name that is already taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    /// The composite name both sides want.
    pub name: String,
    /// The tool that holds the name.
    pub existing: Owner,
    /// The tool that was refused.
    pub incoming: Owner,
    /// Why the two collided.
    pub kind: CollisionKind,
}

impl std::fmt::Display for Collision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            CollisionKind::DuplicateTool => write!(
                f,
                "server '{}' advertised tool '{}' twice; the duplicate was skipped",
                self.incoming.server, self.incoming.tool
            ),
            CollisionKind::SanitisedNameClash => write!(
                f,
                "'{}' and '{}' both map to the tool name '{}' (held by server '{}'); \
                 the second was skipped",
                self.existing.server, self.incoming.server, self.name, self.existing.server
            ),
        }
    }
}

/// Tracks the composite names handed out so far, so a collision is reported
/// once, at registration time, instead of the second tool silently replacing or
/// shadowing the first.
#[derive(Debug, Default)]
pub struct NamespaceIndex {
    seen: BTreeMap<String, Owner>,
}

impl NamespaceIndex {
    /// An empty index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim the composite name for `server`/`tool`.
    ///
    /// `Ok(name)` returns the sanitised composite name; `Err` means another tool
    /// already owns it and this one must be skipped.
    // A collision is a rare, human-reported refusal at registration time, not a
    // hot path error; boxing it would only add indirection to the diagnostics.
    #[allow(clippy::result_large_err)]
    pub fn claim(&mut self, server: &str, tool: &str) -> Result<String, Collision> {
        let name = tool_name(server, tool);
        if let Some(existing) = self.seen.get(&name).cloned() {
            let incoming = Owner {
                server: server.to_string(),
                tool: tool.to_string(),
            };
            let kind = if existing.server == server {
                CollisionKind::DuplicateTool
            } else {
                CollisionKind::SanitisedNameClash
            };
            return Err(Collision { name, existing, incoming, kind });
        }
        self.seen.insert(
            name.clone(),
            Owner { server: server.to_string(), tool: tool.to_string() },
        );
        Ok(name)
    }

    /// How many names are claimed.
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// True when nothing has been claimed yet.
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// Every claimed name, in sorted order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.seen.keys().map(String::as_str)
    }

    /// Who owns `name`, if anyone.
    pub fn owner(&self, name: &str) -> Option<&Owner> {
        self.seen.get(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_shape_is_unchanged() {
        assert_eq!(tool_name("mock", "echo"), "mcp__mock__echo");
        assert_eq!(tool_name("sse-mock", "sse_echo"), "mcp__sse-mock__sse_echo");
    }

    #[test]
    fn hostile_characters_are_replaced_and_runs_collapsed() {
        assert_eq!(tool_name("my server", "read file"), "mcp__my_server__read_file");
        assert_eq!(tool_name("a/b:c", "x.y"), "mcp__a_b_c__x_y");
        assert_eq!(tool_name("a   b", "t"), "mcp__a_b__t");
        assert_eq!(sanitize("__lead_and_trail__"), "lead_and_trail");
    }

    #[test]
    fn a_double_underscore_inside_a_part_never_reaches_the_composite_name() {
        let name = tool_name("a__b", "c__d");
        assert_eq!(name, "mcp__a_b__c_d");
        assert_eq!(split(&name), Some(("a_b", "c_d")), "the delimiter stays unambiguous");
    }

    #[test]
    fn parts_that_sanitise_to_nothing_get_a_stable_placeholder() {
        assert_eq!(sanitize(""), "unnamed");
        assert_eq!(sanitize("   "), "unnamed");
        assert_eq!(sanitize("\u{5de5}\u{5177}"), "unnamed");
    }

    #[test]
    fn long_parts_are_capped_without_splitting_a_character() {
        let long = "x".repeat(MAX_PART_CHARS + 20);
        let name = tool_name("srv", &long);
        assert_eq!(sanitize(&long).chars().count(), MAX_PART_CHARS);
        assert!(name.len() < MAX_PART_CHARS + 20, "{name}");
    }

    #[test]
    fn split_round_trips_a_generated_name() {
        let name = tool_name("srv", "tool");
        assert_eq!(split(&name), Some(("srv", "tool")));
        assert_eq!(split("not_mcp"), None);
        assert_eq!(split("mcp__only"), None);
    }

    #[test]
    fn a_duplicate_tool_on_one_server_is_reported() {
        let mut index = NamespaceIndex::new();
        assert_eq!(index.claim("srv", "echo").unwrap(), "mcp__srv__echo");
        let err = index.claim("srv", "echo").unwrap_err();
        assert_eq!(err.kind, CollisionKind::DuplicateTool);
        assert!(err.to_string().contains("twice"), "{err}");
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn two_servers_sanitising_to_the_same_name_are_reported() {
        let mut index = NamespaceIndex::new();
        index.claim("a b", "t").unwrap();
        let err = index.claim("a_b", "t").unwrap_err();
        assert_eq!(err.kind, CollisionKind::SanitisedNameClash);
        assert_eq!(err.name, "mcp__a_b__t");
        assert_eq!(err.existing.server, "a b");
        assert_eq!(err.incoming.server, "a_b");
        assert!(err.to_string().contains("both map"), "{err}");
    }

    #[test]
    fn distinct_tools_do_not_collide_and_owners_are_traceable() {
        let mut index = NamespaceIndex::new();
        index.claim("srv", "a").unwrap();
        index.claim("srv", "b").unwrap();
        index.claim("other", "a").unwrap();
        assert_eq!(index.len(), 3);
        assert!(!index.is_empty());
        assert_eq!(index.owner("mcp__other__a").map(|o| o.tool.as_str()), Some("a"));
        assert_eq!(index.names().collect::<Vec<_>>(), ["mcp__other__a", "mcp__srv__a", "mcp__srv__b"]);
        assert!(index.owner("mcp__nope__a").is_none());
    }
}
