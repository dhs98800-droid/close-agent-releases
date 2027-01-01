//! MCP tools in the tool registry: namespace, schema conversion, exposure.
//!
//! `close-mcp` already connects a server and lists its tools, but a listed tool
//! is invisible to the model until it is *registered*: prompt building, the
//! tool table and `tool_help` all read the registry, not the MCP client. This
//! module is that last hop — it turns one `tools/list` answer into registry
//! entries and nothing else.
//!
//! # Namespace
//!
//! Every MCP tool is registered under `mcp__<server>__<tool>` (the convention
//! `close-core/src/tools/README.md` already names). The two components are
//! derived from the server / tool names by [`mcp_tool_name`]:
//!
//! * every character that is not an ASCII letter or digit becomes `_`
//!   (`-`, `.`, `/`, spaces, CJK and emoji included) — the wire sides of every
//!   provider only promise `^[A-Za-z0-9_-]{1,64}$`, so a Unicode tool name
//!   cannot be sent verbatim;
//! * runs of such characters collapse to ONE `_` and leading/trailing `_` are
//!   trimmed, so `my-server.2 beta` becomes `my_server_2_beta` instead of a
//!   wall of underscores;
//! * the server component is capped at [`MAX_SERVER_COMPONENT_LEN`] and the
//!   tool component at [`MAX_TOOL_COMPONENT_LEN`], which keeps the whole name
//!   at or below [`MAX_TOOL_NAME_LEN`] (5 + 16 + 2 + 40 = 63);
//! * ASCII case is preserved: `ReadFile` and `readfile` are different server
//!   tools and stay different names.
//!
//! Sanitising and truncating are lossy, so two distinct names can land on the
//! same result (`a.b` / `a-b`, or two too-long names sharing a prefix). That is
//! detected and reported as [`McpRegisterError::DuplicateName`] — never
//! silently overwritten, and never a second tool with the same name.
//!
//! # Schema downgrade
//!
//! MCP sends JSON Schema; our providers get a JSON-Schema object through
//! `ToolSpec::parameters`. [`convert_input_schema`] therefore:
//!
//! * forces the ROOT to `{"type": "object", ...}` with an object `properties`
//!   (a tool is called with one JSON object, whatever the server claimed);
//! * keeps `properties`, `items`, `required`, `enum`, `const`, `oneOf`,
//!   `anyOf`, `allOf`, `prefixItems`, `additionalProperties`, defaults and
//!   formats, recursing into nested objects, array items and combinator
//!   branches;
//! * **a subschema with no `type` is treated as `string`** and one `warn` is
//!   recorded per such field (the path, e.g. `properties.options.limit`, is
//!   also returned in [`McpRegistration::degraded_schema_fields`] so the
//!   downgrade is observable without a log subscriber). Two cases are not
//!   guessed at: `enum`/`const` give their own scalar type when all values
//!   agree, and a `$ref` declares its type elsewhere, so neither is forced to
//!   `string`;
//! * drops `$schema` (a document keyword, meaningless inside a tool
//!   parameter) and filters `required` down to names actually declared in
//!   `properties` — providers reject a required key that does not exist, so
//!   one sloppy server field would otherwise break the whole tool.
//!
//! # Exposure
//!
//! MCP tools obey the same one-entry-point-per-capability surface as the
//! built-ins (see `tools::MODEL_EXPOSED_TOOLS`): they are registered but **not**
//! shown to the model. They stay reachable in three ways:
//!
//! * `ToolRegistry::specs_all` lists them (audits, `tool_help`);
//! * `crate::tool_search::search` finds them by name — a hit on a withheld
//!   tool is flagged `hidden` and points at `tool_help`, and a description-only
//!   match is never promoted, so they cannot crowd the exposed surface;
//! * `tool_help` serves their real documentation by explicit name.
//!
//! `ToolRegistry::specs` filters exactly one set — the names
//! `register_builtins` marked as built-in — so withholding an MCP tool means
//! marking its name there too ([`ToolRegistry::mark_builtin`]). The prefix
//! `mcp__` makes a collision with a real built-in impossible, and
//! `ToolRegistry::execute` never re-routes them: `TOOL_ALIASES` has no `mcp__`
//! entry, so the alias step resolves to the name itself.
//!
//! # Execution
//!
//! Registration is metadata: the request still has to reach the server that
//! owns it. Install the transport callback with [`bind_mcp_executor`] (keyed by
//! the sanitised server component, so it may be given before or after
//! registration) and the registered tool forwards to it with the SERVER-SIDE
//! (un-namespaced) tool name. A call against a server with no bound executor
//! fails with a message that says so instead of looking like a broken tool.
//!
//! # Failure isolation
//!
//! `register_mcp_tools` is atomic per server: names are validated (namespace,
//! empty component, duplicate) before the first `register` call, so a bad name
//! leaves that server completely unregistered rather than half-registered, and
//! returns `Err` for the caller to log. Every other server is unaffected —
//! each call is independent and validates only its own batch plus the names
//! already in the registry.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};

/// The prefix every MCP tool name carries.
pub const MCP_PREFIX: &str = "mcp__";

/// The separator between the server and the tool component.
pub const MCP_SEPARATOR: &str = "__";

/// Longest registered name, in bytes. Provider wire contracts allow 64; the
/// per-component caps below add up to 63, so this is a ceiling that also
/// documents the budget.
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// Cap for the server component, chosen so a readable server name survives a
/// long tool name.
pub const MAX_SERVER_COMPONENT_LEN: usize = 16;

/// Cap for the tool component.
pub const MAX_TOOL_COMPONENT_LEN: usize = 40;

