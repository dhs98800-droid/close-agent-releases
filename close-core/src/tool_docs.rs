//! Auto-generated tool documentation — single source of truth.
//!
//! The audit found the two hand-maintained docs (`manual.md`'s tool table and
//! `TOOL_REFERENCE.md`) drifting from the real tool schemas. To eliminate that
//! class of bug, the tool table and the full tool reference are now RENDERED
//! from the live [`ToolRegistry`] (see [`render`]) instead of being typed by
//! hand. `register_builtins` caches the rendered docs process-wide
//! ([`set_from_registry`]); the system prompt and `read_file` both consume that
//! cache, so the docs can never disagree with the registered schemas again.

use std::sync::{OnceLock, RwLock};

use crate::tool::{ToolRegistry, ToolSpec};

/// The rendered documentation bundle.
#[derive(Clone, Debug)]
pub struct ToolDocs {
    /// Number of tools documented.
    pub count: usize,
    /// Markdown table (header + separator + one row per tool).
    pub table: String,
    /// Full `TOOL_REFERENCE.md` body.
    pub reference: String,
    /// v1.0.97: the live specs, kept so `tool_help` can answer for ONE tool at
    /// a time instead of shipping every manual page in the system prompt.
    ///
    /// v1.x tool-surface convergence: this is the **exposed** surface only
    /// (`ToolRegistry::specs`), i.e. what the model may actually call.
    pub specs: Vec<ToolSpec>,
    /// The hidden built-ins: registered and still runnable through
    /// `TOOL_ALIASES`, but withheld from the model's surface.
    ///
    /// These are NOT listed anywhere (index, search, table, reference). They are
    /// kept solely so `tool_help` can answer an **explicit name lookup** with
    /// the real documentation plus the replacement to use — a model that saw an
    /// old index learns the redirect instead of a dead end.
    pub hidden: Vec<ToolSpec>,
    /// v1.0.97: compact index (one line per tool) that replaces the wide table
    /// inside the system prompt.
    pub index: String,
}

static TOOL_DOCS: OnceLock<RwLock<Option<ToolDocs>>> = OnceLock::new();

fn slot() -> &'static RwLock<Option<ToolDocs>> {
    TOOL_DOCS.get_or_init(|| RwLock::new(None))
}

/// Render docs from a registry WITHOUT caching (used by tests).
pub fn render(registry: &ToolRegistry) -> ToolDocs {
    let mut specs = registry.specs();
    // v1.0.68: the secondary key (`s.name`) is REQUIRED, not cosmetic.
    // `ToolRegistry` stores tools in a `HashMap`, whose iteration order is
    // seeded per process. Extra tools all mapped to the same primary sort key
    // (`usize::MAX - 1`), so `sort_by_key` (a *stable* sort) preserved that
    // random order — the tool table changed shape on every restart. Since the
    // table sits at the very END of the system prompt, and the system prompt
    // precedes the whole conversation, a reshuffled table invalidates the
    // prompt-cache prefix from the table onwards and every turn is re-prefilled
    // at full price. Sorting extras by name makes the rendered table byte-
    // identical across processes, and new tools are appended at the tail so an
    // existing cached prefix is never broken.
    let order: Vec<String> = crate::tools::BUILTIN_TOOL_NAMES.iter().map(|s| s.to_string()).collect();
    specs.sort_by_key(|s| {
        (
            order
                .iter()
                .position(|n| n == &s.name)
                .unwrap_or(usize::MAX - 1),
            s.name.clone(),
        )
    });
    specs.dedup_by(|a, b| a.name == b.name);

    let table = render_table(&specs);
    let reference = render_reference(&specs);
    let index = render_index(&specs);
    // Everything registered but withheld from the model: hidden built-ins, plus
    // any name the exposure filter removed. Sorted so the cache stays stable.
    let mut hidden: Vec<ToolSpec> = registry
        .specs_all()
        .into_iter()
        .filter(|s| !specs.iter().any(|e| e.name == s.name))
        // v4.3.0: tools withheld for the current run surface (GUI-only
        // visualization tools in a CLI run) are not "retired" or callable by
        // name as far as the model is concerned — keep them out of every
        // model-visible list, including the hidden corpus.
        .filter(|s| !crate::tool_surface::hidden_now(&s.name))
        .collect();
    hidden.sort_by(|a, b| a.name.cmp(&b.name));
    hidden.dedup_by(|a, b| a.name == b.name);
    ToolDocs { count: specs.len(), table, reference, specs, hidden, index }
}

/// Render and cache the docs process-wide. **Overwrites** any previous render,
/// so callers can re-run it after registering dynamic tools (self-evolved, MCP).
pub fn set_from_registry(registry: &ToolRegistry) {
    let docs = render(registry);
    if let Ok(mut guard) = slot().write() {
        *guard = Some(docs);
    }
}

/// The cached docs, if a registry has been registered.
pub fn current() -> Option<ToolDocs> {
    slot().read().ok().and_then(|g| g.clone())
}

/// Markdown tool table, or a small accurate fallback when no registry has been
/// registered yet (e.g. a unit test that calls `build_system_prompt` directly).
pub fn tool_table_or_default() -> String {
    current().map(|d| d.table).unwrap_or_else(fallback_table)
}

/// v1.0.97: the compact one-line-per-tool index used inside the system prompt.
pub fn tool_index_or_default() -> String {
    current().map(|d| d.index).unwrap_or_else(fallback_index)
}

/// Hard cap on the index that `tool_help` prints (characters, not bytes).
///
/// The index is what a model reads when it does not yet know a tool's name, so
/// it must stay cheap. v4.0.1: a row is NEVER degraded to a bare tool name —
/// the model must always learn what a tool does. Past this budget the tail
/// rows are omitted whole and the note says how many, so a listed row always
/// carries its complete first sentence.
pub const HELP_INDEX_MAX_CHARS: usize = 6500;

