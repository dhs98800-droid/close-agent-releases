//! `self_evolve` - write a new tool, compile it, load it, optionally persist it
//!
//! The model supplies the tool's contract (name/description/schema) and the
//! `body` (pure logic function). self_evolve wraps the body in the ABI
//! template, compiles with rustc → cdylib, loads via libloading, registers it
//! for this session, and if `persist=true`, saves to ~/.close-code/tools/.

use std::path::PathBuf;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};

thread_local! {
    /// The ACTIVE session tool registry, installed by the agent while a
    /// self_evolve call executes. Lets the freshly-created tool be registered
    /// into the CURRENT session (callable in later turns) — previously it was
    /// only available after a restart (load_persisted_tools at startup).
    static SESSION_REGISTRY: std::cell::RefCell<Option<std::sync::Arc<parking_lot::RwLock<ToolRegistry>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `f` with the active session registry installed on this thread so a
/// self_evolve call can register its new tool into the running session.
pub fn with_session_registry(
    registry: std::sync::Arc<parking_lot::RwLock<ToolRegistry>>,
    f: impl FnOnce() -> anyhow::Result<crate::tool::ToolResult>,
) -> anyhow::Result<crate::tool::ToolResult> {
    // P2-60: restore through a Drop guard, so a panic inside `f` cannot leave
    // this thread pointing at an old session's registry.
    struct Restore(Option<std::sync::Arc<parking_lot::RwLock<ToolRegistry>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = self.0.take();
            SESSION_REGISTRY.with(|slot| *slot.borrow_mut() = old);
        }
    }
    let old = SESSION_REGISTRY.with(|slot| slot.replace(Some(registry)));
    let _guard = Restore(old);
    f()
}

pub struct SelfEvolveTool;

impl Default for SelfEvolveTool {
    fn default() -> Self {
        Self
    }
}

impl Tool for SelfEvolveTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "self_evolve".into(),
            // v1.0.125 (P2-1): the JSON contract is now in the FIRST sentence.
            // `wire_summary` keeps only that sentence, so the old wording put the
            // single most dangerous detail ("input is JSON, not text lines")
            // beyond reach of the model that reads the tool index.
            description: "Write a brand-new tool; the framework calls it with a JSON string — NEVER treat input as raw text lines, parse it with parse_args(&input) and read fields with arg(&args, \"key\"). Provide name (snake_case), description, schema (JSON Schema of args), and body (a std-only Rust expression for `run_body(input: &str)`; the input is e.g. {\"path\":\"a.txt\",\"n\":3}). Inside the body: `let args = parse_args(&input)` gives Vec<(String,String)>; `arg(&args, \"key\")` reads a value. Example body: `let p = arg(&args, \"path\"); format!(\"path={}\", p)`. Set persist=true to save permanently to ~/.close-code/tools/ so it loads on next startup."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["name", "description", "schema", "body"],
                serde_json::json!({
                    "name": { "type": "string", "description": "Tool name, snake_case, unique" },
                    "description": { "type": "string", "description": "What the tool does" },
                    "schema": { "type": "object", "description": "JSON Schema for the tool's arguments" },
                    "body": { "type": "string", "description": "Rust body: fn run_body(input: &str) -> String — input is the JSON-serialized args; use parse_args(&input) + arg(&args, key)" },
                    "persist": { "type": "boolean", "description": "Save permanently (default false)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let description = args.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let schema = args.get("schema").cloned().unwrap_or(serde_json::json!({"type":"object","properties":{}}));
        let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
        let persist = args.get("persist").and_then(|v| v.as_bool()).unwrap_or(false);

        if name.is_empty() || body.is_empty() {
            return Err(anyhow::anyhow!(
                "self_evolve: requires 'name', 'description', 'schema', and 'body' arguments"
            ));
        }

        // P10 task 6: enforce strict naming contract. Reject invalid names and
        // describe the required format so the model can retry correctly.
        if !valid_tool_name(name) {
            return Err(anyhow::anyhow!(
                "self_evolve: invalid tool name '{name}'. Name must be lowercase snake_case \
                 (^[a-z][a-z0-9_]{{2,40}}$): 3-41 chars, start with a letter, digits/underscores only. \
                 Retry with a valid name."
            ));
        }
        let description = description.trim();
        if description.is_empty() {
            return Err(anyhow::anyhow!(
                "self_evolve: 'description' is required (one line describing what the tool does). \
                 Retry with a description."
            ));
        }
        if description.contains('\n') {
            return Err(anyhow::anyhow!(
                "self_evolve: 'description' must be a single line (no newlines). Retry."
            ));
        }

        // Normalize the body: the model may pass either a bare expression
        // (e.g. `format!(...)`) or a full `fn run_body(...) -> String { ... }`.
        // Extract just the function body in the latter case.
        let body = normalize_body(body);
        self_evolve(name, description, schema, &body, persist)
    }
}

/// If `s` looks like a full `fn run_body(...) -> String { ... }`, strip the
/// signature and braces, returning just the inner statements.
fn normalize_body(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with("fn run_body") {
        if let Some(open) = trimmed.find('{') {
            if let Some(close) = trimmed.rfind('}') {
                if close > open {
                    return trimmed[open + 1..close].trim().to_string();
                }
            }
        }
    }
    s.to_string()
}

/// P10 task 6: validate a tool name against `^[a-z][a-z0-9_]{2,40}$` without
/// pulling in the regex crate.
fn valid_tool_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 3 || bytes.len() > 41 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase()) {
        return false;
    }
    for &b in &bytes[1..] {
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return false;
        }
    }
    true
}

