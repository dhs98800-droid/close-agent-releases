//! v3.1.2 — long-term memory tools shared by every front end.
//!
//! Four tools expose the durable [MemoryStore](crate::memory_store) to the
//! model so facts can survive a conversation boundary:
//!
//! * `memory_write`  — remember a fact (id optional; same id updates in place);
//! * `memory_search` — search across EVERY scope (cross-session recall);
//! * `memory_list`   — list entries of one scope group or all scopes;
//! * `memory_delete` — forget one entry by id.
//!
//! The same store backs the GUI memory panel, the CLI `close memory`
//! subcommand and the prompt digest ([crate::agent::set_active_memory_store]),
//! so a fact written by a tool is visible to the next session's prompt and to
//! the user's UI.

use std::sync::Arc;

use crate::memory_store::{MemoryEntry, MemoryScope, MemoryStore, scope_matches};
use crate::tool::{int_param, object_schema, str_param, FnTool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};

/// What the memory tools need from the front end that registered them.
#[derive(Clone)]
pub struct MemoryToolContext {
    pub store: Arc<MemoryStore>,
    /// Current conversation id for `scope = "session"`.
    pub session: Arc<dyn Fn() -> String + Send + Sync>,
    /// Current project root for `scope = "auto"` / `"project"`.
    pub project: Arc<dyn Fn() -> String + Send + Sync>,
}

impl MemoryToolContext {
    /// Default context: project root follows the active sandbox workspace,
    /// session scope requires an explicit id until a front end overrides it.
    pub fn new(store: Arc<MemoryStore>) -> Self {
        let project = Arc::new(|| {
            let workspace = crate::sandbox::Policy::current().workspace().to_string_lossy().to_string();
            if workspace.trim().is_empty() {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default()
            } else {
                workspace
            }
        }) as Arc<dyn Fn() -> String + Send + Sync>;
        let session = Arc::new(String::new) as Arc<dyn Fn() -> String + Send + Sync>;
        Self { store, session, project }
    }

    /// Override the conversation id resolver.
    pub fn with_session(mut self, f: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.session = Arc::new(f);
        self
    }

    /// Override the project root resolver.
    pub fn with_project(mut self, f: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.project = Arc::new(f);
        self
    }
}

/// Resolve a scope spelling from tool/API input into a concrete scope.
///
/// Accepted forms: `auto` (project root, else global), `global`, `project`,
/// `project:<root>`, `session`, `session:<id>`.
pub fn resolve_scope(spec: Option<&str>, session: &str, project: &str) -> Result<MemoryScope, String> {
    let raw = spec.unwrap_or("auto").trim();
    let lower = raw.to_ascii_lowercase();
    if raw.is_empty() || lower == "auto" {
        if project.trim().is_empty() {
            return Ok(MemoryScope::Global);
        }
        return Ok(MemoryScope::Project { root: project.trim().to_string() });
    }
    if lower == "global" {
        return Ok(MemoryScope::Global);
    }
    if lower == "project" {
        if project.trim().is_empty() {
            return Err("scope 'project' needs a project root; pass 'project:<path>'".into());
        }
        return Ok(MemoryScope::Project { root: project.trim().to_string() });
    }
    if let Some(root) = raw.strip_prefix("project:") {
        if root.trim().is_empty() {
            return Err("scope 'project:' needs a non-empty root path".into());
        }
        return Ok(MemoryScope::Project { root: root.trim().to_string() });
    }
    if lower == "session" {
        if session.trim().is_empty() {
            return Err("scope 'session' needs an active conversation; pass 'session:<id>'".into());
        }
        return Ok(MemoryScope::Session { id: session.trim().to_string() });
    }
    if let Some(id) = raw.strip_prefix("session:") {
        if id.trim().is_empty() {
            return Err("scope 'session:' needs a non-empty conversation id".into());
        }
        return Ok(MemoryScope::Session { id: id.trim().to_string() });
    }
    Err(format!(
        "unknown scope {raw:?}; use auto / global / project / project:<root> / session / session:<id>"
    ))
}

fn require_str(args: &ToolArgs, name: &str, hint: &str) -> Result<String, anyhow::Error> {
    match args.get(name).and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        Some(_) => Err(anyhow::anyhow!("{name} must not be blank — {hint}")),
        None => Err(anyhow::anyhow!("missing required parameter '{name}' — {hint}")),
    }
}