/// The index `tool_help` prints: exposed tools only, stable order, capped.
///
/// Distinct from [`tool_index_or_default`] on purpose: the system-prompt index
/// is parsed by prompt-budget tests and must keep its exact shape, while the
/// tool's own answer is a model-facing listing whose size must be bounded.
pub fn help_index() -> String {
    current()
        .map(|d| render_help_index(&d.specs))
        .unwrap_or_else(fallback_exposed_index)
}

/// v1.0.97: full documentation for the named tools (used by `tool_help`).
/// Unknown names are reported back rather than silently ignored, so the model
/// learns it guessed a name instead of getting an empty answer. A HIDDEN tool
/// name is not "unknown": its documentation is served together with the
/// exposed replacement, so a model that saw an old index gets a redirect.
pub fn help_for(names: &[String]) -> String {
    match current() {
        Some(d) => render_help(&d.specs, &d.hidden, names),
        // Degrade to names-only rather than an error: the model still learns
        // which tools exist, and this only happens before startup completes.
        None => format!(
            "Detailed documentation is not available yet (registry still starting).\n{}",
            fallback_exposed_index()
        ),
    }
}

/// v1.0.97: keyword search over tool names and descriptions.
///
/// Searches the EXPOSED surface only; an exact hidden tool name is answered
/// with that tool's documentation plus its redirect (see [`help_for`]).
pub fn search(query: &str) -> String {
    match current() {
        Some(d) => render_search(&d.specs, &d.hidden, query),
        None => fallback_exposed_index(),
    }
}

/// Full tool reference, or a minimal stub when no registry has been registered.
pub fn tool_reference_or_default() -> String {
    current()
        .map(|d| d.reference)
        .unwrap_or_else(|| "# TOOL REFERENCE\n\n(registry not initialized)\n".to_string())
}

/// True when `text` still contains an unrendered `{{...}}` template token
/// (e.g. a `{{TOOL_TABLE}}` that was not substituted). Used as a render guard so
/// a broken template can never leak literal placeholders to the model.
pub fn has_unrendered_placeholder(text: &str) -> bool {
    let mut s = text;
    while let Some(i) = s.find("{{") {
        let after = &s[i + 2..];
        match after.find("}}") {
            Some(j) => {
                let inner = &after[..j];
                if !inner.is_empty()
                    && inner.len() <= 64
                    && !inner.contains('\n')
                    && !inner.contains('{')
                {
                    return true;
                }
                s = &after[j + 2..];
            }
            None => break,
        }
    }
    false
}

