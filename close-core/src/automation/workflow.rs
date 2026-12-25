//! v3.1.2 — durable workflow definitions and their execution engine.
//!
//! A workflow is a named, validated DAG of steps with optional phases:
//!
//! * \`agent\` — a fresh agent call (via the pluggable [\`WorkflowHost\`] runner);
//! * \`tool\`  — one registered tool call;
//! * \`shell\` — one command in the run's working directory;
//! * \`script\` — a bounded JavaScript step (boa engine, pure data in/out; no
//!   filesystem, network or process bindings);
//! * \`map\`   — fan-out one agent prompt over \`items\` with bounded concurrency.
//!
//! Runs are recorded durably (\`automation/workflows/runs.json\`), stream step
//! lifecycles into the plan ledger under \`workflow:<run_id>\`, support
//! cooperative cancellation, enforce an agent cap, and recover orphaned
//! \`running\` records after a process restart.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{load_json, new_id, now_ms, save_json, subdir, with_file_lock};

pub const WORKFLOW_STORE_VERSION: u32 = 1;
pub const MAX_RUN_RECORDS: usize = 200;
pub const DEFAULT_MAX_AGENTS: u32 = 64;
pub const DEFAULT_MAX_CONCURRENCY: usize = 4;
pub const SHELL_TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowError {
    pub code: String,
    pub message: String,
}

impl WorkflowError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
}

impl std::fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.message, self.code)
    }
}
impl std::error::Error for WorkflowError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowPhase {
    pub title: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowStep {
    pub id: String,
    /// \`agent\` | \`tool\` | \`shell\` | \`map\` | \`script\`
    pub kind: String,
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub command: String,
    /// Inline JavaScript body for a \`script\` step. It sees \`args\` and \`steps\`
    /// as JSON data globals; its completion value becomes the step output.
    #[serde(default)]
    pub script: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub max_concurrency: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowDefinition {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub when_to_use: String,
    #[serde(default)]
    pub phases: Vec<WorkflowPhase>,
    pub steps: Vec<WorkflowStep>,
    #[serde(default)]
    pub max_agents: Option<u32>,
    #[serde(default)]
    pub builtin: bool,
}

impl WorkflowDefinition {
    /// Structural validation: name, steps, kinds, dependency references, DAG.
    pub fn validate(&self) -> Result<(), WorkflowError> {
        let name = self.name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
            return Err(WorkflowError::new(
                "WORKFLOW_INVALID",
                "workflow name must be non-empty lower-kebab-case",
            ));
        }
        if self.steps.is_empty() {
            return Err(WorkflowError::new("WORKFLOW_INVALID", "a workflow needs at least one step"));
        }
        let mut ids = HashSet::new();
        for step in &self.steps {
            let id = step.id.trim();
            if id.is_empty() {
                return Err(WorkflowError::new("WORKFLOW_INVALID", "every step needs a non-empty id"));
            }
            if !ids.insert(id.to_string()) {
                return Err(WorkflowError::new(
                    "WORKFLOW_INVALID",
                    format!("duplicate step id {id:?}"),
                ));
            }
            match step.kind.as_str() {
                "agent" | "map" => {
                    if step.prompt.trim().is_empty() {
                        return Err(WorkflowError::new(
                            "WORKFLOW_INVALID",
                            format!("step {id:?} of kind {} needs a prompt", step.kind),
                        ));
                    }
                    if step.kind == "map" && step.items.is_empty() {
                        return Err(WorkflowError::new(
                            "WORKFLOW_INVALID",
                            format!("map step {id:?} needs at least one item"),
                        ));
                    }
                }
                "tool" => {
                    if step.tool.trim().is_empty() {
                        return Err(WorkflowError::new(
                            "WORKFLOW_INVALID",
                            format!("tool step {id:?} needs a tool name"),
                        ));
                    }
                }
                "shell" => {
                    if step.command.trim().is_empty() {
                        return Err(WorkflowError::new(
                            "WORKFLOW_INVALID",
                            format!("shell step {id:?} needs a command"),
                        ));
                    }
                }
                "script" => {
                    if step.script.trim().is_empty() {
                        return Err(WorkflowError::new(
                            "WORKFLOW_INVALID",
                            format!("script step {id:?} needs a script"),
                        ));
                    }
                }
                other => {
                    return Err(WorkflowError::new(
                        "WORKFLOW_INVALID",
                        format!("step {id:?} has unknown kind {other:?}"),
                    ))
                }
            }
        }
        for step in &self.steps {
            for dep in &step.depends_on {
                if dep == &step.id {
                    return Err(WorkflowError::new(
                        "WORKFLOW_INVALID",
                        format!("step {:?} cannot depend on itself", step.id),
                    ));
                }
                if !ids.contains(dep) {
                    return Err(WorkflowError::new(
                        "WORKFLOW_INVALID",
                        format!("step {:?} depends on unknown step {dep:?}", step.id),
                    ));
                }
            }
        }
        // Cycle check (Kahn).
        let mut indegree: HashMap<&str, usize> = self
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s.depends_on.len()))
            .collect();
        let mut ready: Vec<&str> = indegree
            .iter()
            .filter(|(_, d)| **d == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut seen = 0usize;
        while let Some(id) = ready.pop() {
            seen += 1;
            for s in &self.steps {
                if s.depends_on.iter().any(|d| d == id) {
                    if let Some(n) = indegree.get_mut(s.id.as_str()) {
                        *n = n.saturating_sub(1);
                        if *n == 0 {
                            ready.push(s.id.as_str());
                        }
                    }
                }
            }
        }
        if seen != self.steps.len() {
            return Err(WorkflowError::new(
                "WORKFLOW_INVALID",
                "workflow steps contain a dependency cycle",
            ));
        }
        Ok(())
    }