/// One `tools/list` entry, in the shape `close-mcp` produces.
///
/// Field names mirror `close_mcp::client::McpToolDef`; deserialisation accepts
/// the wire form too (`inputSchema`, or `input_schema` from a hand-written
/// fixture).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct McpToolMeta {
    /// The name the server knows the tool by, un-namespaced.
    pub name: String,
    /// Human-readable description; empty when the server sent none.
    #[serde(default)]
    pub description: String,
    /// JSON Schema for the arguments; `null` when the server sent none.
    #[serde(default, rename = "inputSchema", alias = "input_schema")]
    pub input_schema: Value,
}

impl McpToolMeta {
    /// Build one entry. `input_schema` is converted later, by
    /// [`register_mcp_tools`], so it may be the raw server value.
    pub fn new(name: impl Into<String>, description: impl Into<String>, input_schema: Value) -> Self {
        Self { name: name.into(), description: description.into(), input_schema }
    }
}

/// What one server's registration produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpRegistration {
    /// Registered names, in input order.
    pub names: Vec<String>,
    /// Paths of subschemas that had no `type` and were treated as `string`.
    pub degraded_schema_fields: Vec<String>,
}

/// Why a server's tools were not registered. Nothing is registered when this
/// is returned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpRegisterError {
    /// The server name has no ASCII letter or digit left after sanitising, so
    /// no stable namespace can be built for it.
    #[error("mcp server name {server:?} has no ASCII letter or digit left after sanitising")]
    EmptyServerName {
        /// The name as the caller supplied it.
        server: String,
    },
    /// One tool name has no ASCII letter or digit left after sanitising.
    #[error("mcp tool #{index} of server {server:?} has no ASCII letter or digit left after sanitising: {tool:?}")]
    EmptyToolName {
        /// The server whose batch was being registered.
        server: String,
        /// Position of the tool in that batch.
        index: usize,
        /// The tool name as the server supplied it.
        tool: String,
    },
    /// A name is already taken, either by an earlier tool of the same batch or
    /// by a tool already in the registry. Reported instead of overwriting.
    #[error("mcp tool name {name:?} for server {server:?} (tool {tool:?}) is already taken by {existing:?}")]
    DuplicateName {
        /// The colliding registered name.
        name: String,
        /// The server whose batch was being registered.
        server: String,
        /// The tool name that lost the collision.
        tool: String,
        /// The raw tool name that already owns `name`, or `"(the registry)"`.
        existing: String,
    },
}

/// A transport callback for one MCP server.
///
/// It receives the SERVER-SIDE tool name (the un-namespaced one; a server does
/// not know our `mcp__<server>__` prefix) and returns the flattened result
/// text, exactly like `close_mcp::McpClient::call_tool`.
pub type McpExecutor = Arc<dyn Fn(&str, ToolArgs) -> anyhow::Result<ToolOutput> + Send + Sync>;

fn executor_table() -> &'static RwLock<HashMap<String, McpExecutor>> {
    static TABLE: OnceLock<RwLock<HashMap<String, McpExecutor>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Bind (or replace) the executor for `server_name`.
///
/// The key is the sanitised server component, so `"My Server"` and
/// `"My_Server"` address the same server. Returns the executor that was
/// replaced, which lets a caller restore it or drop it with the connection.
pub fn bind_mcp_executor(server_name: &str, executor: McpExecutor) -> Option<McpExecutor> {
    executor_table().write().insert(sanitize_component(server_name), executor)
}

fn executor_for(server_component: &str) -> Option<McpExecutor> {
    executor_table().read().get(server_component).cloned()
}

/// The registered MCP tools, keyed by their registered name.
///
/// The value is the (server component, server-side tool name) pair, so a
/// caller can route a call without a registry: `mcp_invoke` uses this table to
/// turn a name into the server that owns it.
fn registered_table() -> &'static RwLock<HashMap<String, (String, String)>> {
    static TABLE: OnceLock<RwLock<HashMap<String, (String, String)>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Look up one registered MCP tool: its server component and its server-side
/// tool name.
pub fn registered_tool(name: &str) -> Option<(String, String)> {
    registered_table().read().get(name).cloned()
}

/// Every registered MCP tool name, sorted.
pub fn registered_names() -> Vec<String> {
    let mut names: Vec<String> = registered_table().read().keys().cloned().collect();
    names.sort();
    names
}

/// Call one registered MCP tool by its registered name.
///
/// The name may be the full registered name ("mcp__server__tool") or the
/// server-qualified form ("server__tool"). A bare tool name is accepted only
/// when it is UNAMBIGUOUS; otherwise the error lists the candidates, because
/// guessing a server would send the call to the wrong place.
pub fn call_tool(name: &str, args: ToolArgs) -> anyhow::Result<ToolOutput> {
    let raw = name.trim();
    if raw.is_empty() {
        return Err(anyhow::anyhow!(
            "mcp_invoke: no tool name given; call tool_search to find one"
        ));
    }
    let candidates = resolve_tool_name(raw);
    match candidates.len() {
        0 => {
            let known = registered_names();
            let hint = if known.is_empty() {
                "no MCP server is connected".to_string()
            } else {
                format!("known tools: {}", known.join(", "))
            };
            Err(anyhow::anyhow!(
                "mcp_invoke: unknown MCP tool '{raw}'; {hint}"
            ))
        }
        1 => {
            let full = &candidates[0];
            let (server, tool) = registered_tool(full).expect("resolved name is registered");
            let executor = executor_for(&server).ok_or_else(|| {
                anyhow::anyhow!(
                    "mcp_invoke: MCP server '{server}' is registered but not connected; reconnect it before calling '{full}'"
                )
            })?;
            executor(&tool, args)
        }
        _ => Err(anyhow::anyhow!(
            "mcp_invoke: '{raw}' is ambiguous; use one of: {}",
            candidates.join(", ")
        )),
    }
}