/// Replace any residual `{{...}}` tokens with a visible marker so dirty template
/// text is never handed to the model. Returns the sanitized string.
pub fn strip_unrendered_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("{{") {
        let after = &rest[i + 2..];
        match after.find("}}") {
            Some(j) if !after[..j].contains('{') => {
                out.push_str(&rest[..i]);
                out.push_str("[unrendered-template]");
                rest = &after[j + 2..];
            }
            _ => {
                out.push_str(&rest[..i + 2]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The first complete English sentence of a description (or the whole text
/// when it carries no sentence terminator). Never cuts mid-sentence, never
/// slices a multi-byte character: this is the unit every model-facing purpose
/// line is built from.
pub fn first_sentence(desc: &str) -> String {
    let flat = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<(usize, char)> = flat.char_indices().collect();
    let mut depth: i32 = 0;
    let mut cut: Option<usize> = None;

    for idx in 0..chars.len() {
        let (byte, c) = chars[idx];
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                continue;
            }
            ')' | ']' | '}' => {
                depth = (depth - 1).max(0);
                continue;
            }
            '!' | '?' if depth == 0 => {
                match chars.get(idx + 1) {
                    None => cut = Some(byte + c.len_utf8()),
                    Some(&(_, ' ')) => cut = Some(byte + c.len_utf8()),
                    _ => continue,
                }
                break;
            }
            '.' | '\u{3002}' => {}
            _ => continue,
        }
        // A dot inside brackets belongs to the parenthetical, not the sentence
        // ("(e.g. '**/*.rs')", "(.txt, .md, .csv)"). Treating it as the end
        // produced one-line purposes like "Find files by glob pattern (e." —
        // which is why tool selection got worse, not better, in 1.0.97.
        if depth > 0 {
            continue;
        }
        if c == '.' {
            if abbrev_dot(&flat, byte) {
                continue;
            }
            match chars.get(idx + 1) {
                // End of the text, or a dot followed by whitespace: the
                // sentence ends here. v4.0.1: a lowercase start ("…close-lsp).
                // action=symbol …") is still a new sentence — the old
                // uppercase-only rule glued such sentences together into one
                // 130-char "first sentence".
                None | Some(&(_, ' ')) => {}
                // "3.5", "127.0.0.1", "e.g" — no space, not a terminator.
                Some(_) => continue,
            }
        }
        // `byte` is the BYTE index, so advance by the character's own UTF-8
        // length; `+ 1` would land inside a multi-byte terminator.
        cut = Some(byte + c.len_utf8());
        break;
    }

    let sentence = match cut {
        Some(c) => flat[..c].trim(),
        None => "",
    };
    if sentence.is_empty() {
        flat
    } else {
        sentence.to_string()
    }
}

/// True when the '.' at byte `dot` belongs to an abbreviation or an initial,
/// not to the end of a sentence.
fn abbrev_dot(flat: &str, dot: usize) -> bool {
    let token = flat[..dot]
        .rsplit(|c: char| c.is_whitespace() || c == '(' || c == '"' || c == '\'' || c == '/')
        .next()
        .unwrap_or("");
    let lower = token.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "e.g" | "i.e" | "eg" | "ie" | "etc" | "vs" | "cf" | "approx" | "no" | "fig" | "al" | "resp" | "src" | "dir"
    ) {
        return true;
    }
    // A single capital letter is an initial ("J. Smith"), unless it is the
    // whole text (then the dot really is the end).
    token.chars().count() == 1 && token.chars().all(|c| c.is_alphabetic()) && lower != lower.to_uppercase()
}

/// Split an object schema into (required, optional) property name lists.
fn params_of(spec: &ToolSpec) -> (Vec<String>, Vec<String>) {
    let p = &spec.parameters;
    let required: Vec<String> = p
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let mut optional: Vec<String> = p
        .get("properties")
        .and_then(|v| v.as_object())
        .map(|o| {
            o.keys()
                .filter(|k| !required.contains(k))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    optional.sort();
    (required, optional)
}

/// A short "use for" label for the tool table: the complete first sentence of
/// the description. Built-in and host-surface descriptions keep that sentence
/// short by contract (see `tests/model_surface_english.rs`), so a table row is
/// never cut mid-sentence and never degrades to a bare name.
fn label(desc: &str) -> String {
    first_sentence(desc).replace('|', "\\|")
}

fn render_table(specs: &[ToolSpec]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "**{} built-in tools** (generated from the live registry; this table is always accurate).\n\n",
        specs.len()
    ));
    out.push_str("| Tool | Use for | Params (required -> optional) |\n");
    out.push_str("|---|---|---|\n");
    for s in specs {
        let (req, opt) = params_of(s);
        let req_s = if req.is_empty() {
            "none".to_string()
        } else {
            req.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ")
        };
        let opt_s = if opt.is_empty() {
            "none".to_string()
        } else {
            opt.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ")
        };
        out.push_str(&format!(
            "| `{}` | {} | {} -> {} |\n",
            s.name,
            label(&s.description),
            req_s,
            opt_s
        ));
    }
    out
}

fn render_reference(specs: &[ToolSpec]) -> String {
    let mut out = String::new();
    out.push_str("# TOOL REFERENCE - Close Agent Built-in Tools\n\n");
    out.push_str(&format!(
        "Generated from the live tool registry ({count} tools). \
         Read it any time with `read_file(\"TOOL_REFERENCE.md\")` (or `read_file(\"/manual\")`).\n\n",
        count = specs.len()
    ));
    out.push_str("## Tool Calling Rules\n\n");
    out.push_str("1. **Be surgical**: pass only the fields a tool actually needs; omit defaults.\n");
    out.push_str("2. **Batch when possible**: multiple independent tool calls in one turn run in parallel.\n");
    out.push_str("3. **Token economy**: every byte in arguments counts.\n");
    out.push_str("4. **Error handling**: tool errors come back to you automatically; fix from the message, don't guess.\n\n");
    out.push_str("## Tools\n\n");
    for s in specs {
        let (req, opt) = params_of(s);
        out.push_str(&format!("### `{}`\n\n", s.name));
        out.push_str(s.description.trim());
        out.push_str("\n\n");
        out.push_str(&format!(
            "- **Required**: {}\n",
            if req.is_empty() { "none".to_string() } else { req.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ") }
        ));
        out.push_str(&format!(
            "- **Optional**: {}\n\n",
            if opt.is_empty() { "none".to_string() } else { opt.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ") }
        ));
        out.push_str("```json\n");
        out.push_str(&serde_json::to_string_pretty(&s.parameters).unwrap_or_else(|_| "{}".to_string()));
        out.push_str("\n```\n\n");
    }
    out.push_str("*End of TOOL_REFERENCE.md*\n");
    out
}

/// v1.0.97: shrink a JSON Schema before it rides on the wire.
///
/// Property *descriptions* are prose; property *names*, types, `enum`,
/// `required` and `default` are what actually decides whether a call is valid,
/// and they are preserved verbatim. Truncating only the prose keeps calling
/// exact while removing the part of the schema that is re-sent every turn and
/// rarely read — `tool_help` still prints the untruncated original.
pub fn compact_schema(schema: &serde_json::Value) -> serde_json::Value {
    // v1.0.104 (token trim): two budgets instead of one.
    //
    // The old single 110-char budget applied at EVERY depth, so the nested
    // `spawn_agent.tasks[].timeout_secs` prose rode along on every request — and
    // because 110 chars lands mid-sentence, what the model actually received was
    // a half sentence ending in "..." ("0 or omitted = no limit (the parent
    // agent's loop..."). It paid tokens for text that carried no information.
    // Top-level parameter docs keep a real budget; anything nested is capped at
    // a short clause, which is all a nested arg description can usefully be.
    const MAX_DESC_TOP: usize = 96;
    const MAX_DESC_NESTED: usize = 56;
    fn walk(v: &serde_json::Value, depth: usize) -> serde_json::Value {
        match v {
            serde_json::Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, val) in map {
                    if k == "description" {
                        if let Some(text) = val.as_str() {
                            // P2-37: a TOP-LEVEL parameter's schema is visited at
                            // depth 2 (root 0 -> "properties" map 1 -> parameter
                            // schema 2 -> its "description" read at depth 2). The
                            // old `depth <= 1` test was therefore never true for
                            // a parameter description: every top-level parameter
                            // was cut to the 56-char NESTED budget instead of 96.
                            // Depth 0/1 are the root and its properties map; 2 is
                            // a parameter itself; anything deeper is nested
                            // (a parameter's properties/items are visited at >=3).
                            let budget = if depth <= 2 { MAX_DESC_TOP } else { MAX_DESC_NESTED };
                            out.insert(k.clone(), serde_json::Value::String(cap_desc(text, budget)));
                            continue;
                        }
                    }
                    // `minimum: 0` is the implicit floor of every integer arg we
                    // declare: it costs ~22 chars per occurrence and never
                    // changes what the model sends. An empty `enum` says nothing
                    // either.
                    if k == "minimum" && val.as_u64() == Some(0) {
                        continue;
                    }
                    if k == "enum" && val.as_array().map(|a| a.is_empty()).unwrap_or(false) {
                        continue;
                    }
                    out.insert(k.clone(), walk(val, depth + 1));
                }
                serde_json::Value::Object(out)
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(|i| walk(i, depth)).collect())
            }
            other => other.clone(),
        }
    }
    walk(schema, 0)
}

/// Truncate at a word boundary, never mid-UTF-8 and never mid-word.
fn cap_desc(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut out: String = t.chars().take(max).collect();
    if let Some(i) = out.rfind(' ') {
        if i > max / 2 {
            out.truncate(i);
        }
    }
    while out.ends_with([' ', ',', ';', '.']) {
        out.pop();
    }
    out.push_str("...");
    out
}

/// v1.0.97: the description that rides on the wire with every request.
///
/// The full descriptions are long (self_evolve alone is ~700 chars) and are
/// re-sent with every turn. The first sentence carries the "what is this for"
/// part; the rest is parameter lore that `tool_help` serves on demand.
///
/// v4.0.1: the first sentence is returned WHOLE — never cut at a character
/// budget. A truncation that leaves a fragment (or only the tool name) tells
/// the model nothing about what the tool does. Built-in and host-surface
/// descriptions keep their first sentence within the index budget by contract,
/// and a foreign (MCP/plugin) description still gets its own complete first
/// sentence here.
pub fn is_four_element_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "grep_files"
            | "list_dir"
            | "apply_patch"
            | "write_file"
            | "run_shell"
            | "ask_user"
            | "tool_help"
            | "todo_write"
            | "present"
            | "consult_advisor"
    )
}