    /// Topological order (stable: declaration order breaks ties).
    pub fn topo_order(&self) -> Vec<&WorkflowStep> {
        let mut done: HashSet<&str> = HashSet::new();
        let mut order = Vec::new();
        while order.len() < self.steps.len() {
            let mut progressed = false;
            for step in &self.steps {
                if done.contains(step.id.as_str()) {
                    continue;
                }
                if step.depends_on.iter().all(|d| done.contains(d.as_str())) {
                    done.insert(step.id.as_str());
                    order.push(step);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        order
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DefinitionStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    definitions: Vec<WorkflowDefinition>,
}

pub fn definitions_path() -> PathBuf {
    subdir("workflows").join("definitions.json")
}

/// Built-in definitions (always present, read-only).
pub fn builtin_definitions() -> Vec<WorkflowDefinition> {
    vec![WorkflowDefinition {
        name: "ralph-loop".into(),
        description: "Iterate toward one immutable objective with a fresh child and bounded structured handoff per round.".into(),
        when_to_use: "Use the ralph tool ONLY when the direct human explicitly asks for a Ralph loop or fresh-agent iterative execution.".into(),
        phases: vec![WorkflowPhase {
            title: "Fresh-agent rounds".into(),
            detail: "One clean child context per Ralph round.".into(),
        }],
        steps: vec![WorkflowStep {
            id: "round".into(),
            kind: "agent".into(),
            phase: Some("Fresh-agent rounds".into()),
            prompt: "Ralph round: one fresh child per round; report structured JSON {status, summary, evidence, nextSteps, blocker}.".into(),
            tool: String::new(),
            args: Value::Null,
            command: String::new(),
            script: String::new(),
            cwd: None,
            depends_on: vec![],
            items: vec![],
            max_concurrency: None,
        }],
        max_agents: None,
        builtin: true,
    }]
}

pub fn list_definitions() -> Result<Vec<WorkflowDefinition>, WorkflowError> {
    let path = definitions_path();
    let store: DefinitionStore = with_file_lock(&path, || load_json(&path))
        .map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
    let mut out = builtin_definitions();
    for d in store.definitions {
        if let Some(existing) = out.iter_mut().find(|x| x.name == d.name) {
            *existing = d;
        } else {
            out.push(d);
        }
    }
    Ok(out)
}

pub fn get_definition(name: &str) -> Result<Option<WorkflowDefinition>, WorkflowError> {
    Ok(list_definitions()?.into_iter().find(|d| d.name == name))
}

/// Create or replace a user definition.
pub fn save_definition(mut def: WorkflowDefinition) -> Result<WorkflowDefinition, WorkflowError> {
    if builtin_definitions().iter().any(|b| b.name == def.name) {
        return Err(WorkflowError::new(
            "WORKFLOW_INVALID",
            format!("workflow {:?} is built-in and cannot be replaced", def.name),
        ));
    }
    def.builtin = false;
    def.name = def.name.trim().to_string();
    def.validate()?;
    let path = definitions_path();
    with_file_lock(&path, || {
        let mut store: DefinitionStore = load_json(&path)
            .map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        store.version = WORKFLOW_STORE_VERSION;
        if let Some(existing) = store.definitions.iter_mut().find(|d| d.name == def.name) {
            *existing = def.clone();
        } else {
            store.definitions.push(def.clone());
        }
        save_json(&path, &store).map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        Ok(def)
    })
}

pub fn delete_definition(name: &str) -> Result<bool, WorkflowError> {
    if builtin_definitions().iter().any(|b| b.name == name) {
        return Err(WorkflowError::new(
            "WORKFLOW_INVALID",
            format!("workflow {name:?} is built-in and cannot be deleted"),
        ));
    }
    let path = definitions_path();
    with_file_lock(&path, || {
        let mut store: DefinitionStore = load_json(&path)
            .map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        let before = store.definitions.len();
        store.definitions.retain(|d| d.name != name);
        if store.definitions.len() == before {
            return Ok(false);
        }
        save_json(&path, &store).map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        Ok(true)
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRecord {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub phase: Option<String>,
    pub status: String,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default)]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub output: Value,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub agents_started: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhaseRecord {
    pub title: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRunRecord {
    pub id: String,
    pub workflow: String,
    #[serde(default)]
    pub description: String,
    pub status: RunStatus,
    pub started_at_ms: i64,
    #[serde(default)]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub agents_started: u32,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    #[serde(default)]
    pub phases: Vec<PhaseRecord>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub background: bool,
    /// Ralph reports (round history) when this run is a Ralph loop.
    #[serde(default)]
    pub reports: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RunStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    runs: Vec<WorkflowRunRecord>,
}

pub fn runs_path() -> PathBuf {
    subdir("workflows").join("runs.json")
}

fn load_runs() -> Result<RunStore, WorkflowError> {
    let path = runs_path();
    with_file_lock(&path, || load_json(&path)).map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))
}

pub(crate) fn persist_run(record: &WorkflowRunRecord) -> Result<(), WorkflowError> {
    let path = runs_path();
    with_file_lock(&path, || {
        let mut store: RunStore = load_json(&path)
            .map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        store.version = WORKFLOW_STORE_VERSION;
        if let Some(existing) = store.runs.iter_mut().find(|r| r.id == record.id) {
            *existing = record.clone();
        } else {
            store.runs.push(record.clone());
        }
        while store.runs.len() > MAX_RUN_RECORDS {
            store.runs.remove(0);
        }
        save_json(&path, &store).map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))
    })
}

/// List runs, newest first.
pub fn list_runs(limit: usize) -> Result<Vec<WorkflowRunRecord>, WorkflowError> {
    let mut runs = load_runs()?.runs;
    runs.sort_by(|a, b| b.started_at_ms.cmp(&a.started_at_ms));
    runs.truncate(limit.max(1));
    Ok(runs)
}

pub fn get_run(run_id: &str) -> Result<Option<WorkflowRunRecord>, WorkflowError> {
    Ok(load_runs()?.runs.into_iter().find(|r| r.id == run_id))
}

/// Restart recovery: any record left \`running\` by a dead process is marked
/// failed with code \`WORKFLOW_INTERRUPTED\` so the UI never shows a zombie run.
pub fn recover_orphaned_runs() -> Result<usize, WorkflowError> {
    let path = runs_path();
    with_file_lock(&path, || {
        let mut store: RunStore = load_json(&path)
            .map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        let now = now_ms();
        let mut changed = 0usize;
        for run in &mut store.runs {
            if run.status == RunStatus::Running {
                run.status = RunStatus::Failed;
                run.ended_at_ms = Some(now);
                run.error = Some("workflow run was interrupted by a process restart".into());
                run.error_code = Some("WORKFLOW_INTERRUPTED".into());
                changed += 1;
            }
        }
        if changed > 0 {
            save_json(&path, &store).map_err(|e| WorkflowError::new("WORKFLOW_INTERNAL", e))?;
        }
        Ok(changed)
    })
}

/// One agent call request passed to a [\`WorkflowHost\`].
#[derive(Debug, Clone)]
pub struct AgentCall {
    pub prompt: String,
    pub step_id: String,
    pub phase: Option<String>,
    pub item: Option<Value>,
    pub cwd: String,
    pub session_id: String,
}

/// v4.0.0 (N6): structured result of one \`shell\` step.
///
/// * \`output\` — the rich text kept in the run record (raw output for the
///   default host, the guarded \`run_shell\` envelope for the GUI/CLI host).
/// * \`stdout\` — the exact raw stdout used for \`{{steps.<id>}}\` template
///   chaining. Structured, never parsed back out of the envelope text: a
///   command is free to print lines such as \`stderr:\` or \`[journal] …\`
///   without truncating its own value.
#[derive(Debug, Clone, Default)]
pub struct ShellCapture {
    pub output: String,
    pub stdout: String,
}

/// Everything the engine needs from the outside world. The GUI/CLI install real
/// runners (fresh Agent / tool registry); tests install deterministic doubles.
pub trait WorkflowHost: Send + Sync {
    fn run_agent(&self, call: &AgentCall) -> Result<String, String>;
    fn run_tool(&self, _name: &str, _args: &Value, _cwd: &str) -> Result<String, String> {
        Err("tool runner is not available in this host".into())
    }
    /// Run one \`shell\` step. The default implementation goes through the
    /// same sandbox choke point as the run_shell tool (sandbox::command ->
    /// Policy::current() -> confine_argv + journal pre-image). Hosts that own a
    /// tool registry override this to route through the guarded tool pipeline
    /// so deny/ask rules, approval and intercept apply exactly like any other
    /// tool call.
    fn run_shell(&self, command: &str, cwd: &str) -> Result<String, String> {
        run_shell_command(command, cwd)
    }
    /// v4.0.0 (N6): structured capture for template chaining. The default host
    /// returns raw output from run_shell, so stdout == output. The guarded host
    /// overrides this and supplies the real raw stdout out of band.
    fn run_shell_capture(&self, command: &str, cwd: &str) -> Result<ShellCapture, String> {
        let output = self.run_shell(command, cwd)?;
        Ok(ShellCapture {
            stdout: output.clone(),
            output,
        })
    }
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub session_id: String,
    pub cwd: String,
    pub max_agents: Option<u32>,
    pub background: bool,
    pub cancel: Arc<AtomicBool>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            cwd: ".".into(),
            max_agents: None,
            background: false,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Render \`{{args.x}}\`, \`{{steps.<id>}}\` and \`{{item}}\` placeholders.
pub fn render_template(text: &str, args: &Value, outputs: &HashMap<String, Value>, item: Option<&Value>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let key = after[..close].trim();
        let value = resolve_template_key(key, args, outputs, item);
        match value {
            Some(v) => out.push_str(&v),
            None => {
                out.push_str("{{");
                out.push_str(key);
                out.push_str("}}");
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

fn resolve_template_key(key: &str, args: &Value, outputs: &HashMap<String, Value>, item: Option<&Value>) -> Option<String> {
    if key == "item" {
        return item.map(render_value);
    }
    if key == "item.text" || key == "item.output" {
        return item.map(render_value);
    }
    if let Some(path) = key.strip_prefix("args.") {
        return json_path(args, path).map(render_value);
    }
    if key == "args" {
        return Some(render_value(args));
    }
    if let Some(path) = key.strip_prefix("steps.") {
        let mut parts = path.splitn(2, '.');
        let id = parts.next()?;
        let field = parts.next().unwrap_or("output");
        let value = outputs.get(id)?;
        if field == "output" {
            return Some(render_value(value));
        }
        return json_path(value, field).map(render_value);
    }
    None
}

fn json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = match cur {
            Value::Object(map) => map.get(part)?,
            Value::Array(arr) => arr.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn render_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn render_value_tree(v: &Value, args: &Value, outputs: &HashMap<String, Value>) -> Value {
    match v {
        Value::String(s) => Value::String(render_template(s, args, outputs, None)),
        Value::Array(arr) => Value::Array(arr.iter().map(|x| render_value_tree(x, args, outputs)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, x)| (k.clone(), render_value_tree(x, args, outputs)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Write the plan-ledger checklist for a workflow run (best effort).
pub(crate) fn sync_plan_ledger(record: &WorkflowRunRecord) {
    use crate::plan_ledger::{set_for, TodoItem, TodoList, TodoStatus};
    let items: Vec<TodoItem> = record
        .steps
        .iter()
        .map(|s| TodoItem {
            content: format!("{} ({})", s.id, s.kind),
            status: match s.status.as_str() {
                "completed" => TodoStatus::Completed,
                "failed" | "cancelled" | "skipped" => TodoStatus::Cancelled,
                "running" => TodoStatus::InProgress,
                _ => TodoStatus::Pending,
            },
        })
        .collect();
    let task_id = format!("workflow:{}", record.id);
    set_for(&task_id, TodoList { items });
}

fn derive_phases(def: &WorkflowDefinition, record: &mut WorkflowRunRecord) {
    let mut phases = Vec::new();
    for p in &def.phases {
        let mut status = "pending".to_string();
        let steps: Vec<&StepRecord> = record
            .steps
            .iter()
            .filter(|s| s.phase.as_deref() == Some(p.title.as_str()))
            .collect();
        if !steps.is_empty() {
            if steps.iter().all(|s| s.status == "completed") {
                status = "completed".to_string();
            } else if steps.iter().any(|s| s.status == "running") {
                status = "running".to_string();
            } else if steps.iter().any(|s| matches!(s.status.as_str(), "failed" | "cancelled")) {
                status = "failed".to_string();
            }
        }
        phases.push(PhaseRecord { title: p.title.clone(), status });
    }
    record.phases = phases;
}

fn run_shell_command(command: &str, cwd: &str) -> Result<String, String> {
    // v4.0.0 (P0-1): workflow shell steps used to spawn sh directly, bypassing
    // the sandbox policy, program screen, shell screen and journal pre-image.
    // Build the child through the SAME choke point as the run_shell tool:
    // sandbox::command applies Policy::current() (session override + workspace
    // + extra roots), refuses read-only mode, screens the program/script and
    // wraps the argv with the kernel backend (confine_argv). A missing backend
    // fails closed, so an unconfined shell never runs.
    let policy = crate::sandbox::Policy::current();
    #[cfg(windows)]
    let (program, shell_args) = ("cmd", vec!["/C".to_string(), command.to_string()]);
    #[cfg(not(windows))]
    let (program, shell_args) = ("sh", vec!["-c".to_string(), command.to_string()]);
    let mut cmd = crate::sandbox::command(&policy, program, &shell_args)
        .map_err(|e| format!("{e}"))?;
    if !cwd.trim().is_empty() {
        cmd.current_dir(cwd);
    }
    cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("cannot start shell: {e}"))?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().map_err(|e| format!("shell output: {e}"))?;
                let mut text = String::from_utf8_lossy(&output.stdout).to_string();
                let err = String::from_utf8_lossy(&output.stderr);
                if !err.trim().is_empty() {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(&err);
                }
                if status.success() {
                    while text.ends_with('\n') || text.ends_with('\r') {
                        text.pop();
                    }
                    return Ok(text);
                }
                return Err(format!(
                    "command exited with status {}: {}",
                    status.code().unwrap_or(-1),
                    text.trim().chars().take(400).collect::<String>()
                ));
            }
            Ok(None) => {
                if start.elapsed().as_millis() as u64 > SHELL_TIMEOUT_MS {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("shell command timed out".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Err(format!("shell wait failed: {e}")),
        }
    }
}

/// Hard bounds for an inline workflow \`script\` step. boa_engine runs in this
/// process with no filesystem, network or subprocess bindings, so the only
/// fences it needs are loop/recursion/stack limits and the step timeout the
/// engine already applies around the run.
const MAX_SCRIPT_LOOP_ITERATIONS: u64 = 1_000_000;
const MAX_SCRIPT_RECURSION: usize = 128;

fn run_script_step(script: &str, args: &Value, outputs: &HashMap<String, Value>) -> Result<Value, String> {
    use boa_engine::{Context, Source};
    let mut ctx = Context::default();
    {
        let limits = ctx.runtime_limits_mut();
        limits.set_loop_iteration_limit(MAX_SCRIPT_LOOP_ITERATIONS);
        limits.set_recursion_limit(MAX_SCRIPT_RECURSION);
        limits.set_stack_size_limit(4 * 1024);
    }
    let steps = Value::Object(outputs.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    let program = format!(
        "const args = {};
const steps = {};
{}
",
        serde_json::to_string(args).unwrap_or_else(|_| "null".into()),
        serde_json::to_string(&steps).map_err(|e| format!("script step failed to encode steps: {e}"))?,
        script
    );
    let value = ctx
        .eval(Source::from_bytes(&program))
        .map_err(|e| format!("script step failed: {e}"))?;
    if value.is_undefined() {
        return Ok(Value::Null);
    }
    Ok(value.to_json(&mut ctx).ok().flatten().unwrap_or(Value::Null))
}

/// Execute a definition synchronously, persisting the run record at start, after
/// each step and at the end. Cancellation returns a cancelled record (not Err).
pub fn execute_definition(
    def: &WorkflowDefinition,
    args: &Value,
    opts: &RunOptions,
    host: &dyn WorkflowHost,
) -> Result<WorkflowRunRecord, WorkflowError> {
    def.validate()?;
    let max_agents = opts
        .max_agents
        .or(def.max_agents)
        .unwrap_or(DEFAULT_MAX_AGENTS)
        .max(1);
    let run_id = new_id("wfrun");
    let task_id = format!("workflow:{run_id}");
    let mut record = WorkflowRunRecord {
        id: run_id,
        workflow: def.name.clone(),
        description: def.description.clone(),
        status: RunStatus::Running,
        started_at_ms: now_ms(),
        ended_at_ms: None,
        agents_started: 0,
        result: None,
        error: None,
        error_code: None,
        steps: def
            .steps
            .iter()
            .map(|s| StepRecord {
                id: s.id.clone(),
                kind: s.kind.clone(),
                phase: s.phase.clone(),
                status: "pending".into(),
                started_at_ms: 0,
                ended_at_ms: None,
                output: Value::Null,
                error: None,
                agents_started: 0,
            })
            .collect(),
        phases: Vec::new(),
        session_id: opts.session_id.clone(),
        task_id: task_id.clone(),
        background: opts.background,
        reports: Vec::new(),
    };
    derive_phases(def, &mut record);
    persist_run(&record)?;
    sync_plan_ledger(&record);
    // v4.0.0 (P0-1): every mutating step is journaled under this run's task id
    // (write_file / apply_patch / sandbox pre-spawn snapshot all read
    // journal::current_task on this thread). Restored when the run returns.
    let _journal_task = crate::journal::enter_task(&task_id);
    if !opts.session_id.is_empty() {
        crate::journal::set_task_session(&task_id, &opts.session_id);
    }

    let mut outputs: HashMap<String, Value> = HashMap::new();
    let finish = |record: &mut WorkflowRunRecord, status: RunStatus, result: Option<Value>, error: Option<String>, code: Option<String>| {
        record.status = status;
        record.result = result;
        record.error = error;
        record.error_code = code;
        record.ended_at_ms = Some(now_ms());
        derive_phases(def, record);
        let _ = persist_run(record);
        sync_plan_ledger(record);
    };

    for step in def.topo_order() {
        if opts.cancel.load(Ordering::SeqCst) {
            if let Some(rec) = record.steps.iter_mut().find(|s| s.id == step.id) {
                rec.status = "cancelled".into();
            }
            finish(&mut record, RunStatus::Cancelled, None, Some("workflow run was cancelled".into()), Some("CANCELLED".into()));
            return Ok(record);
        }
        let idx = record.steps.iter().position(|s| s.id == step.id).expect("step present");
        record.steps[idx].status = "running".into();
        record.steps[idx].started_at_ms = now_ms();
        derive_phases(def, &mut record);
        persist_run(&record)?;
        sync_plan_ledger(&record);

        let step_cwd = step
            .cwd
            .as_deref()
            .map(|c| render_template(c, args, &outputs, None))
            .unwrap_or_else(|| opts.cwd.clone());
        // Resolve a relative cwd once against the process directory so
        // CallContext / Policy::current() always receives an absolute
        // execution-world path (a relative spelling would fall back to the
        // process-global workspace and lose the session override).
        let step_cwd = {
            let p = std::path::PathBuf::from(&step_cwd);
            if p.is_absolute() {
                step_cwd.clone()
            } else {
                std::env::current_dir()
                    .map(|d| d.join(&p))
                    .unwrap_or(p)
                    .to_string_lossy()
                    .to_string()
            }
        };
        // v4.0.0 (P0-1/P1-5): publish this step's session + workspace for the
        // duration of the step. Policy::current() resolves the session sandbox
        // override and cwd, tool_ctx::current_cwd() sees the workflow workspace,
        // and RuntimeWorkflowHost's guarded tool/shell pipeline reads the same
        // context. Restored on leave so nested runs never leak.
        let _workflow_call_ctx = crate::sandbox_policy::CallContextGuard::install(
            crate::sandbox_policy::CallContext {
                session_id: if opts.session_id.is_empty() {
                    None
                } else {
                    Some(opts.session_id.clone())
                },
                cwd: Some(step_cwd.clone()),
                ..Default::default()
            },
        );
        let _workflow_cwd_guard = crate::tools::use_skill::ToolCwdGuard::install(
            std::path::PathBuf::from(&step_cwd),
        );

        let outcome: Result<(Value, u32, Option<Value>), (String, String)> = match step.kind.as_str() {
            "agent" => {
                if record.agents_started + 1 > max_agents {
                    Err(("AGENT_CAP".into(), format!("workflow exceeded max_agents ({max_agents})")))
                } else {
                    let prompt = render_template(&step.prompt, args, &outputs, None);
                    let call = AgentCall {
                        prompt,
                        step_id: step.id.clone(),
                        phase: step.phase.clone(),
                        item: None,
                        cwd: step_cwd.clone(),
                        session_id: opts.session_id.clone(),
                    };
                    match host.run_agent(&call) {
                        Ok(text) => Ok((coerce_output(text), 1, None)),
                        Err(e) => Err(("WORKFLOW_FAILED".into(), e)),
                    }
                }
            }
            "tool" => {
                let tool_args = if step.args.is_null() { Value::Object(Default::default()) } else { render_value_tree(&step.args, args, &outputs) };
                match host.run_tool(&step.tool, &tool_args, &step_cwd) {
                    Ok(text) => Ok((coerce_output(text), 0, None)),
                    Err(e) => Err(("WORKFLOW_FAILED".into(), e)),
                }
            }
            "shell" => {
                // \`shell\` never counts as an agent.
                let command = render_template(&step.command, args, &outputs, None);
                match host.run_shell_capture(&command, &step_cwd) {
                    Ok(cap) => {
                        // v4.0.0 (N6): template chaining gets the structured raw
                        // stdout; the rich guarded envelope stays in the record.
                        // v4.4.0: Windows stdout ends with \r\n; trimming only
                        // the \n left a stray \r in the template value, and the
                        // next step's command line (echo ... world) was then
                        // split on it and refused by the shell screen.
                        let template = cap.stdout.trim_end_matches(['\r', '\n']).to_string();
                        Ok((Value::String(cap.output), 0, Some(Value::String(template))))
                    }
                    Err(e) => Err(("WORKFLOW_FAILED".into(), e)),
                }
            }
            "script" => {
                // A bounded JS step: pure data in/out, zero host capabilities.
                let program = render_template(&step.script, args, &outputs, None);
                match run_script_step(&program, args, &outputs) {
                    Ok(v) => Ok((v, 0, None)),
                    Err(e) => Err(("WORKFLOW_FAILED".into(), e)),
                }
            }
            "map" => {
                let items: Vec<Value> = step
                    .items
                    .iter()
                    .map(|it| render_value_tree(it, args, &outputs))
                    .collect();
                let concurrency = step.max_concurrency.unwrap_or(DEFAULT_MAX_CONCURRENCY).clamp(1, 16);
                let n = items.len();
                let started = AtomicU32::new(0);
                let next = AtomicUsize::new(0);
                let results: Mutex<Vec<Option<Result<String, String>>>> =
                    Mutex::new((0..n).map(|_| None).collect());
                let error: Mutex<Option<String>> = Mutex::new(None);
                let cancel = &opts.cancel;
                std::thread::scope(|scope| {
                    for _ in 0..concurrency.min(n) {
                        scope.spawn(|| loop {
                            if cancel.load(Ordering::SeqCst) {
                                break;
                            }
                            let i = next.fetch_add(1, Ordering::SeqCst);
                            if i >= n {
                                break;
                            }
                            if started.fetch_add(1, Ordering::SeqCst) + 1 + record.agents_started > max_agents {
                                if let Ok(mut guard) = error.lock() {
                                    *guard = Some(format!("workflow exceeded max_agents ({max_agents})"));
                                }
                                break;
                            }
                            let prompt = render_template(&step.prompt, args, &outputs, Some(&items[i]));
                            let call = AgentCall {
                                prompt,
                                step_id: format!("{}#{i}", step.id),
                                phase: step.phase.clone(),
                                item: Some(items[i].clone()),
                                cwd: step_cwd.clone(),
                                session_id: opts.session_id.clone(),
                            };
                            let res = host.run_agent(&call);
                            if res.is_err() {
                                if let Ok(mut guard) = error.lock() {
                                    if guard.is_none() {
                                        *guard = res.clone().err();
                                    }
                                }
                            }
                            if let Ok(mut guard) = results.lock() {
                                guard[i] = Some(res);
                            }
                        });
                    }
                });
                let started_count = started.load(Ordering::SeqCst).min(max_agents);
                let err = error.into_inner().unwrap_or(None);
                if let Some(e) = err {
                    let code = if e.contains("max_agents") { "AGENT_CAP" } else { "WORKFLOW_FAILED" };
                    Err((code.into(), e))
                } else if opts.cancel.load(Ordering::SeqCst) {
                    Err(("CANCELLED".into(), "workflow run was cancelled".into()))
                } else {
                    let vals = results
                        .into_inner()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| match r {
                            Some(Ok(s)) => coerce_output(s),
                            _ => Value::Null,
                        })
                        .collect();
                    Ok((Value::Array(vals), started_count, None))
                }
            }
            other => Err(("WORKFLOW_INVALID".into(), format!("unknown step kind {other:?}"))),
        };

        match outcome {
            Ok((value, agents, template_override)) => {
                // v4.0.0 merge fix + N6: the guarded host keeps the run_shell
                // tool's formatted envelope in the run record, while template
                // chaining ({{steps.<id>}}) uses the structured raw stdout the
                // host returned out of band. No text parsing of the envelope
                // (which could conflict with stdout lines like `stderr:`).
                let template_value = template_override.unwrap_or_else(|| value.clone());
                outputs.insert(step.id.clone(), template_value);
                let rec = &mut record.steps[idx];
                rec.status = "completed".into();
                rec.output = value;
                rec.ended_at_ms = Some(now_ms());
                rec.agents_started = agents;
                record.agents_started += agents;
                derive_phases(def, &mut record);
                persist_run(&record)?;
                sync_plan_ledger(&record);
            }
            Err((code, err)) => {
                if code == "CANCELLED" {
                    if let Some(rec) = record.steps.iter_mut().find(|s| s.id == step.id) {
                        rec.status = "cancelled".into();
                    }
                    finish(&mut record, RunStatus::Cancelled, None, Some(err), Some("CANCELLED".into()));
                    return Ok(record);
                }
                if let Some(rec) = record.steps.iter_mut().find(|s| s.id == step.id) {
                    rec.status = "failed".into();
                    rec.error = Some(err.clone());
                    rec.ended_at_ms = Some(now_ms());
                }
                if let Some(rec) = record.steps.iter_mut().find(|s| s.id == step.id) {
                    rec.agents_started = 0;
                }
                finish(&mut record, RunStatus::Failed, None, Some(err), Some(code));
                return Ok(record);
            }
        }
    }

    let last_value = def
        .steps
        .last()
        .and_then(|s| outputs.get(&s.id))
        .cloned()
        .unwrap_or(Value::Null);
    finish(&mut record, RunStatus::Completed, Some(last_value), None, None);
    Ok(record)
}

fn coerce_output(text: String) -> Value {
    let trimmed = text.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            return v;
        }
    }
    Value::String(text)
}

// ---------------------------------------------------------------------------
// Global host/sink registration (installed by the GUI/CLI runtime)
// ---------------------------------------------------------------------------

static GLOBAL_HOST: std::sync::OnceLock<Mutex<Option<Arc<dyn WorkflowHost>>>> = std::sync::OnceLock::new();

fn host_slot() -> &'static Mutex<Option<Arc<dyn WorkflowHost>>> {
    GLOBAL_HOST.get_or_init(|| Mutex::new(None))
}

/// Install (or clear) the process-wide workflow host used by the workflow and
/// ralph model tools. The GUI/CLI installs a real fresh-agent/tool runner;
/// tests install deterministic doubles.
pub fn set_global_host(host: Option<Arc<dyn WorkflowHost>>) {
    if let Ok(mut guard) = host_slot().lock() {
        *guard = host;
    }
}

pub fn global_host() -> Option<Arc<dyn WorkflowHost>> {
    host_slot().lock().ok().and_then(|g| g.clone())
}

/// Sink that records background workflow runs in the host's background-jobs
/// table (the GUI / CLI installs one backed by bg_jobs).
pub trait WorkflowJobSink: Send + Sync {
    fn register(&self, run_id: &str, workflow: &str, session_id: &str) -> Result<String, String>;
    fn finish(&self, job_id: &str, run_id: &str, ok: bool, summary: &str);
}

static GLOBAL_SINK: std::sync::OnceLock<Mutex<Option<Arc<dyn WorkflowJobSink>>>> = std::sync::OnceLock::new();

fn sink_slot() -> &'static Mutex<Option<Arc<dyn WorkflowJobSink>>> {
    GLOBAL_SINK.get_or_init(|| Mutex::new(None))
}

pub fn set_job_sink(sink: Option<Arc<dyn WorkflowJobSink>>) {
    if let Ok(mut guard) = sink_slot().lock() {
        *guard = sink;
    }
}

pub fn job_sink() -> Option<Arc<dyn WorkflowJobSink>> {
    sink_slot().lock().ok().and_then(|g| g.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::automation::TEST_ENV_LOCK as ENV_LOCK;

    fn isolate(tag: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let _ = tag;
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        dir
    }

    struct RecordingHost {
        prompts: Mutex<Vec<String>>,
        fail_on: Option<String>,
    }

    impl WorkflowHost for RecordingHost {
        fn run_agent(&self, call: &AgentCall) -> Result<String, String> {
            self.prompts.lock().unwrap().push(call.prompt.clone());
            if self.fail_on.as_deref().map(|f| call.prompt.contains(f)).unwrap_or(false) {
                return Err("agent exploded".into());
            }
            Ok(format!("result:{}", call.step_id))
        }
        fn run_tool(&self, name: &str, args: &Value, _cwd: &str) -> Result<String, String> {
            Ok(format!("tool:{name}:{}", args["x"].as_str().unwrap_or("")))
        }
    }

    fn map_workflow() -> WorkflowDefinition {
        WorkflowDefinition {
            name: "audit".into(),
            description: "fan out".into(),
            when_to_use: String::new(),
            phases: vec![WorkflowPhase { title: "Scan".into(), detail: String::new() }],
            steps: vec![
                WorkflowStep {
                    id: "scan".into(),
                    kind: "map".into(),
                    phase: Some("Scan".into()),
                    prompt: "inspect {{item}} for {{args.goal}}".into(),
                    tool: String::new(),
                    args: Value::Null,
                    command: String::new(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec![],
                    items: vec![Value::String("a.rs".into()), Value::String("b.rs".into())],
                    max_concurrency: Some(2),
                },
                WorkflowStep {
                    id: "summarize".into(),
                    kind: "agent".into(),
                    phase: Some("Scan".into()),
                    prompt: "summarize {{steps.scan}}".into(),
                    tool: String::new(),
                    args: Value::Null,
                    command: String::new(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec!["scan".into()],
                    items: vec![],
                    max_concurrency: None,
                },
            ],
            max_agents: Some(4),
            builtin: false,
        }
    }

    #[test]
    fn definition_validation_catches_cycles_unknown_deps_and_bad_kinds() {
        let mut def = map_workflow();
        def.validate().unwrap();
        def.steps[0].depends_on = vec!["summarize".into()];
        assert!(def.validate().unwrap_err().message.contains("cycle"));
        def.steps[0].depends_on = vec!["ghost".into()];
        assert!(def.validate().unwrap_err().message.contains("unknown"));
        let mut def2 = map_workflow();
        def2.steps[0].kind = "magic".into();
        assert!(def2.validate().unwrap_err().message.contains("unknown kind"));
    }

    #[test]
    fn save_list_builtin_and_round_trip_definitions() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("defs");
        let listed = list_definitions().unwrap();
        assert!(listed.iter().any(|d| d.name == "ralph-loop" && d.builtin));
        let def = map_workflow();
        save_definition(def.clone()).unwrap();
        assert_eq!(get_definition("audit").unwrap().unwrap().name, "audit");
        assert!(delete_definition("audit").unwrap());
        assert!(delete_definition("ralph-loop").is_err());
    }

    #[test]
    fn execute_fanout_dag_writes_run_record_and_plan_ledger() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("exec");
        let def = map_workflow();
        let host = RecordingHost { prompts: Mutex::new(Vec::new()), fail_on: None };
        let opts = RunOptions { session_id: "s1".into(), cwd: ".".into(), ..Default::default() };
        let rec = execute_definition(&def, &serde_json::json!({"goal": "audit"}), &opts, &host).unwrap();
        assert_eq!(rec.status, RunStatus::Completed);
        assert_eq!(rec.agents_started, 3);
        let prompts = host.prompts.lock().unwrap().clone();
        assert!(prompts.iter().any(|p| p.contains("inspect a.rs for audit")));
        assert!(prompts.iter().any(|p| p.contains("inspect b.rs for audit")));
        assert!(prompts.iter().any(|p| p.contains("summarize")));
        let loaded = get_run(&rec.id).unwrap().unwrap();
        assert_eq!(loaded.status, RunStatus::Completed);
        assert_eq!(loaded.phases[0].status, "completed");
        // Plan ledger received the step checklist.
        let plan = crate::plan_ledger::plan_for(&format!("workflow:{}", rec.id)).unwrap();
        let list = crate::plan_ledger::list_for(&format!("workflow:{}", rec.id));
        assert_eq!(list.items.len(), 2);
        assert!(list.items.iter().all(|i| i.status == crate::plan_ledger::TodoStatus::Completed));
        let _ = plan;
    }

    #[test]
    fn agent_cap_and_cancellation_are_enforced_honestly() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("cap");
        let mut def = map_workflow();
        def.max_agents = Some(1);
        let host = RecordingHost { prompts: Mutex::new(Vec::new()), fail_on: None };
        let opts = RunOptions { session_id: "s1".into(), cwd: ".".into(), ..Default::default() };
        let rec = execute_definition(&def, &Value::Null, &opts, &host).unwrap();
        assert_eq!(rec.status, RunStatus::Failed);
        assert_eq!(rec.error_code.as_deref(), Some("AGENT_CAP"));

        // Cancellation before start yields a cancelled record, not a silent success.
        let cancel = Arc::new(AtomicBool::new(true));
        let opts2 = RunOptions { cancel, ..Default::default() };
        let def2 = map_workflow();
        let rec2 = execute_definition(&def2, &Value::Null, &opts2, &host).unwrap();
        assert_eq!(rec2.status, RunStatus::Cancelled);
        assert_eq!(rec2.error_code.as_deref(), Some("CANCELLED"));
    }

    #[test]
    fn failed_agent_marks_run_failed_and_orphans_recover_after_restart() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("fail");
        let def = map_workflow();
        let host = RecordingHost { prompts: Mutex::new(Vec::new()), fail_on: Some("inspect a.rs".into()) };
        let opts = RunOptions { session_id: "s1".into(), cwd: ".".into(), ..Default::default() };
        let rec = execute_definition(&def, &Value::Null, &opts, &host).unwrap();
        assert_eq!(rec.status, RunStatus::Failed);
        assert!(rec.error.as_ref().unwrap().contains("agent exploded"));

        // A stale running record from a dead process is recovered as failed.
        let mut orphan = rec.clone();
        orphan.id = "wfrun_orphan".into();
        orphan.status = RunStatus::Running;
        orphan.error = None;
        orphan.error_code = None;
        persist_run(&orphan).unwrap();
        assert_eq!(recover_orphaned_runs().unwrap(), 1);
        let fixed = get_run("wfrun_orphan").unwrap().unwrap();
        assert_eq!(fixed.status, RunStatus::Failed);
        assert_eq!(fixed.error_code.as_deref(), Some("WORKFLOW_INTERRUPTED"));
    }

    #[test]
    fn shell_and_tool_steps_execute_through_the_host() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("shell");
        let def = WorkflowDefinition {
            name: "mixed".into(),
            description: String::new(),
            when_to_use: String::new(),
            phases: vec![],
            steps: vec![
                WorkflowStep {
                    id: "t".into(),
                    kind: "tool".into(),
                    phase: None,
                    prompt: String::new(),
                    tool: "demo".into(),
                    args: serde_json::json!({"x": "{{args.who}}"}),
                    command: String::new(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec![],
                    items: vec![],
                    max_concurrency: None,
                },
                WorkflowStep {
                    id: "s".into(),
                    kind: "shell".into(),
                    phase: None,
                    prompt: String::new(),
                    tool: String::new(),
                    args: Value::Null,
                    command: "echo {{steps.t}}".into(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec!["t".into()],
                    items: vec![],
                    max_concurrency: None,
                },
            ],
            max_agents: None,
            builtin: false,
        };
        let host = RecordingHost { prompts: Mutex::new(Vec::new()), fail_on: None };
        let opts = RunOptions::default();
        let rec = execute_definition(&def, &serde_json::json!({"who": "ada"}), &opts, &host).unwrap();
        assert_eq!(rec.status, RunStatus::Completed);
        assert!(rec.steps[0].output.as_str().unwrap().contains("tool:demo:ada"));
        assert!(rec.steps[1].output.as_str().unwrap().contains("tool:demo:ada"));
    }

    fn shell_workflow(command: &str) -> WorkflowDefinition {
        WorkflowDefinition {
            name: "shell-only".into(),
            description: String::new(),
            when_to_use: String::new(),
            phases: vec![],
            steps: vec![WorkflowStep {
                id: "s".into(),
                kind: "shell".into(),
                phase: None,
                prompt: String::new(),
                tool: String::new(),
                args: Value::Null,
                command: command.into(),
                script: String::new(),
                cwd: None,
                depends_on: vec![],
                items: vec![],
                max_concurrency: None,
            }],
            max_agents: None,
            builtin: false,
        }
    }

    // v4.0.0 (P0-1/P1-5): a shell step runs in the resolved workflow workspace
    // through the sandbox choke point (never the bare process cwd), and a
    // read-only session override refuses it before any child is spawned.
    #[cfg(unix)]
    #[test]
    fn shell_step_runs_in_workspace_and_read_only_refuses_it() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("wfshell");
        let ws = tempfile::tempdir().unwrap();
        let ws_path = ws.path().canonicalize().unwrap();
        let host = RecordingHost { prompts: Mutex::new(Vec::new()), fail_on: None };
        let opts = RunOptions {
            session_id: "wf-shell-ws".into(),
            cwd: ws_path.to_string_lossy().to_string(),
            ..Default::default()
        };
        let rec = execute_definition(&shell_workflow("pwd"), &Value::Null, &opts, &host).unwrap();
        assert_eq!(rec.status, RunStatus::Completed, "error: {:?}", rec.error);
        let printed = rec.steps[0].output.as_str().unwrap().trim().to_string();
        assert_eq!(
            std::fs::canonicalize(&printed).unwrap(),
            ws_path,
            "shell step must run in the workflow workspace, got {printed}"
        );

        crate::sandbox_policy::set_session_mode(
            "wf-shell-ro",
            crate::sandbox::SandboxMode::ReadOnly,
        );
        let opts_ro = RunOptions {
            session_id: "wf-shell-ro".into(),
            cwd: ws_path.to_string_lossy().to_string(),
            ..Default::default()
        };
        let rec_ro = execute_definition(
            &shell_workflow("echo SHOULD_NOT_RUN > escaped.txt"),
            &Value::Null,
            &opts_ro,
            &host,
        )
        .unwrap();
        crate::sandbox_policy::clear_session("wf-shell-ro");
        assert_eq!(rec_ro.status, RunStatus::Failed);
        let err = rec_ro.error.unwrap_or_default();
        assert!(err.contains("read-only"), "expected read-only refusal, got {err}");
        assert!(!ws_path.join("escaped.txt").exists());
    }

    // v4.0.0 (P0-1): workflow/ralph are side-effecting and never default Low.
    #[test]
    fn workflow_and_ralph_are_side_effecting_and_not_low_risk() {
        for name in ["workflow", "ralph"] {
            assert!(
                crate::tool_pipeline::default_side_effecting(name),
                "{name} must be side-effecting"
            );
            assert!(
                !crate::safety::cheap_low_risk(name, &serde_json::json!({}), "."),
                "{name} must not be cleared by the cheap pass"
            );
            let (risk, _) = crate::safety::classify_with_rule(name, &serde_json::json!({}), ".");
            assert_ne!(risk, crate::safety::RiskLevel::Low, "{name} must not default Low");
        }
    }

    // v4.0.0 (N6): chained shell steps expand {{steps.<id>}} from the
    // structured stdout returned by the host — never by parsing the guarded
    // run_shell envelope. Stdout lines that look like envelope markers
    // (stderr:, [journal] …, [sandbox…) must survive intact.
    struct TameCaptureHost;

    impl WorkflowHost for TameCaptureHost {
        fn run_agent(&self, _call: &AgentCall) -> Result<String, String> {
            Ok("unused".into())
        }

        fn run_tool(&self, name: &str, args: &Value, _cwd: &str) -> Result<String, String> {
            Ok(format!("tool:{name}:{}", args["x"].as_str().unwrap_or("")))
        }

        fn run_shell_capture(&self, command: &str, _cwd: &str) -> Result<ShellCapture, String> {
            if command == "first" {
                let tricky = "line1\nstderr:\n[journal] fake note\n[sandbox fake]\nline2";
                // The record keeps the rich guarded envelope (which embeds the
                // same tricky stdout lines); the structured stdout is separate.
                let output = format!("exit_code=0\nstdout:\n{tricky}\nstderr:\nreal err");
                Ok(ShellCapture {
                    output,
                    stdout: format!("{tricky}\n"),
                })
            } else {
                Ok(ShellCapture {
                    output: command.to_string(),
                    stdout: command.to_string(),
                })
            }
        }
    }

    #[test]
    fn shell_template_uses_structured_stdout_and_survives_envelope_like_lines() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("shell-tricky");
        let def = WorkflowDefinition {
            name: "chained".into(),
            description: String::new(),
            when_to_use: String::new(),
            phases: vec![],
            steps: vec![
                WorkflowStep {
                    id: "one".into(),
                    kind: "shell".into(),
                    phase: None,
                    prompt: String::new(),
                    tool: String::new(),
                    args: Value::Null,
                    command: "first".into(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec![],
                    items: vec![],
                    max_concurrency: None,
                },
                WorkflowStep {
                    id: "two".into(),
                    kind: "tool".into(),
                    phase: None,
                    prompt: String::new(),
                    tool: "echo".into(),
                    args: serde_json::json!({"x": "{{steps.one}}"}),
                    command: String::new(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec!["one".into()],
                    items: vec![],
                    max_concurrency: None,
                },
            ],
            max_agents: None,
            builtin: false,
        };
        let host = TameCaptureHost;
        let rec = execute_definition(&def, &Value::Null, &RunOptions::default(), &host).unwrap();
        assert_eq!(rec.status, RunStatus::Completed, "error: {:?}", rec.error);
        let out = rec.steps[1].output.as_str().unwrap();
        assert_eq!(
            out,
            "tool:echo:line1\nstderr:\n[journal] fake note\n[sandbox fake]\nline2"
        );
        // The record output still carries the guarded envelope verbatim.
        let record_out = rec.steps[0].output.as_str().unwrap();
        assert!(record_out.starts_with("exit_code=0\nstdout:\n"));
    }

    struct RawShellHost;

    impl WorkflowHost for RawShellHost {
        fn run_agent(&self, _call: &AgentCall) -> Result<String, String> {
            Ok("unused".into())
        }
        fn run_shell(&self, _command: &str, _cwd: &str) -> Result<String, String> {
            Ok("exit_code=0\nstdout:\nkept".into())
        }
    }

    #[test]
    fn default_host_stdout_is_not_reparsed_as_an_envelope() {
        // Even raw output that itself starts with "exit_code=" is passed
        // through unchanged by the default capture implementation.
        let got = RawShellHost.run_shell_capture("cmd", ".").unwrap();
        assert_eq!(got.stdout, "exit_code=0\nstdout:\nkept");
        assert_eq!(got.output, got.stdout);
    }

    #[test]
    fn script_step_runs_bounded_js_over_args_and_previous_steps() {
        use serde_json::json;
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("wf-script");
        let mk = |id: &str, script: &str, deps: Vec<String>| WorkflowStep {
            id: id.into(),
            kind: "script".into(),
            phase: None,
            prompt: String::new(),
            tool: String::new(),
            args: Value::Null,
            command: String::new(),
            script: script.into(),
            cwd: None,
            depends_on: deps,
            items: vec![],
            max_concurrency: None,
        };
        let def = WorkflowDefinition {
            name: "script-calc".into(),
            description: String::new(),
            when_to_use: String::new(),
            phases: vec![],
            steps: vec![
                mk("seed", "args.start + 1", vec![]),
                mk("double", "steps.seed * 2", vec!["seed".into()]),
            ],
            max_agents: None,
            builtin: false,
        };
        let host = RecordingHost { prompts: Mutex::new(Vec::new()), fail_on: None };
        let rec = execute_definition(&def, &json!({"start": 4}), &RunOptions::default(), &host).unwrap();
        assert_eq!(rec.status, RunStatus::Completed, "{rec:?}");
        assert_eq!(rec.steps[0].output, json!(5));
        assert_eq!(rec.steps[1].output, json!(10));
        assert_eq!(rec.result, Some(json!(10)));

        let mut bad = def.clone();
        bad.name = "script-bad".into();
        bad.steps[0].script = "throw new Error('boom')".into();
        let failed = execute_definition(&bad, &json!({"start": 1}), &RunOptions::default(), &host).unwrap();
        assert_eq!(failed.status, RunStatus::Failed);
        assert_eq!(failed.error_code.as_deref(), Some("WORKFLOW_FAILED"));
        assert!(failed.error.unwrap().contains("script step failed"));

        let mut empty = def.clone();
        empty.steps[0].script = "  ".into();
        assert!(empty.validate().unwrap_err().message.contains("needs a script"));
    }

}