fn self_evolve(
    name: &str,
    description: &str,
    schema: serde_json::Value,
    body: &str,
    persist: bool,
) -> anyhow::Result<ToolOutput> {
    use crate::compiler::CompilerSupervisor;
    use crate::dynamic_tool::{abi_template, DynamicTool};
    use crate::skill::{skill_key, Skill, SkillStore};

    // 1. Wrap the model's logic body in the ABI template
    let source = abi_template(name, description, body);
    tracing::info!(tool = %name, "self_evolve: generated source");

    // 2. Compile to cdylib
    let key = skill_key(name, description, &schema.to_string());
    let tools_dir = tools_dir();
    let artifact = tools_dir.join(format!("{}.dll", name));
    let sup = CompilerSupervisor::default();

    let result = match sup.compile_to_cdylib(&source, &artifact) {
        Ok(r) => r,
        Err(e) => return Err(anyhow::anyhow!("self_evolve: compile spawn failed: {e}")),
    };
    if !result.success {
        let first_err = result.errors.first().map(|e| e.format_for_llm()).unwrap_or_default();
        // P1-36: a failed compilation is a failed call (Err), not an Ok text
        // with success=true.
        return Err(anyhow::anyhow!(
            "self_evolve: compilation FAILED.\n{first_err}\n\
             Fix the 'body' (must be a std-only Rust fn run_body(input:&str)->String) and retry."
        ));
    }

    // 3. Load into memory (session-scoped)
    let spec = crate::tool::ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters: schema.clone(),
    };
    let dynamic_tool = DynamicTool::load(&artifact, spec.clone())?;
    // P2-62: verify the compiled ABI exports WITHOUT invoking the model-written
    // body. The old "self-test" passed the JSON schema itself as the tool's
    // arguments and folded any execution error into an Ok(...) string, so it
    // proved nothing about the contract and could trigger side effects at
    // creation time.
    dynamic_tool.verify_exports().map_err(|e| {
        anyhow::anyhow!("self_evolve: the compiled library does not export the tool ABI: {e}")
    })?;
    drop(dynamic_tool);
    tracing::info!(tool = %name, "self_evolve: tool artefact loaded and ABI exports verified");

    // P-self-evolve fix: register into the ACTIVE session registry (installed
    // by the agent via with_session_registry) so the model can call the new
    // tool in LATER TURNS of this same session — not only next startup.
    let mut session_msg = String::new();
    if let Some(active) = SESSION_REGISTRY.with(|s| s.borrow().clone()) {
        match DynamicTool::load(&artifact, spec.clone()) {
            Ok(session_tool) => {
                active.write().register(session_tool);
                // T-P2-69: the render cache behind `tool_help` / the manual was
                // built from the registry at startup, so a tool defined in THIS
                // session was registered but invisible to `tool_help` — the one
                // place a model looks for it. Re-render from the registry that
                // actually holds it.
                {
                    let reg = active.read();
                    crate::tool_docs::set_from_registry(&reg);
                }
                session_msg = format!(
                    " Registered into the current session — you can call '{name}' directly in your next steps."
                );
                tracing::info!(tool = %name, "self_evolve: tool registered into active session registry");
            }
            Err(e) => {
                session_msg = format!(
                    " Note: could not register into the current session ({e}); it will be available on next startup."
                );
            }
        }
    }

    // 5. P2-62: creation-time verification stops at load + symbol resolution;
    // the model-written body is NOT executed here.
    let test_result = "self_test=loaded (ABI symbols verified; body not invoked)".to_string();

    // 6. Optionally persist
    let mut persist_msg = "persisted=false (session-only)".to_string();
    if persist {
        let store = SkillStore::new(tools_dir.clone())?;
        // P-31: a tool persisted under the SAME contract key has been reused
        // successfully — promote the existing "trial" entry to "active". A fresh
        // tool still starts in trial until it proves useful a second time.
        let existing = store.get(&key).ok().flatten();
        let mut status = "trial".to_string();
        let mut version = 1;
        if let Some(prev) = &existing {
            if prev.status == "active" {
                status = "active".to_string();
            }
            version = prev.version + 1;
            if prev.status == "trial" {
                status = "active".to_string();
            }
        }
        let skill = Skill {
            id: key,
            name: name.to_string(),
            description: description.to_string(),
            source,
            version,
            created_at: existing.as_ref().map(|s| s.created_at).unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
            }),
            artifact: Some(artifact.clone()),
            // P8.5: new self-evolved tools start in a trial period; promotion to
            // "active" happens on a second successful persistence (reuse).
            status,
        };
        store.put(skill)?;
        // v3.0.6 tool audit (T-P1-30): the `Skill` record has no room for the
        // parameter schema, and `load_persisted_tools` used to rebuild the spec
        // with `{"type":"object","properties":{}}` — so after a restart the tool
        // was registered with an EMPTY schema: the model could not pass it a
        // single argument and the tool was effectively unusable. The schema is
        // written next to the artifact as a sidecar and read back at load time.
        let sidecar = schema_sidecar_path(&artifact);
        std::fs::write(&sidecar, serde_json::to_vec_pretty(&schema).unwrap_or_default())
            .map_err(|e| anyhow::anyhow!("self_evolve: could not persist the schema sidecar {}: {e}", sidecar.display()))?;
        persist_msg = format!("persisted=true at {}", artifact.display());
    }

    Ok(format!(
        "self_evolve: tool '{name}' is now AVAILABLE and registered.\n{session_msg}\n{persist_msg}\n{test_result}"
    ))
}