pub const WIRE_SUMMARY_MAX_CHARS: usize = 400;

pub fn wire_summary(name: &str, description: &str) -> String {
    if is_four_element_tool(name) {
        let full = description.trim();
        if !full.is_empty() {
            return full.to_string();
        }
    }
    let first = first_sentence(description);
    if first.trim().is_empty() {
        format!("`{name}`. Call tool_help for details.")
    } else {
        first
    }
}

/// v1.0.97: one line per tool — name, required params, first sentence.
///
/// This is what the system prompt carries now. Before, the whole manual
/// (tool table + prose, ~11k tokens with the schemas) was shipped on every
/// request; most of it was never read. The index keeps discoverability (the
/// model still sees which tools exist) while the detail moved behind
/// `tool_help`.
pub const INDEX_HEADER: &str = "Tools on the wire carry schemas. Each row below is a tool's name and purpose; call `tool_help` with `tools` or `query` to load a tool's schema onto the wire for this session. A loaded schema stays available for this session.\n\n";

fn render_index(specs: &[ToolSpec]) -> String {
    let mut out = String::from(INDEX_HEADER);
    for s in specs {
        // v4.0.1: the row carries the COMPLETE first sentence — never a
        // character-truncated fragment. Built-in and host descriptions keep it
        // short by contract so the index stays a one-line-per-tool map.
        let purpose = first_sentence(&s.description);
        out.push_str(&format!("- `{}`: {}\n", s.name, purpose));
    }
    out
}

/// v1.x: the redirect printed when a model asks for a hidden tool BY NAME.
///
/// The tool still runs (through `TOOL_ALIASES`), so answering "no such tool"
/// would be a lie that costs a round trip. Naming the exposed replacement turns
/// the miss into the right call immediately.
fn hidden_hint(name: &str) -> String {
    match crate::tools::TOOL_ALIASES
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(name))
    {
        Some((_, target)) => format!(
            "> This tool is no longer available; use `{target}` instead."
        ),
        None => {
            "> This tool is no longer available (hidden from the model tool surface); call `tool_help` with no arguments for the current list."
                .to_string()
        }
    }
}

/// One `## name` section: heading, optional redirect, description, params, schema.
fn render_spec_section(out: &mut String, s: &ToolSpec, hint: Option<String>) {
    let (req, opt) = params_of(s);
    out.push_str(&format!("## `{}`\n\n", s.name));
    if let Some(h) = hint {
        out.push_str(&format!("{h}\n\n"));
    }
    out.push_str(&format!("{}\n\n", s.description.trim()));
    out.push_str(&format!(
        "- Required: {}\n",
        if req.is_empty() {
            "none".to_string()
        } else {
            req.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ")
        }
    ));
    out.push_str(&format!(
        "- Optional: {}\n\n",
        if opt.is_empty() {
            "none".to_string()
        } else {
            opt.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ")
        }
    ));
    out.push_str("Schema:\n```json\n");
    out.push_str(&serde_json::to_string_pretty(&s.parameters).unwrap_or_else(|_| "{}".to_string()));
    out.push_str("\n```\n\n");
}

/// v1.0.97: detail body for `tool_help`. One section per requested tool.
///
/// `specs` is the exposed surface; `hidden` is consulted only AFTER an exposed
/// lookup fails, so a hidden name is never offered as a choice — it is
/// documented, then redirected.
fn render_help(specs: &[ToolSpec], hidden: &[ToolSpec], names: &[String]) -> String {
    let mut out = String::new();
    let mut missing: Vec<&str> = Vec::new();
    for raw in names {
        let want = raw.trim().trim_matches('`');
        if want.is_empty() {
            continue;
        }
        if let Some(s) = specs.iter().find(|s| s.name.eq_ignore_ascii_case(want)) {
            render_spec_section(&mut out, s, None);
            continue;
        }
        if let Some(s) = hidden.iter().find(|s| s.name.eq_ignore_ascii_case(want)) {
            render_spec_section(&mut out, s, Some(hidden_hint(&s.name)));
            continue;
        }
        missing.push(want);
    }
    if !missing.is_empty() {
        out.push_str(&format!(
            "No such tool: {}. Available: {}\n",
            missing.join(", "),
            specs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
        ));
    }
    if out.is_empty() {
        out.push_str("Nothing requested. Pass `tools: [\"name\", ...]` or a `query`.\n");
    }
    out
}