fn parse_tags(value: Option<&serde_json::Value>) -> Vec<String> {
    match value {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_limit(args: &ToolArgs, key: &str, default: usize) -> usize {
    args.get(key)
        .or_else(|| args.get(if key == "k" { "limit" } else { "k" }))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(default)
        .clamp(1, 50)
}

fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Render one entry as a single model-readable line.
pub fn format_entry(entry: &MemoryEntry) -> String {
    let tags = if entry.tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", entry.tags.join(", "))
    };
    format!(
        "- [{}] {} (hits={}) {}{}",
        entry.scope.key(),
        entry.id,
        entry.hits,
        flatten(&entry.text),
        tags
    )
}

/// Derive a deterministic id for a fact that did not name one.
pub fn derive_memory_id(scope: &MemoryScope, text: &str) -> String {
    let digest = blake3::hash(format!("{}|{}", scope.key(), text.trim()).as_bytes());
    let hex = digest.to_hex();
    format!("mem-{}", &hex[..8])
}

/// Register the four memory tools on a registry.
pub fn register_memory_tools(registry: &ToolRegistry, ctx: MemoryToolContext) {
    // memory_write
    {
        let ctx = ctx.clone();
        registry.register(FnTool::new(
            ToolSpec {
                name: "memory_write".into(),
                description: "Remember a fact across sessions (long-term memory). Use when the user asks you to remember something or states a durable preference/constraint. id is optional: writing the same id updates it in place; omit it to derive one from the text. scope: auto (current project), global, project, project:<path>, session, session:<id>.".into(),
                parameters: object_schema(
                    vec!["text"],
                    serde_json::json!({
                        "text": str_param("The fact to remember"),
                        "id": str_param("Optional stable id, e.g. validation-drink"),
                        "scope": str_param("auto (default) | global | project | project:<path> | session | session:<id>"),
                        "tags": serde_json::json!({
                            "oneOf": [
                                {"type": "array", "items": {"type": "string"}},
                                {"type": "string"}
                            ],
                            "description": "Optional labels (array or comma-separated string)"
                        })
                    }),
                ),
            },
            move |args: ToolArgs| -> anyhow::Result<ToolOutput> {
                let text = require_str(&args, "text", "pass the fact you want to remember")?;
                let session = (ctx.session)();
                let project = (ctx.project)();
                let scope = resolve_scope(args.get("scope").and_then(|v| v.as_str()), &session, &project)
                    .map_err(anyhow::Error::msg)?;
                let id = args
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| derive_memory_id(&scope, &text));
                let mut entry = MemoryEntry::new(id.clone(), scope.clone(), text);
                entry.tags = parse_tags(args.get("tags"));
                let report = ctx.store.add(entry).map_err(|e| anyhow::anyhow!("memory_write failed: {e}"))?;
                Ok(format!(
                    "Saved memory '{id}' in {} ({}; {} evicted)",
                    scope.key(),
                    if report.replaced { "updated in place" } else { "new" },
                    report.evicted_count()
                ))
            },
        ));
    }
    // memory_search
    {
        let ctx = ctx.clone();
        registry.register(FnTool::new(
            ToolSpec {
                name: "memory_search".into(),
                description: "Search long-term memory across EVERY scope and session (cross-session recall). Use when historical preferences, facts or earlier decisions may be relevant. scope optionally narrows to all (default), global, project, project:<path>, session, session:<id>.".into(),
                parameters: object_schema(
                    vec!["query"],
                    serde_json::json!({
                        "query": str_param("Keywords / phrase to search for (case-insensitive substring)"),
                        "k": int_param("Maximum number of memories to return (default 10, max 50)"),
                        "scope": str_param("all (default) | global | project | project:<path> | session | session:<id>")
                    }),
                ),
            },
            move |args: ToolArgs| -> anyhow::Result<ToolOutput> {
                let query = require_str(&args, "query", "pass what you are looking for")?;
                let k = parse_limit(&args, "k", 10);
                let filter = args.get("scope").and_then(|v| v.as_str());
                let hits = ctx.store.search_in(&query, filter, k);
                if hits.is_empty() {
                    return Ok("(no matching memories)".to_string());
                }
                for hit in &hits {
                    let _ = ctx.store.touch(&hit.id);
                }
                Ok(hits.iter().map(format_entry).collect::<Vec<_>>().join("\n"))
            },
        ));
    }
    // memory_list
    {
        let ctx = ctx.clone();
        registry.register(FnTool::new(
            ToolSpec {
                name: "memory_list".into(),
                description: "List remembered facts (all scopes by default, or one scope filter). Use to review what is stored before telling the user what you remember.".into(),
                parameters: object_schema(
                    Vec::<&str>::new(),
                    serde_json::json!({
                        "scope": str_param("all (default) | global | project | project:<path> | session | session:<id>"),
                        "limit": int_param("Maximum entries (default 50, max 50)")
                    }),
                ),
            },
            move |args: ToolArgs| -> anyhow::Result<ToolOutput> {
                let limit = parse_limit(&args, "limit", 50);
                let filter = args.get("scope").and_then(|v| v.as_str());
                let entries = ctx.store.list_in(filter, limit);
                if entries.is_empty() {
                    return Ok("(no memories)".to_string());
                }
                let scope = filter.unwrap_or("all");
                Ok(format!(
                    "Memories in {scope} ({}):\n{}",
                    entries.len(),
                    entries.iter().map(format_entry).collect::<Vec<_>>().join("\n")
                ))
            },
        ));
    }
    // memory_delete
    {
        let ctx = ctx.clone();
        registry.register(FnTool::new(
            ToolSpec {
                name: "memory_delete".into(),
                description: "Forget one remembered fact by its id. Use when the user asks to forget or correct something the memory store holds.".into(),
                parameters: object_schema(
                    vec!["id"],
                    serde_json::json!({
                        "id": str_param("Id of the memory to delete (see memory_list / memory_search)")
                    }),
                ),
            },
            move |args: ToolArgs| -> anyhow::Result<ToolOutput> {
                let id = require_str(&args, "id", "pass the memory id to forget (list them with memory_list)")?;
                match ctx.store.remove(&id) {
                    Ok(true) => Ok(format!("Deleted memory '{id}'")),
                    Ok(false) => Ok(format!("No memory with id '{id}'")),
                    Err(e) => Err(anyhow::anyhow!("memory_delete failed: {e}")),
                }
            },
        ));
    }
}