/// Where a compiled tool's parameter schema lives (T-P1-30).
///
/// `<artifact>.schema.json`, next to the artifact: the `Skill` record carries
/// name/description/artifact but no schema, so the schema needs a file of its
/// own. Keeping it beside the artifact means the two can never drift apart
/// through a different directory.
fn schema_sidecar_path(artifact: &std::path::Path) -> std::path::PathBuf {
    let mut name = artifact
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "tool".to_string());
    name.push_str(".schema.json");
    artifact.with_file_name(name)
}

/// ~/.close-code/tools/ directory (create if missing). Overridable via
/// CLOSE_CODE_TOOLS_DIR for test isolation (task 4).
pub fn tools_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CLOSE_CODE_TOOLS_DIR") {
        if !dir.is_empty() {
            let d = PathBuf::from(dir);
            std::fs::create_dir_all(&d).ok();
            return d;
        }
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".into());
    let dir = PathBuf::from(home).join(".close-code").join("tools");
    std::fs::create_dir_all(&dir).ok();
    dir
}

/// Load persisted tools from ~/.close-code/tools/ into a registry.
/// Called once at startup.
pub fn load_persisted_tools(registry: &ToolRegistry) -> anyhow::Result<usize> {
    use crate::skill::SkillStore;
    use crate::dynamic_tool::DynamicTool;

    let dir = tools_dir();
    let store = SkillStore::new(dir.clone())?;
    let mut count = 0;
    for id in store.list() {
        if let Ok(Some(skill)) = store.get(&id) {
            if let Some(artifact) = skill.artifact {
                if artifact.exists() {
                    // T-P1-30: the persisted schema, not an empty object. A
                    // missing sidecar keeps the old shape but says so in the log,
                    // because a tool with no parameters is a tool the model
                    // cannot call.
                    let parameters = match std::fs::read(schema_sidecar_path(&artifact)) {
                        Ok(bytes) => match serde_json::from_slice(&bytes) {
                            Ok(v) => v,
                            Err(e) => {
                                tracing::warn!(tool = %skill.name, error = %e, "self_evolve: unreadable schema sidecar; registering with an empty schema");
                                serde_json::json!({"type":"object","properties":{}})
                            }
                        },
                        Err(_) => {
                            tracing::warn!(tool = %skill.name, "self_evolve: no schema sidecar; registering with an empty schema (arguments cannot be validated)");
                            serde_json::json!({"type":"object","properties":{}})
                        }
                    };
                    let spec = crate::tool::ToolSpec {
                        name: skill.name.clone(),
                        description: skill.description.clone(),
                        parameters,
                    };
                    if let Ok(tool) = DynamicTool::load(&artifact, spec) {
                        registry.register(tool);
                        count += 1;
                    }
                }
            }
        }
    }
    if count > 0 {
        tracing::info!(count, "Loaded persisted self-evolved tools");
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-P1-30: the persisted schema must survive a restart. Without the
    /// sidecar the tool came back with `{"properties":{}}` — a tool the model
    /// could not pass a single argument to.
    #[test]
    fn the_schema_sidecar_survives_beside_the_artifact() {
        let dir = std::env::temp_dir().join(format!("close_selfevolve_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let artifact = dir.join("my_tool.dll");
        std::fs::write(&artifact, b"not a real library").unwrap();
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        });
        let sidecar = schema_sidecar_path(&artifact);
        assert_eq!(sidecar.file_name().unwrap(), "my_tool.dll.schema.json");
        std::fs::write(&sidecar, serde_json::to_vec_pretty(&schema).unwrap()).unwrap();
        // What the loader does: read it back, not an empty object.
        let loaded: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
        assert_eq!(loaded, schema);
        assert!(loaded["properties"]["text"].is_object(), "the parameter must survive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spec_requires_fields() {
        let t = SelfEvolveTool;
        assert_eq!(t.spec().name, "self_evolve");
        for f in ["name", "description", "schema", "body"] {
            assert!(t.spec().parameters["required"].as_array().unwrap().contains(&serde_json::json!(f)));
        }
        // P-self-evolve fix: the description must teach the JSON-args contract
        // so models don't design text-line interfaces (the protocol bug).
        assert!(
            t.spec().description.contains("parse_args"),
            "description must document parse_args: {}",
            t.spec().description
        );
        assert!(
            t.spec().description.contains("JSON"),
            "description must document JSON args"
        );
        assert!(
            !t.spec().description.contains('\n'),
            "description must stay a single line"
        );
    }

    #[test]
    fn empty_args_error() {
        let t = SelfEvolveTool;
        assert!(t.run(serde_json::json!({})).is_err());
    }

    #[test]
    fn tools_dir_created() {
        let d = tools_dir();
        assert!(d.is_dir());
    }

    #[test]
    fn self_evolve_registers_into_active_session_and_runs_json_args() {
        // P-self-evolve fix: a self_evolve call must register the new tool into
        // the ACTIVE session registry (installed via with_session_registry) so
        // the model can call it in LATER TURNS of the same session, and the tool
        // must be able to read its JSON-serialized args via parse_args/arg.
        let iso = std::env::temp_dir().join(format!("close_selfevolve_test_{}", std::process::id()));
        std::env::set_var("CLOSE_CODE_TOOLS_DIR", &iso);
        let session = std::sync::Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
        let session2 = session.clone();
        let res = with_session_registry(session2, || {
            let t = SelfEvolveTool;
            let out = t.run(serde_json::json!({
                "name": "echo_val",
                "description": "Echo a value",
                "schema": {"type":"object","properties":{"v":{"type":"string"}}},
                "body": "let v = arg(&args, \"v\"); format!(\"v={}\", v)",
            }))?;
            Ok(crate::tool::ToolResult {
                call_id: "t".into(),
                name: "echo_val".into(),
                success: true,
                output: out,
                duration_ms: 0,
            })
        });
        assert!(res.is_ok(), "self_evolve failed: {:?}", res.err());
        assert!(
            session.read().has("echo_val"),
            "new tool must be registered into the ACTIVE session registry"
        );
        let out = session.read().execute("echo_val", serde_json::json!({"v": "42"}), "t2").unwrap();
        assert!(out.output.contains("v=42"), "registered tool must run with JSON args: {}", out.output);
    }

    #[test]
    fn tool_name_validation() {
        assert!(valid_tool_name("hello_world"));
        assert!(valid_tool_name("abc"));
        assert!(valid_tool_name("x_123_abc"));
        assert!(!valid_tool_name("Hello"));       // uppercase
        assert!(!valid_tool_name("1abc"));         // starts with digit
        assert!(!valid_tool_name("a"));            // too short
        assert!(!valid_tool_name("has space"));    // space
        assert!(!valid_tool_name("with-dash"));    // dash
    }

    #[test]
    fn invalid_name_rejected_with_format_hint() {
        let t = SelfEvolveTool;
        let err = t.run(serde_json::json!({
            "name": "BadName",
            "description": "desc",
            "schema": {"type":"object","properties":{}},
            "body": "return Ok(String::new());",
        }))
        .unwrap_err();
        assert!(err.to_string().contains("invalid tool name"), "err: {err}");
        assert!(err.to_string().contains("snake_case"), "err: {err}");
    }

    #[test]
    fn missing_description_rejected() {
        let t = SelfEvolveTool;
        let err = t.run(serde_json::json!({
            "name": "good_tool",
            "description": "",
            "schema": {"type":"object","properties":{}},
            "body": "return Ok(String::new());",
        }))
        .unwrap_err();
        assert!(err.to_string().contains("description"), "err: {err}");
    }

    #[test]
    fn a_compile_failure_is_a_failed_call() {
        let t = SelfEvolveTool;
        let err = t
            .run(serde_json::json!({
                "name": "broken_tool_xyz",
                "description": "must not compile",
                "schema": {"type":"object","properties":{}},
                "body": "this is not valid rust code {{{",
            }))
            .expect_err("a failed compile must be reported as a tool error");
        assert!(err.to_string().contains("compilation FAILED"), "err: {err}");
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-60: the session-registry thread-local must be restored on unwind.
    #[test]
    fn p2_60_session_registry_bridge_restores_after_panic() {
        let session = std::sync::Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = with_session_registry(session, || panic!("boom"));
        }));
        assert!(r.is_err());
        assert!(
            SESSION_REGISTRY.with(|s| s.borrow().is_none()),
            "session registry bridge leaked after panic"
        );
    }

    /// P2-62: creation must not execute the model-written body (it used to call
    /// the new tool with the JSON SCHEMA as its arguments!).
    #[test]
    fn p2_62_creation_does_not_invoke_the_new_body() {
        let _g = crate::test_support::lock_env();
        let dir = std::env::temp_dir().join(format!("close_p2c_evolve_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("ran.txt");
        let tools = dir.join("tools");
        let prev = std::env::var("CLOSE_CODE_TOOLS_DIR").ok();
        std::env::set_var("CLOSE_CODE_TOOLS_DIR", &tools);
        let body = format!(
            "let _ = std::fs::write({:?}, \"ran\"); \"ok\".to_string()",
            marker.to_string_lossy()
        );
        let res = SelfEvolveTool.run(serde_json::json!({
            "name": "p2_62_probe_tool",
            "description": "must not run at creation",
            "schema": {"type": "object", "properties": {"v": {"type": "string"}}},
            "body": body,
        }));
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_TOOLS_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_TOOLS_DIR"),
        }
        let out = res.expect("the tool compiles and loads").to_string();
        assert!(!marker.exists(), "self_evolve executed the new body during creation");
        assert!(out.contains("body not invoked"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