/// v1.0.97: substring search over name and description.
///
/// The search space is the EXPOSED surface, so a hidden tool can never be
/// surfaced as a candidate. An exact hidden name is still answered — with its
/// documentation and its redirect — instead of a silent miss.
fn render_search(specs: &[ToolSpec], hidden: &[ToolSpec], query: &str) -> String {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return render_help_index(specs);
    }
    if let Some(s) = hidden.iter().find(|s| s.name.to_ascii_lowercase() == q) {
        let mut out = String::new();
        render_spec_section(&mut out, s, Some(hidden_hint(&s.name)));
        return out;
    }
    let mut hits: Vec<&ToolSpec> = specs
        .iter()
        .filter(|s| {
            s.name.to_ascii_lowercase().contains(&q)
                || s.description.to_ascii_lowercase().contains(&q)
        })
        .collect();
    if hits.is_empty() {
        return format!(
            "No tool matches {q:?}. Call `tool_help` with no arguments for the full index.\n"
        );
    }
    hits.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = format!("Tools matching {q:?}:\n");
    for s in hits {
        out.push_str(&format!("- `{}`: {}\n", s.name, label(&s.description)));
    }
    out
}

/// v1.x: the model-facing index — exposed tools only, deterministic order,
/// bounded length.
///
/// ORDER: canonical `MODEL_EXPOSED_TOOLS` order (grouped by capability), then
/// any extra registered tool alphabetically. Both keys are stable, so two calls
/// return byte-identical text (the old HashMap-backed order was not).
///
/// LENGTH: at most `limit` characters. v4.0.1: a row is NEVER listed as a bare
/// tool name — every row that appears carries a complete first-sentence
/// description, so the model always knows what the tool is for. When the rows
/// do not fit, the tail is omitted whole and the closing note reports how many
/// tools were omitted and how to get them. Truncation is always announced.
fn render_help_index(specs: &[ToolSpec]) -> String {
    render_help_index_with_limit(specs, HELP_INDEX_MAX_CHARS)
}