/// Resolve a user-supplied name to the registered names it can mean.
fn resolve_tool_name(raw: &str) -> Vec<String> {
    let names = registered_names();
    let stripped = raw
        .strip_prefix(MCP_PREFIX)
        .map(|rest| format!("{MCP_PREFIX}{rest}"))
        .unwrap_or_else(|| raw.to_string());
    if names.iter().any(|n| *n == stripped) {
        return vec![stripped];
    }
    // Server-qualified form: "server__tool".
    let qualified = if stripped.starts_with(MCP_PREFIX) {
        stripped.clone()
    } else {
        format!("{MCP_PREFIX}{stripped}")
    };
    if names.iter().any(|n| *n == qualified) {
        return vec![qualified];
    }
    // Bare tool name: only when it is unique.
    let matches: Vec<String> = names
        .iter()
        .filter(|n| {
            n.rsplit(MCP_SEPARATOR)
                .next()
                .map(|tool| tool == raw)
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    matches
}

/// The registered name for `tool` on `server`: `mcp__<server>__<tool>`.
///
/// Both components are sanitised and truncated per this module's namespace
/// rules. An empty component means it had no usable ASCII character;
/// [`register_mcp_tools`] rejects that case, this function only reports it.
pub fn mcp_tool_name(server: &str, tool: &str) -> String {
    let server = truncate_component(&sanitize_component(server), MAX_SERVER_COMPONENT_LEN);
    let tool = truncate_component(&sanitize_component(tool), MAX_TOOL_COMPONENT_LEN);
    format!("{MCP_PREFIX}{server}{MCP_SEPARATOR}{tool}")
}

/// Remove every tool one MCP server registered, returning how many went.
///
/// T-P2-70: there was no by-server uninstall, so a server that was disabled,
/// re-pointed or replaced kept its old tools in the registry forever — the only
/// remedy was to restart the process.
pub fn unregister_server(registry: &ToolRegistry, server_name: &str) -> usize {
    // P1-31: registered names use the 16-char server-component cap. Building the
    // removal prefix from the UNtruncated name matched nothing for any server
    // longer than 16 characters, so its tools stayed registered forever.
    let component = truncate_component(&sanitize_component(server_name), MAX_SERVER_COMPONENT_LEN);
    let prefix = format!("mcp__{}__", component);
    let names: Vec<String> = registry
        .specs_all()
        .into_iter()
        .map(|s| s.name)
        .filter(|n| n.starts_with(&prefix))
        .collect();
    let mut removed = 0usize;
    {
        let mut table = registered_table().write();
        for name in &names {
            if registry.unregister(name) {
                removed += 1;
                table.remove(name);
            }
        }
    }
    if removed > 0 {
        tracing::info!(server = server_name, removed, "mcp: unregistered a server's tools");
    }
    removed
}

/// Register every tool of ONE MCP server, atomically.
///
/// Names are produced by [`mcp_tool_name`] and validated before anything is
/// written, so a duplicate or an unusable name returns `Err` and leaves the
/// registry untouched for this server. An empty `tools` list is not an error:
/// a server that advertises nothing registers nothing.
///
/// The tools are withheld from the model's surface (see the module docs on
/// exposure) but stay in `specs_all` for `tool_search` and `tool_help`.
/// Callers that cache rendered docs should re-run
/// `crate::tool_docs::set_from_registry` afterwards, as with any dynamic tool.
pub fn register_mcp_tools(
    registry: &ToolRegistry,
    server_name: &str,
    tools: &[McpToolMeta],
) -> Result<McpRegistration, McpRegisterError> {
    let server = sanitize_component(server_name);
    if server.is_empty() {
        return Err(McpRegisterError::EmptyServerName { server: server_name.to_string() });
    }

    // Pass 1: names only, no writes. The whole batch is rejected on the first
    // unusable name, which is what keeps registration atomic per server.
    let mut planned: Vec<(String, &McpToolMeta, String)> = Vec::with_capacity(tools.len());
    let mut taken: HashMap<String, String> = HashMap::with_capacity(tools.len());
    for (index, meta) in tools.iter().enumerate() {
        let raw = meta.name.trim();
        if sanitize_component(raw).is_empty() {
            return Err(McpRegisterError::EmptyToolName {
                server: server.clone(),
                index,
                tool: raw.to_string(),
            });
        }
        let name = mcp_tool_name(&server, raw);
        if let Some(existing) = taken.insert(name.clone(), raw.to_string()) {
            return Err(McpRegisterError::DuplicateName {
                name,
                server: server.clone(),
                tool: raw.to_string(),
                existing,
            });
        }
        if registry.has(&name) {
            // T-P2-70: a second registration of the same name is still refused
            // (`close-core/tests/v221_mcp_tools.rs` pins that as the contract).
            // What the audit found MISSING was a way out: a server that
            // reconnects had no way to drop its previous tools, so this error
            // was permanent for the life of the process. See
            // `unregister_server` below — disconnect, unregister, register.
            return Err(McpRegisterError::DuplicateName {
                name,
                server: server.clone(),
                tool: raw.to_string(),
                existing: "(the registry)".to_string(),
            });
        }
        planned.push((name, meta, raw.to_string()));
    }

    // Pass 2: nothing can fail any more, so the registry never holds half a
    // server's tools.
    let mut registration = McpRegistration {
        names: Vec::with_capacity(planned.len()),
        degraded_schema_fields: Vec::new(),
    };
    for (name, meta, raw) in planned {
        let mut degraded: Vec<String> = Vec::new();
        let parameters = convert_input_schema(&meta.input_schema, &mut degraded);
        for field in &degraded {
            tracing::warn!(
                server = %server,
                tool = %name,
                field = %field,
                "mcp tool schema has no type for this field; treating it as string"
            );
        }
        let description = meta.description.trim();
        let description = if description.is_empty() {
            format!("MCP tool '{raw}' from server '{server_name}'; call tool_help on '{name}' for its schema.")
        } else {
            description.to_string()
        };
        registration.degraded_schema_fields.extend(degraded);
        registry.register(McpTool {
            spec: ToolSpec { name: name.clone(), description, parameters },
            server: server.clone(),
            tool: raw.clone(),
        });
        // Withhold it from the model's surface: `specs` hides exactly the names
        // marked here, and `mcp__` cannot collide with a real built-in.
        registry.mark_builtin(&name);
        registered_table()
            .write()
            .insert(name.clone(), (server.clone(), raw.clone()));
        registration.names.push(name);
    }
    tracing::debug!(
        server = %server,
        tools = registration.names.len(),
        degraded_fields = registration.degraded_schema_fields.len(),
        "registered mcp tools"
    );
    Ok(registration)
}

/// A registered MCP tool: its spec is local, its body is the bound executor.
struct McpTool {
    spec: ToolSpec,
    /// Sanitised server component — the executor-table key and the name used
    /// in error messages.
    server: String,
    /// The server-side tool name, sent back on `tools/call`.
    tool: String,
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let executor = executor_for(&self.server).ok_or_else(|| {
            anyhow::anyhow!(
                "mcp tool '{}' (server '{}') is registered for discovery but no executor is bound to that server; connect it and call close_core::tools::mcp_registry::bind_mcp_executor before calling the tool",
                self.spec.name,
                self.server
            )
        })?;
        executor(&self.tool, args)
    }
}

/// Replace every non-ASCII-alphanumeric character with `_`, collapse runs and
/// trim the edges. Case is preserved on purpose: two server tools may differ
/// only by case.
fn sanitize_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    // Starts `true` so leading separators are dropped rather than turned into
    // one leading `_`.
    let mut after_underscore = true;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            after_underscore = false;
        } else if !after_underscore {
            out.push('_');
            after_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Cut `s` to `max` characters (never bytes, so no char is split) and drop a
/// trailing separator left by the cut.
fn truncate_component(s: &str, max: usize) -> String {
    let taken: String = s.chars().take(max).collect();
    let trimmed = taken.trim_end_matches('_');
    if trimmed.is_empty() {
        taken
    } else {
        trimmed.to_string()
    }
}

/// Convert an MCP `inputSchema` into the parameter schema our providers take.
///
/// The root is always an object schema; every nested subschema keeps its own
/// keywords. Subschemas with no `type` are recorded in `degraded` (their JSON
/// path, dotted from the root) and treated as `string`, except where
/// `enum`/`const` imply a scalar type or a `$ref` declares it elsewhere.
fn convert_input_schema(raw: &Value, degraded: &mut Vec<String>) -> Value {
    let Value::Object(original) = raw else {
        // `null`, a string or an array is not a schema we can honour: a tool
        // that takes no arguments is the only safe reading.
        return json!({ "type": "object", "properties": {} });
    };
    let mut root = original.clone();
    root.remove("$schema");
    // A tool call is one JSON object; a server that said `array` (or nothing)
    // still gets called with an object.
    if !matches!(root.get("type"), Some(Value::String(t)) if t == "object") {
        root.insert("type".into(), Value::String("object".into()));
    }
    let properties = match root.get("properties") {
        Some(Value::Object(props)) => {
            let mut normalized = Map::with_capacity(props.len());
            for (key, schema) in props {
                let path = format!("properties.{key}");
                normalized.insert(key.clone(), normalize_subschema(schema, &path, degraded));
            }
            normalized
        }
        _ => Map::new(),
    };
    root.insert("properties".into(), Value::Object(properties));
    normalize_required(&mut root);
    Value::Object(root)
}

/// Normalise one property / array item / combinator branch in place.
fn normalize_subschema(schema: &Value, path: &str, degraded: &mut Vec<String>) -> Value {
    // `true` / `false` are legal JSON Schema subschemas and carry no field to
    // rewrite; keep them verbatim.
    let Value::Object(original) = schema else {
        return schema.clone();
    };
    let mut out = original.clone();
    out.remove("$schema");

    if let Some(Value::Object(props)) = out.get("properties").cloned() {
        let mut normalized = Map::with_capacity(props.len());
        for (key, subschema) in props {
            let child = format!("{path}.properties.{key}");
            normalized.insert(key.clone(), normalize_subschema(&subschema, &child, degraded));
        }
        out.insert("properties".into(), Value::Object(normalized));
    }

    if let Some(items) = out.get("items").cloned() {
        let normalized = match items {
            Value::Array(entries) => Value::Array(
                entries
                    .iter()
                    .enumerate()
                    .map(|(i, entry)| normalize_subschema(entry, &format!("{path}.items[{i}]"), degraded))
                    .collect(),
            ),
            single => normalize_subschema(&single, &format!("{path}.items"), degraded),
        };
        out.insert("items".into(), normalized);
    }

    for keyword in ["oneOf", "anyOf", "allOf", "prefixItems"] {
        if let Some(Value::Array(branches)) = out.get(keyword).cloned() {
            let normalized = branches
                .iter()
                .enumerate()
                .map(|(i, branch)| normalize_subschema(branch, &format!("{path}.{keyword}[{i}]"), degraded))
                .collect();
            out.insert(keyword.into(), Value::Array(normalized));
        }
    }

    if let Some(Value::Object(extra)) = out.get("additionalProperties").cloned() {
        let normalized = normalize_subschema(
            &Value::Object(extra),
            &format!("{path}.additionalProperties"),
            degraded,
        );
        out.insert("additionalProperties".into(), normalized);
    }

    normalize_required(&mut out);

    if !declares_type(&out) {
        if let Some(inferred) = inferred_scalar_type(&out) {
            out.insert("type".into(), Value::String(inferred.to_string()));
        } else if !references_elsewhere(&out) {
            out.insert("type".into(), Value::String("string".into()));
            degraded.push(path.to_string());
        }
    }
    Value::Object(out)
}

/// Whether the schema states its own `type` (a string, or a union array).
fn declares_type(map: &Map<String, Value>) -> bool {
    match map.get("type") {
        Some(Value::String(kind)) => !kind.trim().is_empty(),
        Some(Value::Array(kinds)) => !kinds.is_empty(),
        _ => false,
    }
}

/// A type declared by `$ref` lives in the referenced definition, so forcing
/// `string` here would contradict it.
fn references_elsewhere(map: &Map<String, Value>) -> bool {
    map.contains_key("$ref")
}

/// `const` / `enum` state their type by example. Only a single agreed scalar
/// type is used; a mixed enum falls back to the `string` downgrade instead of
/// picking a value type arbitrarily.
fn inferred_scalar_type(map: &Map<String, Value>) -> Option<&'static str> {
    if let Some(constant) = map.get("const") {
        return Some(json_type_name(constant));
    }
    let variants = map.get("enum")?.as_array()?;
    let mut kinds = variants.iter().map(json_type_name).filter(|kind| *kind != "null");
    let first = kinds.next()?;
    if kinds.all(|kind| kind == first) {
        Some(first)
    } else {
        None
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Keep only the `required` names that the same schema declares in
/// `properties`; providers reject a required key that does not exist, and one
/// sloppy entry would reject the whole tool.
fn normalize_required(map: &mut Map<String, Value>) {
    if !map.contains_key("required") {
        return;
    }
    let declared: Vec<String> = map
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| props.keys().cloned().collect())
        .unwrap_or_default();
    let kept: Vec<Value> = map
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.as_str().map(|name| declared.iter().any(|d| d == name)).unwrap_or(false)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    map.insert("required".into(), Value::Array(kept));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolRegistry;
    use serde_json::json;

    /// T-P2-70: the missing capability was a BY-SERVER uninstall. Without it a
    /// server that reconnected could never replace its tools (a second
    /// registration of the same name is still refused, by design and by
    /// close-core/tests/v221_mcp_tools.rs), so the only remedy was a restart.
    #[test]
    fn a_server_can_be_unregistered_and_then_registered_again() {
        let reg = ToolRegistry::new();
        let tools = vec![entry("alpha", empty_object_schema()), entry("beta", empty_object_schema())];
        let first = register_mcp_tools(&reg, "demo", &tools).expect("first registration");
        assert_eq!(first.names.len(), 2);
        // A second registration of the same name is still refused.
        assert!(
            register_mcp_tools(&reg, "demo", &tools).is_err(),
            "a duplicate name must stay an error"
        );
        // Names are namespaced, so another server offering the same tool name is
        // NOT a conflict — and removing one server must not touch the other.
        register_mcp_tools(&reg, "other", &[entry("alpha", empty_object_schema())])
            .expect("namespaced names do not collide");
        assert!(reg.has("mcp__other__alpha"));
        // By-server removal takes exactly this server's tools.
        let removed = unregister_server(&reg, "demo");
        assert_eq!(removed, 2);
        assert!(!reg.has("mcp__demo__alpha"));
        assert!(reg.has("mcp__other__alpha"), "the other server keeps its tools");
        assert_eq!(unregister_server(&reg, "demo"), 0, "a second removal is a no-op");
        // ...and NOW the server can come back, which is the whole point.
        register_mcp_tools(&reg, "demo", &tools).expect("re-register after unregister");
        assert!(reg.has("mcp__demo__alpha"));
    }

    fn entry(name: &str, schema: Value) -> McpToolMeta {
        McpToolMeta::new(name, format!("{name} does something"), schema)
    }

    fn empty_object_schema() -> Value {
        json!({ "type": "object", "properties": {} })
    }

    fn parameters(reg: &ToolRegistry, name: &str) -> Value {
        reg.spec(name).expect("tool is registered").parameters
    }

    fn exposed_names(reg: &ToolRegistry) -> Vec<String> {
        reg.specs().into_iter().map(|spec| spec.name).collect()
    }

    fn all_names(reg: &ToolRegistry) -> Vec<String> {
        reg.specs_all().into_iter().map(|spec| spec.name).collect()
    }

    /// Run a test against one disclosure policy, serialised with the other
    /// tests in this module that read the model surface: the policy is
    /// process-wide, so two tests that install different budgets at once
    /// would see each other's answer.
    fn with_policy<T>(
        policy: crate::tools::mcp_disclosure::McpDisclosurePolicy,
        f: impl FnOnce() -> T,
    ) -> T {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old = crate::tools::mcp_disclosure::policy();
        crate::tools::mcp_disclosure::set_policy(policy);
        let out = f();
        crate::tools::mcp_disclosure::set_policy(old);
        out
    }

    fn with_default_policy<T>(f: impl FnOnce() -> T) -> T {
        with_policy(
            crate::tools::mcp_disclosure::McpDisclosurePolicy::default(),
            f,
        )
    }

    fn over_budget_policy() -> crate::tools::mcp_disclosure::McpDisclosurePolicy {
        crate::tools::mcp_disclosure::McpDisclosurePolicy {
            mode: crate::tools::mcp_disclosure::DisclosureMode::Auto,
            budget_tokens: 1,
            ..crate::tools::mcp_disclosure::McpDisclosurePolicy::default()
        }
    }

    #[test]
    fn namespace_is_mcp_server_tool() {
        let reg = ToolRegistry::new();
        let report = register_mcp_tools(&reg, "demo", &[entry("echo", empty_object_schema())])
            .expect("registers");
        assert_eq!(report.names, vec!["mcp__demo__echo".to_string()]);
        assert_eq!(mcp_tool_name("demo", "echo"), "mcp__demo__echo");
        assert!(reg.has("mcp__demo__echo"));
    }

    #[test]
    fn illegal_characters_are_replaced_and_runs_collapsed() {
        let reg = ToolRegistry::new();
        register_mcp_tools(&reg, "My-Server.2 beta", &[entry("read.file/2", empty_object_schema())])
            .expect("registers");
        // Case is preserved, every separator becomes one '_', edges trimmed.
        assert!(reg.has("mcp__My_Server_2_beta__read_file_2"), "got {:?}", all_names(&reg));
        assert_eq!(mcp_tool_name("__x__", "  y  "), "mcp__x__y");
    }

    #[test]
    fn name_collision_within_one_server_is_rejected() {
        let reg = ToolRegistry::new();
        let err = register_mcp_tools(
            &reg,
            "srv",
            &[entry("a.b", empty_object_schema()), entry("a-b", empty_object_schema())],
        )
        .expect_err("a sanitised collision must not silently overwrite");
        match err {
            McpRegisterError::DuplicateName { name, existing, .. } => {
                assert_eq!(name, "mcp__srv__a_b");
                assert_eq!(existing, "a.b");
            }
            other => panic!("unexpected error: {other}"),
        }
        // Atomic per server: the first tool was not registered either.
        assert_eq!(reg.len(), 0, "a rejected batch must register nothing");
    }

    /// The duplicate contract is UNCHANGED (it is pinned by
    /// close-core/tests/v221_mcp_tools.rs): a second registration of a live name
    /// is refused. `unregister_server` is the way out, exercised above.
    #[test]
    fn re_registering_the_same_tool_is_still_refused() {
        let reg = ToolRegistry::new();
        register_mcp_tools(&reg, "srv", &[entry("echo", empty_object_schema())]).expect("first");
        let err = register_mcp_tools(&reg, "srv", &[entry("echo", empty_object_schema())])
            .expect_err("the second registration must be refused");
        assert!(matches!(err, McpRegisterError::DuplicateName { .. }), "got {err:?}");
        assert_eq!(reg.len(), 1, "the original tool stays, nothing is overwritten");
        // ...and the uninstall makes a legitimate replacement possible.
        assert_eq!(unregister_server(&reg, "srv"), 1);
        register_mcp_tools(&reg, "srv", &[entry("echo", empty_object_schema())])
            .expect("register after unregister");
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn nested_objects_arrays_and_enums_survive_conversion() {
        let reg = ToolRegistry::new();
        let schema = json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "what to look for" },
                "options": {
                    "type": "object",
                    "required": ["limit"],
                    "properties": {
                        "limit": { "type": "integer" },
                        "sort": { "type": "string", "enum": ["asc", "desc"] }
                    }
                },
                "tags": { "type": "array", "items": { "type": "string" } },
                "filters": {
                    "type": "array",
                    "items": { "type": "object", "properties": { "key": { "type": "string" } } }
                }
            },
            "required": ["query", "ghost"]
        });
        let report = register_mcp_tools(&reg, "deep", &[entry("search", schema)]).expect("registers");
        assert!(report.degraded_schema_fields.is_empty(), "a typed schema degrades nothing");
        let params = parameters(&reg, "mcp__deep__search");
        assert_eq!(params["type"], "object");
        assert_eq!(params["properties"]["options"]["type"], "object");
        assert_eq!(params["properties"]["options"]["required"][0], "limit");
        assert_eq!(params["properties"]["options"]["properties"]["sort"]["enum"][1], "desc");
        assert_eq!(params["properties"]["tags"]["items"]["type"], "string");
        assert_eq!(params["properties"]["filters"]["items"]["type"], "object");
        assert_eq!(params["properties"]["filters"]["items"]["properties"]["key"]["type"], "string");
        // A required name that is not declared is dropped, not forwarded.
        assert_eq!(params["required"], json!(["query"]));
    }

    #[test]
    fn a_property_without_type_becomes_string() {
        let reg = ToolRegistry::new();
        let schema = json!({
            "type": "object",
            "properties": { "note": { "description": "just prose" } }
        });
        let report = register_mcp_tools(&reg, "loose", &[entry("write", schema)]).expect("registers");
        let params = parameters(&reg, "mcp__loose__write");
        assert_eq!(params["properties"]["note"]["type"], "string");
        assert_eq!(params["properties"]["note"]["description"], "just prose");
        assert_eq!(report.degraded_schema_fields, vec!["properties.note".to_string()]);
    }

    #[test]
    fn nested_missing_types_are_downgraded_and_counted() {
        let reg = ToolRegistry::new();
        let schema = json!({
            "type": "object",
            "properties": {
                "outer": { "type": "object", "properties": { "inner": { "description": "x" } } },
                "list": { "type": "array", "items": { "description": "y" } }
            }
        });
        let report = register_mcp_tools(&reg, "nest", &[entry("go", schema)]).expect("registers");
        let params = parameters(&reg, "mcp__nest__go");
        assert_eq!(params["properties"]["outer"]["properties"]["inner"]["type"], "string");
        assert_eq!(params["properties"]["list"]["items"]["type"], "string");
        assert_eq!(report.degraded_schema_fields.len(), 2, "one entry per downgraded field");
        assert!(report.degraded_schema_fields.iter().any(|p| p.ends_with("properties.inner")));
        assert!(report.degraded_schema_fields.iter().any(|p| p.ends_with("items")));
    }

    #[test]
    fn enum_and_const_state_their_own_type_instead_of_string() {
        let reg = ToolRegistry::new();
        let schema = json!({
            "type": "object",
            "properties": {
                "retries": { "enum": [1, 2, 3] },
                "mode": { "enum": ["fast", "safe"] },
                "kind": { "const": true }
            }
        });
        let report = register_mcp_tools(&reg, "enum_srv", &[entry("run", schema)]).expect("registers");
        assert!(report.degraded_schema_fields.is_empty(), "enum/const were inferred");
        let params = parameters(&reg, "mcp__enum_srv__run");
        assert_eq!(params["properties"]["retries"]["type"], "number");
        assert_eq!(params["properties"]["mode"]["type"], "string");
        assert_eq!(params["properties"]["kind"]["type"], "boolean");
    }

    #[test]
    fn a_non_object_schema_degrades_to_an_empty_object_schema() {
        for schema in [json!(null), json!("nonsense"), json!([1, 2])] {
            let reg = ToolRegistry::new();
            register_mcp_tools(&reg, "odd", &[entry("noargs", schema)]).expect("registers");
            assert_eq!(parameters(&reg, "mcp__odd__noargs"), json!({ "type": "object", "properties": {} }));
        }
    }

    // v5.3.1: the exposure rule is a BUDGET, not a fixed hide. A pool that
    // fits the threshold is inlined into the model surface; one over the
    // budget is withheld but stays registered, executable and auditable.
    #[test]
    fn mcp_tools_are_inlined_while_the_pool_fits_and_withheld_over_budget() {
        let inlined = with_default_policy(|| {
            let reg = ToolRegistry::new();
            register_mcp_tools(&reg, "demo", &[entry("echo", empty_object_schema())])
                .expect("registers");
            assert!(reg.tool("mcp__demo__echo").is_some(), "still executable");
            assert!(
                all_names(&reg).iter().any(|name| name == "mcp__demo__echo"),
                "kept for audits/help"
            );
            exposed_names(&reg)
        });
        assert!(
            inlined.iter().any(|name| name == "mcp__demo__echo"),
            "a pool that fits the budget must be inlined: {inlined:?}"
        );

        let withheld = with_policy(over_budget_policy(), || {
            let reg = ToolRegistry::new();
            register_mcp_tools(&reg, "demo", &[entry("echo", empty_object_schema())])
                .expect("registers");
            assert!(reg.tool("mcp__demo__echo").is_some(), "still executable");
            assert!(
                all_names(&reg).iter().any(|name| name == "mcp__demo__echo"),
                "kept for audits/help"
            );
            exposed_names(&reg)
        });
        assert!(
            !withheld.iter().any(|name| name.starts_with("mcp__")),
            "an over-budget mcp tool must not be on the model's surface: {withheld:?}"
        );
    }

    #[test]
    fn the_exposed_surface_is_unchanged_when_mcp_tools_are_withheld() {
        let before = with_default_policy(|| {
            let reg = ToolRegistry::new();
            crate::tools::register_builtins(&reg);
            exposed_names(&reg)
        });
        // A small pool adds its tools to the surface without dropping or
        // renaming any built-in.
        let with_small_pool = with_default_policy(|| {
            let reg = ToolRegistry::new();
            crate::tools::register_builtins(&reg);
            register_mcp_tools(
                &reg,
                "surface",
                &[entry("echo", empty_object_schema()), entry("lookup", empty_object_schema())],
            )
            .expect("registers");
            exposed_names(&reg)
        });
        for name in &before {
            assert!(
                with_small_pool.contains(name),
                "the built-in surface must not lose {name}"
            );
        }
        assert_eq!(
            with_small_pool.len(),
            before.len() + 2,
            "a fitting pool inlines its two tools"
        );
        assert_eq!(
            with_small_pool.iter().filter(|n| n.starts_with("mcp__")).count(),
            2
        );
        // Over the budget the surface is exactly the built-in surface again.
        let over_budget = with_policy(over_budget_policy(), || {
            let reg = ToolRegistry::new();
            crate::tools::register_builtins(&reg);
            register_mcp_tools(
                &reg,
                "surface",
                &[entry("echo", empty_object_schema()), entry("lookup", empty_object_schema())],
            )
            .expect("registers");
            assert!(all_names(&reg).iter().filter(|n| n.starts_with("mcp__")).count() == 2);
            exposed_names(&reg)
        });
        assert_eq!(over_budget, before, "an over-budget pool must not grow the surface");
    }

    #[test]
    fn tool_search_finds_a_withheld_tool_by_name() {
        let reg = ToolRegistry::new();
        register_mcp_tools(&reg, "search", &[entry("lookup", empty_object_schema())]).expect("registers");
        let tools: Vec<crate::tool_search::ToolMeta> = reg
            .specs_all()
            .into_iter()
            .map(|spec| {
                let exposed = crate::tools::is_model_exposed(&spec.name) || !reg.is_builtin(&spec.name);
                crate::tool_search::ToolMeta {
                    name: spec.name,
                    description: spec.description,
                    tags: Vec::new(),
                    exposed,
                }
            })
            .collect();
        let hits = crate::tool_search::search("mcp__search__lookup", &tools, &[], 5);
        let hit = hits
            .iter()
            .find(|hit| hit.name == "mcp__search__lookup")
            .expect("a withheld tool is searchable by name");
        assert!(hit.hidden, "the hit must be flagged as withheld");
        assert!(hit.replacement.is_none(), "no alias table entry for mcp names");
        assert!(crate::tool_search::format_hits(&hits).contains("tool_help"));
        // A description-only match must not promote it onto the surface.
        let weak = crate::tool_search::search("does something", &tools, &[], 5);
        assert!(weak.iter().all(|hit| !hit.name.starts_with("mcp__")), "weak matches stay out");
    }

    #[test]
    fn tool_help_data_source_carries_the_withheld_tool() {
        with_policy(over_budget_policy(), || {
            let reg = ToolRegistry::new();
            register_mcp_tools(&reg, "docs", &[entry("lookup", empty_object_schema())])
                .expect("registers");
            let docs = crate::tool_docs::render(&reg);
            assert!(
                docs.hidden.iter().any(|spec| spec.name == "mcp__docs__lookup"),
                "tool_help resolves names against docs.hidden"
            );
            assert!(!docs.specs.iter().any(|spec| spec.name.starts_with("mcp__")));
            assert!(!docs.index.contains("mcp__docs__lookup"), "not advertised in the index");
        });
    }

    #[test]
    fn one_server_failing_does_not_disturb_another() {
        with_default_policy(|| {
            let reg = ToolRegistry::new();
            register_mcp_tools(
                &reg,
                "healthy",
                &[entry("echo", empty_object_schema()), entry("ping", empty_object_schema())],
            )
            .expect("server A registers");
            let err = register_mcp_tools(
                &reg,
                "broken",
                &[entry("a.b", empty_object_schema()), entry("a-b", empty_object_schema())],
            )
            .expect_err("server B is rejected");
            assert!(matches!(err, McpRegisterError::DuplicateName { .. }), "got {err:?}");
            // A is intact and runnable, B contributed nothing.
            assert!(reg.has("mcp__healthy__echo"));
            assert!(reg.has("mcp__healthy__ping"));
            assert_eq!(reg.len(), 2, "the failed server registered no tool");
            let exposed = exposed_names(&reg);
            assert_eq!(exposed.len(), 2, "the healthy pool fits and is inlined: {exposed:?}");
            assert!(exposed.iter().all(|n| n.starts_with("mcp__healthy__")), "{exposed:?}");
        });
    }

    #[test]
    fn an_empty_tool_list_registers_nothing() {
        let reg = ToolRegistry::new();
        let report = register_mcp_tools(&reg, "quiet", &[]).expect("an empty list is not an error");
        assert!(report.names.is_empty());
        assert!(report.degraded_schema_fields.is_empty());
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn unicode_names_are_sanitised_to_ascii() {
        let reg = ToolRegistry::new();
        register_mcp_tools(&reg, "weather", &[entry("\u{6c17}\u{8c61} weather \u{67e5}\u{8be2}", empty_object_schema())])
            .expect("registers");
        let name = all_names(&reg).into_iter().next().expect("one tool");
        assert_eq!(name, "mcp__weather__weather");
        assert!(
            name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "registered names must stay on the provider-safe alphabet: {name}"
        );
    }

    #[test]
    fn a_name_without_ascii_alphanumerics_is_reported() {
        let reg = ToolRegistry::new();
        let err = register_mcp_tools(&reg, "emoji", &[entry("\u{67e5}\u{8be2}\u{5929}\u{6c14}", empty_object_schema())])
            .expect_err("no ASCII character means no stable name");
        assert!(matches!(err, McpRegisterError::EmptyToolName { .. }), "got {err:?}");
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn an_empty_server_name_is_rejected() {
        let reg = ToolRegistry::new();
        let err = register_mcp_tools(&reg, "🚀", &[entry("echo", empty_object_schema())])
            .expect_err("a server with no stable namespace is refused");
        assert!(matches!(err, McpRegisterError::EmptyServerName { .. }), "got {err:?}");
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn overlong_names_are_truncated_below_the_cap() {
        let reg = ToolRegistry::new();
        let server = "s".repeat(80);
        let tool = "t".repeat(120);
        let name = mcp_tool_name(&server, &tool);
        assert!(name.len() <= MAX_TOOL_NAME_LEN, "{name} is {} bytes", name.len());
        assert!(name.starts_with("mcp__"));
        assert!(name.ends_with(&"t".repeat(MAX_TOOL_COMPONENT_LEN)));
        register_mcp_tools(&reg, &server, &[entry(&tool, empty_object_schema())]).expect("registers");
        assert!(reg.has(&name));
    }

    #[test]
    fn truncation_collisions_are_reported() {
        let reg = ToolRegistry::new();
        let first = format!("{}_one", "t".repeat(60));
        let second = format!("{}_two", "t".repeat(60));
        let err = register_mcp_tools(
            &reg,
            "long",
            &[entry(&first, empty_object_schema()), entry(&second, empty_object_schema())],
        )
        .expect_err("two names truncated to the same component must collide");
        assert!(matches!(err, McpRegisterError::DuplicateName { .. }), "got {err:?}");
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn a_bound_executor_runs_the_tool() {
        let reg = ToolRegistry::new();
        register_mcp_tools(
            &reg,
            "exec_demo",
            &[entry("echo", json!({ "type": "object", "properties": { "x": { "type": "string" } } }))],
        )
        .expect("registers");
        let replaced = bind_mcp_executor(
            "exec_demo",
            Arc::new(|tool: &str, args: ToolArgs| {
                let x = args.get("x").and_then(Value::as_str).unwrap_or("");
                Ok(format!("{tool} -> {x}"))
            }),
        );
        assert!(replaced.is_none(), "first binding replaces nothing");
        let result = reg
            .execute("mcp__exec_demo__echo", json!({ "x": "hi" }), "call-1")
            .expect("the registered tool exists");
        assert!(result.success, "{}", result.output);
        // The executor saw the server-side name, without our namespace.
        assert_eq!(result.output, "echo -> hi");
        assert_eq!(result.name, "mcp__exec_demo__echo");
    }

    #[test]
    fn an_unbound_server_reports_a_clear_error() {
        let reg = ToolRegistry::new();
        register_mcp_tools(&reg, "unbound_srv", &[entry("echo", empty_object_schema())])
            .expect("registers");
        let result = reg
            .execute("mcp__unbound_srv__echo", json!({}), "call-2")
            .expect("registered tools are not 'unknown tool' errors");
        assert!(!result.success);
        assert!(result.output.contains("no executor"), "{}", result.output);
        assert!(result.output.contains("bind_mcp_executor"), "{}", result.output);
        assert!(result.output.contains("unbound_srv"), "{}", result.output);
    }

    #[test]
    fn an_empty_description_gets_a_useful_fallback() {
        let reg = ToolRegistry::new();
        register_mcp_tools(&reg, "blank", &[McpToolMeta::new("echo", "  ", empty_object_schema())])
            .expect("registers");
        let spec = reg.spec("mcp__blank__echo").expect("registered");
        assert!(spec.description.contains("echo"), "{}", spec.description);
        assert!(spec.description.contains("blank"), "{}", spec.description);
    }
}