/// Convenience: search helper used by the GUI API and tests.
pub fn search_memories(store: &MemoryStore, query: &str, scope: Option<&str>, limit: usize) -> Vec<MemoryEntry> {
    store.search_in(query, scope, limit)
}

/// Whether a scope filter matches an entry (re-exported for front ends).
pub fn entry_in_scope(entry: &MemoryEntry, filter: Option<&str>) -> bool {
    scope_matches(&entry.scope, filter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_store::{activate_for_thread, MemoryError};
    use std::sync::Mutex;

    fn fixture() -> (ToolRegistry, Arc<MemoryStore>, Arc<Mutex<String>>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::open(dir.path()).unwrap());
        let session = Arc::new(Mutex::new("sess-A".to_string()));
        let s2 = session.clone();
        let project = dir.path().to_string_lossy().to_string();
        let a = project.clone();
        let ctx = MemoryToolContext::new(store.clone())
            .with_session(move || s2.lock().unwrap().clone())
            .with_project(move || a.clone());
        let reg = ToolRegistry::new();
        register_memory_tools(&reg, ctx);
        (reg, store, session, dir)
    }

    fn run(reg: &ToolRegistry, name: &str, args: serde_json::Value) -> anyhow::Result<String> {
        reg.tool(name).expect("tool registered").run(args)
    }

    #[test]
    fn write_search_list_delete_round_trip() {
        let (reg, store, _session, _dir) = fixture();
        let out = run(&reg, "memory_write", serde_json::json!({"text": "validation drink is lapsang-42", "id": "drink", "scope": "global", "tags": ["pref", "drink"]})).unwrap();
        assert!(out.contains("Saved memory 'drink'"));
        assert!(out.contains("new"));
        let listed = run(&reg, "memory_list", serde_json::json!({"scope": "global"})).unwrap();
        assert!(listed.contains("[global] drink"), "{listed}");
        assert!(listed.contains("hits=0"));
        assert!(listed.contains("[pref, drink]"));
        let found = run(&reg, "memory_search", serde_json::json!({"query": "lapsang"})).unwrap();
        assert!(found.contains("drink") && found.contains("lapsang-42"), "{found}");
        assert_eq!(store.get("drink").unwrap().hits, 1, "search touches returned hits");
        // Updating the same id replaces in place.
        let upd = run(&reg, "memory_write", serde_json::json!({"text": "validation drink is lapsang-43", "id": "drink", "scope": "global"})).unwrap();
        assert!(upd.contains("updated in place"), "{upd}");
        assert_eq!(store.get("drink").unwrap().text, "validation drink is lapsang-43");
        // Delete.
        assert!(run(&reg, "memory_delete", serde_json::json!({"id": "drink"})).unwrap().contains("Deleted"));
        assert!(run(&reg, "memory_delete", serde_json::json!({"id": "drink"})).unwrap().contains("No memory"));
        assert!(run(&reg, "memory_list", serde_json::json!({})).unwrap().contains("(no memories)"));
    }

    #[test]
    fn cross_session_recall_finds_memories_from_another_conversation() {
        let (reg, store, session, _dir) = fixture();
        run(&reg, "memory_write", serde_json::json!({"text": "session A fact: deploy uses blue-green", "id": "a1", "scope": "session"})).unwrap();
        run(&reg, "memory_write", serde_json::json!({"text": "global fact: prefer terse replies", "id": "g1", "scope": "global"})).unwrap();
        // Switch to a NEW conversation: default search is cross-session.
        *session.lock().unwrap() = "sess-B".into();
        let all = run(&reg, "memory_search", serde_json::json!({"query": "fact"})).unwrap();
        assert!(all.contains("session:sess-A") && all.contains("a1"), "{all}");
        assert!(all.contains("[global] g1"), "{all}");
        // Filtering to the new session finds nothing; filtering to the old one does.
        assert!(run(&reg, "memory_search", serde_json::json!({"query": "fact", "scope": "session:sess-B"})).unwrap().contains("(no matching"));
        let old = run(&reg, "memory_search", serde_json::json!({"query": "fact", "scope": "session:sess-A"})).unwrap();
        assert!(old.contains("a1") && !old.contains("g1"));
        assert_eq!(store.count(&MemoryScope::Session { id: "sess-A".into() }), 1);
        // Session scope without an active conversation is actionable, not silent.
        let _ = store;
    }

    #[test]
    fn missing_arguments_are_rejected_with_actionable_messages() {
        let (reg, _store, _session, _dir) = fixture();
        let e = run(&reg, "memory_write", serde_json::json!({})).unwrap_err().to_string();
        assert!(e.contains("text"), "{e}");
        let e = run(&reg, "memory_search", serde_json::json!({})).unwrap_err().to_string();
        assert!(e.contains("query"), "{e}");
        let e = run(&reg, "memory_delete", serde_json::json!({})).unwrap_err().to_string();
        assert!(e.contains("id"), "{e}");
        let e = run(&reg, "memory_write", serde_json::json!({"text": "x", "scope": "bogus"})).unwrap_err().to_string();
        assert!(e.contains("unknown scope"), "{e}");
    }

    #[test]
    fn scope_resolution_and_id_derivation() {
        assert_eq!(resolve_scope(None, "s", "/p").unwrap(), MemoryScope::Project { root: "/p".into() });
        assert_eq!(resolve_scope(Some("global"), "s", "/p").unwrap(), MemoryScope::Global);
        assert_eq!(resolve_scope(Some("session"), "s", "/p").unwrap(), MemoryScope::Session { id: "s".into() });
        assert_eq!(resolve_scope(Some("session:other"), "s", "/p").unwrap(), MemoryScope::Session { id: "other".into() });
        assert_eq!(resolve_scope(Some("project:/x"), "s", "/p").unwrap(), MemoryScope::Project { root: "/x".into() });
        assert!(resolve_scope(Some("project"), "s", "").is_err());
        assert!(resolve_scope(Some("session"), "", "/p").is_err());
        assert!(resolve_scope(Some("nope"), "s", "/p").is_err());
        let id1 = derive_memory_id(&MemoryScope::Global, "same text");
        let id2 = derive_memory_id(&MemoryScope::Global, "same text");
        let id3 = derive_memory_id(&MemoryScope::Global, "other text");
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
        assert!(id1.starts_with("mem-") && id1.len() == 12);
    }

    #[test]
    fn derived_id_and_comma_tags_work_from_tool_arguments() {
        let (reg, store, _session, _dir) = fixture();
        let out = run(&reg, "memory_write", serde_json::json!({
            "text": "CI uses cargo nextest",
            "scope": "global",
            "tags": "build, ci"
        })).unwrap();
        assert!(out.contains("Saved memory 'mem-"), "{out}");
        let entries = store.all_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tags, vec!["build", "ci"]);
    }

    #[test]
    fn shared_store_activation_injects_project_memory_into_prompt_digest() {
        let _guard = crate::test_support::lock_env();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", tmp.path().join("data"));
        std::env::set_var("CLOSE_CODE_HOME", tmp.path().join("home"));
        let store = crate::memory_store::shared_store().expect("shared store");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        store
            .add(MemoryEntry::new(
                "ci-fact",
                MemoryScope::Project { root: project.to_string_lossy().to_string() },
                "CI uses cargo nextest",
            ))
            .unwrap();
        let activated = activate_for_thread().expect("activated");
        assert!(Arc::ptr_eq(&activated, &crate::memory_store::shared_store().unwrap()));
        let prompt = crate::agent::build_system_prompt_for_wire(
            crate::config::AutonomyLevel::Balanced,
            &project.to_string_lossy(),
            "openai",
        );
        assert!(prompt.contains("<project-memory"), "project memory section must be injected");
        assert!(prompt.contains("CI uses cargo nextest"));
        crate::agent::set_active_memory_store(None);
        let _ = store;
    }

    #[test]
    fn store_error_display_is_stable() {
        let e = MemoryError::Invalid("bad".into());
        assert!(e.to_string().contains("bad"));
    }
}