fn render_help_index_with_limit(specs: &[ToolSpec], limit: usize) -> String {
    let rank = |name: &str| {
        crate::tools::MODEL_EXPOSED_TOOLS
            .iter()
            .position(|n| *n == name)
            .unwrap_or(usize::MAX)
    };
    let mut entries: Vec<&ToolSpec> = specs.iter().collect();
    entries.sort_by(|a, b| {
        (rank(&a.name), a.name.as_str()).cmp(&(rank(&b.name), b.name.as_str()))
    });

    let header = format!(
        "Tool index: {} tools available to you. Call `tool_help` with one NAME for its exact schema.\n",
        entries.len()
    );
    let note = |omitted: usize| {
        format!(
            "\n(Index truncated at {limit} chars: {omitted} tool(s) omitted; call `tool_help` with a NAME or `query` for details.)\n"
        )
    };
    // Reserve the longest possible note up front, so appending it can never
    // push the answer past the cap.
    let reserve = note(entries.len()).chars().count();
    let budget = limit.saturating_sub(reserve);

    let mut out = header;
    let mut used = out.chars().count();
    let mut omitted = 0usize;
    for s in &entries {
        let purpose = first_sentence(&s.description);
        // A description-less foreign tool has no sentence to show; it is
        // omitted rather than listed as a bare name.
        if purpose.trim().is_empty() {
            omitted += 1;
            continue;
        }
        let row = format!("- `{}`: {}\n", s.name, purpose);
        let row_chars = row.chars().count();
        if used + row_chars <= budget {
            used += row_chars;
            out.push_str(&row);
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push_str(&note(omitted));
    }
    out
}

/// Compact index used before a registry exists (unit tests).
///
/// NOTE: this is the SYSTEM-PROMPT fallback and its bytes are pinned by the
/// assembled-prompt snapshot (`tests/v110_prompt_pack.rs`). It keeps the
/// built-in list, EXCEPT capability-gated tools (v4.0.2 `read_media`) that
/// are only injected on the wire when the model declares video/audio input.
/// `tool_help` never serves it — its own no-registry answer uses
/// [`fallback_exposed_index`], which cannot advertise a hidden tool.
fn fallback_index() -> String {
    let mut out = String::from(INDEX_HEADER);
    for name in crate::tools::BUILTIN_TOOL_NAMES {
        if matches!(name, "read_media") || crate::tool_surface::hidden_now(name) {
            continue;
        }
        out.push_str(&format!("- `{name}`\n"));
    }
    out
}

/// `tool_help`'s pre-registry answer: the EXPOSED names only.
///
/// A model must never be handed a name it is not allowed to call, not even in
/// the degraded "registry still starting" window.
fn fallback_exposed_index() -> String {
    let mut out = String::from("(tool registry not initialised)\n");
    for name in crate::tools::MODEL_EXPOSED_TOOLS {
        if crate::tool_surface::hidden_now(name) {
            continue;
        }
        out.push_str(&format!("- `{name}`\n"));
    }
    out
}

/// Small, accurate fallback used before any registry has been registered.
fn fallback_table() -> String {
    let mut specs = Vec::new();
    for name in crate::tools::BUILTIN_TOOL_NAMES {
        specs.push(ToolSpec {
            name: name.to_string(),
            description: String::new(),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
        });
    }
    render_table(&specs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> ToolRegistry {
        let reg = ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        reg
    }

    /// A throw-away tool used to exercise the "extra tools" ordering.
    struct StubTool {
        name: String,
    }

    impl crate::tool::Tool for StubTool {
        fn spec(&self) -> crate::tool::ToolSpec {
            crate::tool::ToolSpec {
                name: self.name.clone(),
                description: "A stub tool used by the ordering test.".to_string(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
            }
        }
        fn run(&self, _args: serde_json::Value) -> anyhow::Result<crate::tool::ToolOutput> {
            Ok(String::new())
        }
    }

    /// v1.0.68 B2 regression: the tool table is rendered at the very END of
    /// the system prompt, and the system prompt precedes the whole
    /// conversation. If the table's order changes between two process
    /// starts, the prompt-cache prefix from the table onwards is invalidated
    /// and every turn is re-prefilled at full price.
    ///
    /// `ToolRegistry` stores tools in a `HashMap`, so extra tools used to
    /// come out in a per-process random order. They must now be sorted by
    /// name, and the result must be identical on every render.
    #[test]
    fn extra_tools_are_rendered_in_a_deterministic_order() {
        let reg = registry();
        for name in ["gamma_helper", "alpha_helper", "beta_helper"] {
            reg.register(StubTool { name: name.to_string() });
        }

        let first = render(&reg).table;
        let second = render(&reg).table;
        assert_eq!(first, second, "render must be stable across calls");

        let pos = |n: &str| {
            first
                .find(&format!("`{n}`"))
                .unwrap_or_else(|| panic!("{n} missing from the table"))
        };
        assert!(
            pos("alpha_helper") < pos("beta_helper") && pos("beta_helper") < pos("gamma_helper"),
            "extra tools must be sorted alphabetically"
        );
        // Built-ins keep their canonical order and still come first.
        // v1.x: the table lists the EXPOSED built-ins, so the canonical-order
        // anchor must come from that list (BUILTIN_TOOL_NAMES[0] is now hidden).
        let first_builtin = pos(crate::tools::MODEL_EXPOSED_TOOLS[0]);
        assert!(
            first_builtin < pos("alpha_helper"),
            "built-ins must precede extra tools"
        );
    }

    #[test]
    fn renders_every_exposed_tool() {
        let reg = registry();
        let docs = render(&reg);
        // Persisted self-evolved tools may add extras; every EXPOSED tool must
        // appear. v1.x: the docs render the model's surface, so the hidden
        // built-ins (edit_file, python_exec, git_diff, ...) are intentionally
        // absent — documenting what the model cannot call would be a lie.
        assert!(docs.count >= crate::tools::MODEL_EXPOSED_TOOLS.len());
        for name in crate::tools::MODEL_EXPOSED_TOOLS {
            assert!(docs.table.contains(&format!("`{name}`")), "table missing {name}");
            assert!(docs.reference.contains(&format!("### `{name}`")), "reference missing {name}");
        }
    }

    /// Regression guard for the audit's parameter-drift bugs: documented
    /// required/optional keys must come from the real schema.
    #[test]
    fn documented_params_match_schema() {
        let reg = registry();
        let docs = render(&reg);
        // self_evolve MUST require `schema` (BUG-04).
        //
        // v1.x tool-surface convergence: `self_evolve` is no longer exposed, so
        // it no longer has a documented section — asserting one would demand a
        // hidden tool stay documented. The BUG-04 guard moves to the schema
        // itself (`reg.spec` is the unfiltered view), and the doc assertion
        // flips to the property that now holds: a hidden tool is not documented.
        assert!(!docs.reference.contains("### `self_evolve`"));
        let se = reg.spec("self_evolve").unwrap();
        assert!(params_of(&se).0.contains(&"schema".to_string()));
        // read_file uses start_line/end_line/binary, NOT offset/limit/encoding (BUG-03).
        let rf = reg.spec("read_file").unwrap();
        let (req, opt) = params_of(&rf);
        assert_eq!(req, vec!["path".to_string()]);
        assert!(opt.contains(&"start_line".to_string()));
        assert!(!opt.contains(&"offset".to_string()));
        // list_dir takes optional `dir` only, no `max_depth` (BUG-02; v5.2.0 dir optional).
        let ld = reg.spec("list_dir").unwrap();
        let (ld_req, ld_opt) = params_of(&ld);
        assert_eq!(ld_req, Vec::<String>::new());
        assert!(ld_opt.contains(&"dir".to_string()));
        assert!(!ld_opt.contains(&"max_depth".to_string()));
        // directory_tree uses `path` + `max_files` (BUG-07).
        let dt = reg.spec("directory_tree").unwrap();
        let dt_keys = params_of(&dt);
        assert!(dt_keys.0.contains(&"path".to_string()));
        assert!(dt_keys.1.contains(&"max_files".to_string()));
        // cargo_exec command enum is run|test|build (no `check`) (BUG-07).
        let ce = reg.spec("cargo_exec").unwrap();
        let ce_enum = ce.parameters["properties"]["command"]["enum"].as_array().unwrap();
        assert!(!ce_enum.iter().any(|v| v == "check"));
        // find_symbol requires `symbol`, not `query` (BUG-06).
        let fs = reg.spec("find_symbol").unwrap();
        assert!(params_of(&fs).0.contains(&"symbol".to_string()));
    }

    /// v1.x: the doc bundle must be able to answer for a hidden tool (it is
    /// only served on an explicit name lookup, never listed), while the listed
    /// surface stays exposed-only.
    #[test]
    fn hidden_specs_are_kept_but_not_listed() {
        let reg = registry();
        let docs = render(&reg);
        let listed: Vec<&str> = docs.specs.iter().map(|s| s.name.as_str()).collect();
        assert!(!listed.contains(&"edit_file"), "edit_file must not be listed");
        assert!(
            docs.hidden.iter().any(|s| s.name == "edit_file"),
            "edit_file must stay answerable by name"
        );
        // Nothing may appear in both views, or the index and the lookup disagree.
        for h in &docs.hidden {
            assert!(!listed.contains(&h.name.as_str()), "{} is both exposed and hidden", h.name);
        }
        // The hidden view is only for lookups: no index / table / reference row.
        assert!(!docs.index.contains("- `edit_file`"));
        assert!(!docs.table.contains("`edit_file`"));
        assert!(!docs.reference.contains("### `edit_file`"));
    }

    /// A retired tool with no alias entry still answers by name, and points the
    /// model back at the index instead of printing nothing.
    #[test]
    fn hidden_tool_without_alias_points_at_the_index() {
        let specs = vec![ToolSpec {
            name: "read_file".to_string(),
            description: "Read a local file. Supports ranges.".to_string(),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
        }];
        let hidden = vec![ToolSpec {
            name: "legacy_orphan".to_string(),
            description: "A retired tool with no replacement.".to_string(),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
        }];
        let out = render_help(&specs, &hidden, &["legacy_orphan".to_string()]);
        assert!(out.contains("## `legacy_orphan`"), "{out}");
        assert!(out.contains("no longer available"), "{out}");
        assert!(out.contains("tool_help"), "{out}");
        assert!(!out.contains("No such tool"), "{out}");
    }

    /// The cap must BITE and ANNOUNCE itself — and v4.0.1 it may never
    /// degrade a row to a bare tool name: every row that appears carries the
    /// complete first-sentence purpose, the tail is omitted whole, and the
    /// note says how many were omitted.
    #[test]
    fn help_index_truncates_loudly_without_name_only_rows() {
        let specs: Vec<ToolSpec> = (0..30)
            .map(|i| ToolSpec {
                name: format!("tool_{i:02}"),
                description: "A deliberately long purpose sentence that exists only to blow the budget of the model-facing tool index. It keeps going."
                    .to_string(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            })
            .collect();
        // A small limit forces the tail to be omitted, which is the only
        // truncation this renderer may do.
        let limit = 1200usize;
        let out = render_help_index_with_limit(&specs, limit);
        let n = out.chars().count();
        assert!(n <= limit, "index is {n} chars, over {limit}");
        assert!(out.contains("Index truncated"), "truncation must be announced: {out}");
        assert!(out.contains("omitted"), "the note must say how many rows were omitted: {out}");
        let rows: Vec<&str> = out.lines().filter(|l| l.starts_with("- `")).collect();
        assert!(!rows.is_empty(), "at least one row must fit: {out}");
        assert!(rows.len() < specs.len(), "the limit must really bite: {} rows", rows.len());
        for row in &rows {
            let (_, purpose) = row.split_once("`: ").unwrap_or_else(|| panic!("name-only row is forbidden: {row}"));
            assert!(!purpose.trim().is_empty(), "empty purpose: {row}");
            assert!(
                purpose.ends_with('.'),
                "a listed row must carry a complete sentence, got: {row}"
            );
            assert!(!purpose.ends_with("..."), "a listed row must not be cut mid-sentence: {row}");
        }
        // No tool name may appear without its purpose.
        for s in &specs {
            let bare = format!("- `{}`", s.name);
            if out.contains(&bare) {
                assert!(
                    out.contains(&format!("{bare}: ")),
                    "{} was listed by name only",
                    s.name
                );
            }
        }
        // With the real budget every built-in exposed tool fits with a purpose.
        let reg = registry();
        let full = render_help_index(&reg.specs());
        assert!(full.chars().count() <= HELP_INDEX_MAX_CHARS);
        for s in reg.specs() {
            assert!(
                full.contains(&format!("- `{}`: ", s.name)),
                "{} has no purpose row in the real index: {full}",
                s.name
            );
        }
    }

    /// A non-ASCII tool name must resolve exactly (registered plugins and
    /// self-evolved tools are allowed to use CJK names).
    #[test]
    fn unicode_tool_name_resolves_in_help() {
        let reg = registry();
        reg.register(StubTool { name: "\u{641c}\u{7d22}_\u{5de5}\u{5177}".to_string() });
        let docs = render(&reg);
        let out = render_help(&docs.specs, &docs.hidden, &["\u{641c}\u{7d22}_\u{5de5}\u{5177}".to_string()]);
        assert!(out.contains("## `\u{641c}\u{7d22}_\u{5de5}\u{5177}`"), "{out}");
        assert!(out.contains("A stub tool used by the ordering test."), "{out}");
        assert!(!out.contains("No such tool"), "{out}");
    }

    /// Regression: `first_sentence` sliced at `byte_index + 1`, which lands
    /// inside a multi-byte terminator. A CJK full stop is 3 bytes, so any
    /// description ending its first sentence with a CJK full stop panicked the runtime
    /// worker during `build_tools`, and every chat then failed with
    /// "runtime worker unavailable".
    #[test]
    fn first_sentence_handles_multibyte_terminator() {
        // the CJK full stop spans bytes 32..35 here, exactly the crash in the field.
        let desc = "bilibili \u{89c6}\u{9891}\u{4fe1}\u{606f}\u{4e0e}\u{5b57}\u{5e55}\u{6293}\u{53d6}\u{5de5}\u{5177}\u{3002}\u{652f}\u{6301}\u{591a}\u{5206}P\u{3001}\u{5f39}\u{5e55}\u{4e0e}\u{5408}\u{96c6}\u{89e3}\u{6790}\u{3002}";
        let got = first_sentence(desc);
        assert_eq!(got, "bilibili \u{89c6}\u{9891}\u{4fe1}\u{606f}\u{4e0e}\u{5b57}\u{5e55}\u{6293}\u{53d6}\u{5de5}\u{5177}\u{3002}");
        // Must not panic and must stay valid UTF-8.
        assert!(std::str::from_utf8(got.as_bytes()).is_ok());

        // ASCII path keeps working.
        assert_eq!(first_sentence("Fetch a URL. Then parse it."), "Fetch a URL.");

        // No terminator at all -> whole description.
        assert_eq!(first_sentence("no terminator here"), "no terminator here");
    }

    // ===== v1.0.99 — one-line purposes must stay readable ================

    #[test]
    fn first_sentence_does_not_split_inside_abbreviations() {
        let d = "Find files by glob pattern (e.g. '**/*.rs'). Returns matching paths.";
        assert_eq!(first_sentence(d), "Find files by glob pattern (e.g. '**/*.rs').");
    }

    #[test]
    fn first_sentence_does_not_split_inside_brackets() {
        let d = "Write text content to ANY file type (.txt, .md, .csv, .json). Creates it if missing.";
        assert_eq!(
            first_sentence(d),
            "Write text content to ANY file type (.txt, .md, .csv, .json)."
        );
    }

    #[test]
    fn first_sentence_still_splits_plain_prose() {
        assert_eq!(first_sentence("Read a local file. Supports ranges."), "Read a local file.");
    }

    #[test]
    fn first_sentence_keeps_decimals_and_ips_intact() {
        let d = "Connect to 127.0.0.1 on port 8080. Retries twice.";
        assert_eq!(first_sentence(d), "Connect to 127.0.0.1 on port 8080.");
    }

    // ===== v1.0.125 (P2-1): wire summaries must be self-sufficient =========

    /// Every built-in tool's `wire_summary` — the text the model actually sees
    /// for it on the wire — must stand on its own.
    ///
    /// The 1.0.124 shape kept "first sentence + 200 chars", which let four
    /// tools be cut mid-parenthesis ("… (…") and left `self_evolve`'s JSON
    /// contract (in its THIRD sentence) unreachable: the model saw "Write a
    /// brand-new tool and make it available." and never learned that the input
    /// is JSON, not raw text lines. `show_image` had already been fixed this
    /// way; this test generalises that fix so it cannot regress tool by tool.
    #[test]
    fn every_builtin_wire_summary_is_self_sufficient() {
        const ACTION_WORDS: &[&str] = &[
            "read", "write", "edit", "delete", "find", "search", "list", "show", "run",
            "execute", "fetch", "apply", "analyze", "create", "generate", "spawn", "ask",
            "tag", "evaluate", "render", "attach", "drive", "locate", "discard", "perform",
            "maintain", "start", "stop", "send", "query", "save", "restore", "diff",
            "summar", "compute", "return", "declare",
        ];
        let reg = crate::tool::ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        let specs = reg.specs();
        assert!(
            !specs.is_empty(),
            "the registry must expose the built-in tools"
        );

        let mut checked = 0usize;
        for spec in &specs {
            let summary = wire_summary(&spec.name, &spec.description);
            let n = summary.chars().count();
            assert!(!summary.trim().is_empty(), "{}: empty summary", spec.name);
            assert!(
                n <= WIRE_SUMMARY_MAX_CHARS,
                "{}: summary is {n} chars (cap 400): {summary}",
                spec.name
            );
            assert!(
                !summary.trim_end().ends_with("..."),
                "{}: summary is cut mid-sentence: {summary}",
                spec.name
            );
            let ends_ok = summary
                .trim_end()
                .chars()
                .next_back()
                .map(|c| matches!(c, '.' | '\u{3002}' | '!' | '?' | ')' | '`'))
                .unwrap_or(false);
            assert!(
                ends_ok,
                "{}: summary does not end like a sentence: {summary}",
                spec.name
            );
            let lower = summary.to_lowercase();
            assert!(
                ACTION_WORDS.iter().any(|w| lower.contains(w)),
                "{}: summary names no action ({ACTION_WORDS:?}): {summary}",
                spec.name
            );
            checked += 1;
        }
        // v1.x: `specs()` is the model's surface, so the sweep covers exactly
        // the exposed tools (it used to cover every built-in).
        assert_eq!(
            checked,
            crate::tools::MODEL_EXPOSED_TOOLS.len(),
            "the sweep must cover every exposed tool"
        );
    }

    /// The one contract that 1.0.124 made unreachable: `self_evolve`'s body
    /// receives JSON, and the model must be told so on the wire.
    #[test]
    fn self_evolve_wire_summary_carries_the_json_contract() {
        let reg = crate::tool::ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        // v1.x: `self_evolve` is a hidden built-in, so it is absent from
        // `specs()`; its wire summary is still generated (and still must carry
        // the JSON contract) because a re-routed call renders by tool name.
        let spec = reg
            .spec("self_evolve")
            .expect("self_evolve is registered");
        let summary = wire_summary(&spec.name, &spec.description);
        assert!(
            summary.to_uppercase().contains("JSON"),
            "the wire summary must mention JSON: {summary}"
        );
        assert!(
            summary.to_lowercase().contains("never treat input as raw text lines"),
            "the 'not text lines' warning must survive on the wire: {summary}"
        );
    }

    #[test]
    fn every_builtin_purpose_ends_like_a_sentence() {
        // The 1.0.97 regression produced entries like "glob pattern (e." that
        // the model could not recognise. Catch any repetition of that shape.
        let reg = crate::tool::ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        let d = render(&reg);
        for line in d.index.lines().filter(|l| l.starts_with("- `")) {
            let purpose = line.split_once("`: ").map(|(_, p)| p.trim()).unwrap_or("");
            assert!(!purpose.is_empty(), "empty purpose in: {line}");
            assert!(
                !purpose.ends_with("(e.") && !purpose.ends_with("(."),
                "purpose was cut mid-bracket: {line}"
            );
            assert!(purpose.chars().count() > 10, "purpose too short to identify the tool: {line}");
        }
    }


}


#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-37: a top-level parameter's description is read at walk depth 2; the
    /// old depth <= 1 test meant it was never true and every top-level
    /// parameter was cut to the 56-char NESTED budget instead of 96.
    #[test]
    fn p2_37_top_level_parameter_descriptions_keep_the_top_budget() {
        let desc = "a".repeat(80);
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": desc },
                "nested": {
                    "type": "object",
                    "properties": {
                        "inner": { "type": "string", "description": desc }
                    }
                }
            }
        });
        let out = compact_schema(&schema);
        assert_eq!(
            out["properties"]["path"]["description"],
            serde_json::json!(desc),
            "an 80-char top-level parameter description fits the 96-char TOP budget and must be kept"
        );
        let inner = out["properties"]["nested"]["properties"]["inner"]["description"]
            .as_str()
            .expect("nested description");
        assert!(
            inner.len() <= 59 && inner.ends_with("..."),
            "a nested description is still capped at the 56-char NESTED budget: {inner:?}"
        );
    }
}
