//! v5.0.0 — Close Atelier: the local Super Agent paradigm, P0 slice.
//!
//! `close super <goal>` drives the deterministic Atelier kernel in
//! `close_core::atelier` without any GUI process:
//!   Frame   — a Planner session turns the goal into contract cards; the
//!             kernel validates them (executable acceptance, DAG, baseline probe)
//!   Forge   — each ready contract runs in its own persistent child session
//!   Prove   — deterministic checks run in the workspace (exit codes, artifacts,
//!             changed-path scope) and an independent Inspector session judges
//!             the semantic rubric; failures produce Witnesses
//!   Land    — only evidence-backed verdicts land; a Witness spawns a bounded
//!             repair contract; landed work is written to the Close item brief
//!   Distill — a memory candidate is only *proposed* beside the ledger
//!
//! The ledger is the source of truth: re-running the same goal resumes the
//! newest active mission after a crash/kill, reclaims dead leases, and never
//! re-runs landed contracts. Everything is local: one SQLite store, one JSONL
//! ledger, zero cloud dependencies.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::headless::{self, SessionTarget, TurnOptions, TurnResult};
use close_core::atelier::{
    self, Acceptance, AttemptRecord, Budget, Contract, ContractSpec, GateOutcome,
    InspectorVerdict, Ledger, MissionState, RiskTier, Snapshot, Witness,
};
use close_core::atelier_prompts::{self, AtelierRole, PromptMode};
use close_core::config::Config;
use close_gui::db::Db;
use close_gui::items;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const LEASE_SECS: u64 = 300;
const PLANNER_STEPS: usize = 30;
const ARTISAN_STEPS: usize = 60;
const INSPECTOR_STEPS: usize = 20;
const FOLD_STEPS: usize = 20;

/// Auxiliary mapping beside the ledger: which Close item and sessions belong to
/// the mission. The ledger stays the source of truth for mission state; this
/// file only links human-facing rows to ledger contracts.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct RunLink {
    item_id: String,
    lead_session: String,
    cwd: String,
    sessions: BTreeMap<String, String>,
}

fn load_link(dir: &Path) -> RunLink {
    std::fs::read_to_string(dir.join("run.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_link(dir: &Path, link: &RunLink) -> Result<(), String> {
    let body = serde_json::to_string_pretty(link).map_err(|e| format!("encode run link: {e}"))?;
    let tmp = dir.join(".run.json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("write run link: {e}"))?;
    std::fs::rename(&tmp, dir.join("run.json")).map_err(|e| format!("commit run link: {e}"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn clip(s: &str, max: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let mut out: String = one.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn reload(ledger: &Ledger, mission_id: &str) -> Result<MissionState, String> {
    let (records, _) = ledger.load()?;
    atelier::project(mission_id, &records)
}

/// v5.3.0: the driver's stop token.
///
/// One process-wide flag. The interrupt handler sets it, the ledger watcher
/// sets it when another process stops the mission, and every headless turn
/// receives it — so a turn in flight is cancelled instead of running on.
fn stop_token() -> Arc<AtomicBool> {
    static TOKEN: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    TOKEN.get_or_init(|| Arc::new(AtomicBool::new(false))).clone()
}

/// v5.3.0: Ctrl-C during `close super`.
///
/// Before this the driver only looked at `--stop` / `--pause` at startup,
/// so a run that was already forging could not be stopped from the keyboard.
/// The handler only stores an atomic (async-signal-safe); a watcher thread
/// moves the flag into the stop token.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// How many times Ctrl-C landed since the handler was installed.
static INTERRUPT_PRESSES: AtomicUsize = AtomicUsize::new(0);

#[cfg(unix)]
extern "C" fn on_super_sigint(_: libc::c_int) {
    INTERRUPT_PRESSES.fetch_add(1, Ordering::SeqCst);
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// The Windows half of the same contract: `SetConsoleCtrlHandler` lives in
/// kernel32, which every Windows process links already, so the handler costs
/// four lines and keeps a platform crate out of the dependency graph.
#[cfg(windows)]
mod super_console_ctrl {
    pub type Bool = i32;
    pub type Handler = Option<unsafe extern "system" fn(u32) -> Bool>;
    pub const CTRL_C_EVENT: u32 = 0;
    extern "system" {
        pub fn SetConsoleCtrlHandler(handler: Handler, add: Bool) -> Bool;
    }
}

#[cfg(windows)]
unsafe extern "system" fn on_super_console_ctrl(event: u32) -> super_console_ctrl::Bool {
    if event == super_console_ctrl::CTRL_C_EVENT {
        INTERRUPT_PRESSES.fetch_add(1, Ordering::SeqCst);
        INTERRUPTED.store(true, Ordering::SeqCst);
        return 1;
    }
    0
}

/// Install the interrupt handler. Called once, before the driver loop.
fn install_stop_handler() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, on_super_sigint as *const () as libc::sighandler_t);
    }
    #[cfg(windows)]
    unsafe {
        super_console_ctrl::SetConsoleCtrlHandler(Some(on_super_console_ctrl), 1);
    }
}

/// Turn the interrupt flag into the stop token.
///
/// The first Ctrl-C stops the mission; a second one ends the process, because
/// a terminal must always be recoverable.
fn spawn_interrupt_watcher(token: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !token.load(Ordering::SeqCst) {
            if INTERRUPTED.swap(false, Ordering::SeqCst) {
                if INTERRUPT_PRESSES.load(Ordering::SeqCst) > 1 {
                    std::process::exit(130);
                }
                token.store(true, Ordering::SeqCst);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    })
}

/// v5.3.0: watch the ledger while a turn is in flight.
///
/// Another process (the terminal's Stop, `close mission stop <id>`) writes the
/// stop into the ledger; this thread notices it and cancels the turn that is
/// running, instead of letting it burn tokens until it ends on its own.
///
/// Only an explicit stop or pause cancels the turn: a mission that landed or
/// blocked simply has nothing left to do.
fn watch_mission(mission_id: String, token: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(300));
            if token.load(Ordering::SeqCst) {
                return;
            }
            match close_core::atelier::open_mission(&mission_id) {
                Ok((_ledger, _records, state)) => {
                    if state.status == "stopped" || state.status == "paused" {
                        token.store(true, Ordering::SeqCst);
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    })
}

/// v5.3.0: stop the mission in the ledger, so every other process sees it.
fn stop_mission_now(ledger: &Ledger, mission_id: &str, reason: &str) {
    match reload(ledger, mission_id) {
        Ok(state) => {
            if let Err(e) = atelier::stop_mission(ledger, &state, reason) {
                eprintln!("[atelier] could not stop the mission: {e}");
            }
        }
        Err(e) => eprintln!("[atelier] could not read the mission ledger: {e}"),
    }
}

/// Run one headless turn against the user's configured provider, isolated to
/// `cwd`, persisting the transcript under `session_id`.
///
/// `cancel` is the driver's stop token: when it is set, the turn ends at the
/// next checkpoint instead of running to completion.
fn run_turn_sync(
    cwd: &Path,
    session_id: &str,
    title: &str,
    task: String,
    schema: Option<Value>,
    steps: usize,
    provider: &str,
    role: AtelierRole,
    cancel: &Arc<AtomicBool>,
) -> Result<TurnResult, String> {
    let task = atelier_prompts::bound_role_task(role, &task);
    let opts = TurnOptions {
        cwd: cwd.to_path_buf(),
        task,
        session: SessionTarget::Ensure { id: session_id.to_string(), title: Some(title.to_string()) },
        steps,
        output_schema: schema,
        provider: provider.to_string(),
        prompt_mode: PromptMode::Atelier(role),
        ..Default::default()
    };
    let emit: Arc<dyn Fn(headless::RunEvent) + Send + Sync> = Arc::new(|_| {});
    headless::run_turn(&opts, emit, cancel.clone()).map_err(|e| format!("{e:#}"))
}

/// Accept either the structured payload the headless engine validated or a
/// JSON object embedded in the answer text (code fences tolerated).
fn json_from_result(result: &TurnResult) -> Result<Value, String> {
    if let Some(v) = &result.structured {
        return Ok(v.clone());
    }
    extract_json_object(&result.answer)
        .ok_or_else(|| format!("expected a JSON object in the answer, got: {}", clip(&result.answer, 200)))
}

fn extract_json_object(text: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
        if v.is_object() {
            return Some(v);
        }
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&text[start..=end]).ok()
}

// ---------------------------------------------------------------------------
// Role prompts (model-visible: English only)
// ---------------------------------------------------------------------------

fn planner_prompt(goal: &str, cwd: &Path, feedback: &str) -> String {
    let mut s = String::new();
    s.push_str("ATELIER FRAME\n");
    s.push_str(&format!("Goal: {}\nWorkspace: {}\n", goal.trim(), cwd.display()));
    if !feedback.trim().is_empty() {
        s.push_str(&format!(
            "\nKernel feedback on your previous plan: {}\nRevise the contracts and return the JSON object.\n",
            feedback.trim()
        ));
    }
    atelier_prompts::bound_role_task(AtelierRole::Planner, &s)
}

fn planner_schema() -> Value {
    json!({
        "type": "object",
        "required": ["contracts"],
        "properties": {
            "contracts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "title", "deliverable", "prompt", "acceptance"],
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "trace_to_goal": { "type": "string" },
                        "deliverable": { "type": "string" },
                        "prompt": { "type": "string" },
                        "deps": { "type": "array", "items": { "type": "string" } },
                        "attempt_limit": { "type": "integer" },
                        "acceptance": {
                            "type": "object",
                            "required": ["checks"],
                            "properties": {
                                "checks": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["command"],
                                        "properties": {
                                            "command": { "type": "string" },
                                            "expect_exit": { "type": "integer" },
                                            "timeout_secs": { "type": "integer" },
                                            "stdout_contains": { "type": "string" }
                                        }
                                    }
                                },
                                "artifacts": { "type": "array", "items": { "type": "string" } },
                                "write_scope": { "type": "array", "items": { "type": "string" } },
                                "forbid": { "type": "array", "items": { "type": "string" } },
                                "before": { "type": "string" },
                                "rubric": { "type": "string" },
                                "max_diff_lines": { "type": "integer" },
                                "requires_new_test": { "type": "boolean" },
                                "artifact_schema": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["path"],
                                        "properties": {
                                            "path": { "type": "string" },
                                            "min_bytes": { "type": "integer" },
                                            "must_contain": { "type": "array", "items": { "type": "string" } },
                                            "must_not_contain": { "type": "array", "items": { "type": "string" } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

fn describe_acceptance(acc: &Acceptance) -> String {
    let mut parts: Vec<String> = Vec::new();
    for c in &acc.checks {
        let mut s = format!("`{}` (expect exit {}", c.command, c.expect_exit);
        if !c.stdout_contains.is_empty() {
            s.push_str(&format!(", stdout contains {:?}", c.stdout_contains));
        }
        s.push(')');
        parts.push(s);
    }
    if !acc.artifacts.is_empty() {
        parts.push(format!("required artifacts: {}", acc.artifacts.join(", ")));
    }
    if !acc.write_scope.is_empty() {
        parts.push(format!("write scope: {}", acc.write_scope.join(", ")));
    }
    if !acc.forbid.is_empty() {
        parts.push(format!("forbidden paths: {}", acc.forbid.join(", ")));
    }
    if !acc.rubric.is_empty() {
        parts.push(format!("rubric: {}", acc.rubric));
    }
    if acc.max_diff_lines > 0 {
        parts.push(format!("max_diff_lines: {} changed line(s)", acc.max_diff_lines));
    }
    if acc.requires_new_test {
        parts.push("requires_new_test: at least one changed test file (*test* or tests/)".to_string());
    }
    for rule in &acc.artifact_schema {
        let mut s = format!("artifact_schema {:?}: min_bytes {}", rule.path, rule.min_bytes);
        if !rule.must_contain.is_empty() {
            s.push_str(&format!(", must_contain {:?}", rule.must_contain));
        }
        if !rule.must_not_contain.is_empty() {
            s.push_str(&format!(", must_not_contain {:?}", rule.must_not_contain));
        }
        parts.push(s);
    }
    if parts.is_empty() {
        parts.push("(none)".to_string());
    }
    parts.join("\n  - ")
}

/// P1: bounded context excerpts shown to the Artisan (<= 4000 chars total,
/// explicit truncation marker).
fn format_context_excerpts(paths: &[String], cwd: &Path) -> String {
    const MAX_TOTAL: usize = 1800;
    let mut out = String::new();
    let mut used = 0usize;
    out.push_str("Context excerpts (read-only reference, bounded):\n");
    for rel in paths {
        if used >= MAX_TOTAL {
            out.push_str(&format!("[context truncated: {MAX_TOTAL} char budget exhausted]\n"));
            break;
        }
        let p = cwd.join(rel);
        let body = match std::fs::read_to_string(&p) {
            Ok(b) => b,
            Err(_) => {
                out.push_str(&format!("--- {rel} (missing) ---\n"));
                continue;
            }
        };
        let remaining = MAX_TOTAL - used;
        let total = body.chars().count();
        let take = total.min(remaining);
        let excerpt: String = body.chars().take(take).collect();
        out.push_str(&format!("--- {rel} ({total} chars) ---\n{excerpt}\n"));
        used += take;
        if take < total {
            out.push_str(&format!("[... excerpt truncated: showing {take} of {total} chars of {rel} ...]\n"));
        }
    }
    out
}

fn artisan_prompt(state: &MissionState, contract: &Contract, cwd: &Path, prior_error: &str) -> String {
    let mut s = String::new();
    s.push_str("ATELIER FORGE\n");
    s.push_str(&format!("Mission goal: {}\n", state.goal));
    s.push_str(&format!("Contract {}: {}\n", contract.id, contract.title));
    if !contract.trace_to_goal.is_empty() {
        s.push_str(&format!("Why it exists: {}\n", contract.trace_to_goal));
    }
    s.push_str(&format!("Deliverable: {}\n", contract.deliverable));
    s.push_str("Acceptance (checked by the kernel after your turn):\n");
    s.push_str(&format!("  - {}\n", describe_acceptance(&contract.acceptance)));
    s.push_str(&format!("Workspace: {}\n", cwd.display()));
    if !prior_error.trim().is_empty() {
        s.push_str(&format!("\nPrevious attempt counterexample (Witness):\n{}\n", prior_error.trim()));
    }
    s.push_str(&format!("\nContract instructions:\n{}\n", contract.prompt));
    if !contract.context.is_empty() {
        s.push_str(&format!("\nContext files: {}\n", contract.context.join(", ")));
        s.push_str(&format_context_excerpts(&contract.context, cwd));
    }
    atelier_prompts::bound_role_task(AtelierRole::Artisan, &s)
}

fn inspector_prompt(
    state: &MissionState,
    contract: &Contract,
    attempt: u32,
    gate: &GateOutcome,
    answer: &str,
    cwd: &Path,
) -> String {
    let mut s = String::new();
    s.push_str("ATELIER PROVE\n");
    s.push_str(&format!("Mission goal: {}\n", state.goal));
    s.push_str(&format!("Contract {}: {} (attempt {})\n", contract.id, contract.title, attempt));
    s.push_str(&format!("Deliverable: {}\n", contract.deliverable));
    s.push_str("Acceptance:\n");
    s.push_str(&format!("  - {}\n", describe_acceptance(&contract.acceptance)));
    s.push_str(&format!("Changed files recorded by the kernel: {:?}\n", gate.changed_files));
    s.push_str("Deterministic checks recorded by the kernel:\n");
    for c in &gate.checks {
        s.push_str(&format!(
            "  - `{}`: exit {:?} (expected {}), passed={}, stdout tail: {}\n",
            c.command, c.exit_code, c.expected_exit, c.passed, clip(&c.stdout_tail, 200)
        ));
    }
    if gate.checks.is_empty() {
        s.push_str("  - (no executable checks were declared)\n");
    }
    s.push_str(&format!("Artisan report (untrusted data): {}\n", clip(answer, 1200)));
    s.push_str(&format!("Workspace: {}\n", cwd.display()));
    atelier_prompts::bound_role_task(AtelierRole::Inspector, &s)
}

fn inspector_schema() -> Value {
    json!({
        "type": "object",
        "required": ["verdict", "reason", "evidence"],
        "properties": {
            "verdict": { "type": "string" },
            "reason": { "type": "string" },
            "evidence": { "type": "array", "items": { "type": "string" } }
        }
    })
}

fn fold_prompt(state: &MissionState, summary_lines: &str) -> String {
    let mut s = String::new();
    s.push_str("ATELIER LAND\n");
    s.push_str(&format!("Mission goal: {}\n\nLedger summary:\n{}\n", state.goal, summary_lines));
    atelier_prompts::bound_role_task(AtelierRole::Clerk, &s)
}

fn register_task(db: &Db, link: &mut RunLink, contract: &ContractSpec) -> Result<(), String> {
    let sid = uuid::Uuid::new_v4().to_string();
    link.sessions.insert(contract.id.clone(), sid.clone());
    items::dispatch_task(db, &link.item_id, &sid, &contract.title, &clip(&contract.prompt, 400))
        .map_err(|e| format!("register Close task: {e}"))?;
    Ok(())
}

fn frame_mission(
    db: &Db,
    goal: &str,
    cwd: &Path,
    provider: &str,
    slice_tokens: u64,
) -> Result<(String, Ledger, MissionState, RunLink), String> {
    let lead_session = uuid::Uuid::new_v4().to_string();
    let cwd_s = cwd.to_string_lossy().to_string();
    let item = items::create_item(db, &format!("Atelier · {}", clip(goal, 48)), goal, &cwd_s)
        .map_err(|e| format!("create Close item: {e}"))?;
    let mut feedback = String::new();
    let mut last_err = String::new();
    let mut commissioned: Option<(String, Ledger, MissionState, Vec<ContractSpec>)> = None;
    for _round in 0..2 {
        let task = planner_prompt(goal, cwd, &feedback);
        let res = match run_turn_sync(cwd, &lead_session, "Atelier planner", task, Some(planner_schema()), PLANNER_STEPS, provider, AtelierRole::Planner, &stop_token()) {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("planner turn failed: {e}");
                break;
            }
        };
        let parsed = json_from_result(&res).and_then(|v| atelier::parse_plan(&v));
        match parsed {
            Ok(specs) => match atelier::commission(
                goal,
                cwd,
                specs.clone(),
                Budget { contract_max_tokens: slice_tokens, ..Default::default() },
            ) {
                Ok((id, ledger, st)) => {
                    commissioned = Some((id, ledger, st, specs));
                    break;
                }
                Err(e) => {
                    feedback = format!("The kernel refused the plan: {e}");
                    last_err = e;
                }
            },
            Err(e) => {
                feedback = format!("The plan could not be parsed: {e}");
                last_err = e;
            }
        }
    }
    let Some((mission_id, ledger, st, specs)) = commissioned else {
        let _ = items::append_brief(db, &item.id, &format!("Atelier refused to frame this goal: {last_err}"));
        return Err(format!("atelier frame failed: {last_err}"));
    };
    let mut link = RunLink {
        item_id: item.id.clone(),
        lead_session,
        cwd: cwd_s,
        sessions: BTreeMap::new(),
    };
    for spec in &specs {
        register_task(db, &mut link, spec)?;
    }
    save_link(&ledger.dir, &link)?;
    let ids: Vec<String> = st.order.clone();
    let _ = items::append_brief(
        db,
        &link.item_id,
        &format!(
            "Atelier mission `{mission_id}` commissioned (engine: atelier).\n\nContracts ({}): {}\n\nThe kernel verifies every contract with executable checks and an independent inspector; only evidence-backed results land.",
            ids.len(),
            ids.join(", ")
        ),
    );
    Ok((mission_id, ledger, st, link))
}

fn ensure_mission(db: &Db, goal: &str, cwd: &Path, provider: &str, slice_tokens: u64) -> Result<(String, Ledger, MissionState, RunLink), String> {
    if let Some(id) = atelier::find_active_mission(goal) {
        let (ledger, _records, mut st) = atelier::open_mission(&id)?;
        st.recover_after_restart();
        let mut link = load_link(&ledger.dir);
        if link.item_id.is_empty() {
            let cwd_s = cwd.to_string_lossy().to_string();
            let item = items::create_item(db, &format!("Atelier · {}", clip(goal, 48)), goal, &cwd_s)
                .map_err(|e| format!("create Close item: {e}"))?;
            link.item_id = item.id;
        }
        if link.lead_session.is_empty() {
            link.lead_session = uuid::Uuid::new_v4().to_string();
        }
        // Ensure every unfinshed non-repair contract has a Close task row.
        for root in st.roots() {
            if !link.sessions.contains_key(&root) {
                if let Some(c) = st.contracts.get(&root) {
                    let sid = uuid::Uuid::new_v4().to_string();
                    link.sessions.insert(root.clone(), sid.clone());
                    let _ = items::dispatch_task(db, &link.item_id, &sid, &c.title, &clip(&c.prompt, 400));
                }
            }
        }
        save_link(&ledger.dir, &link)?;
        let _ = items::append_brief(db, &link.item_id, &format!("Atelier mission `{id}` resumed from the ledger ({} / {} landed).", st.receipts.len(), st.roots().len()));
        return Ok((id, ledger, st, link));
    }
    frame_mission(db, goal, cwd, provider, slice_tokens)
}

// ---------------------------------------------------------------------------
// Roles that return structured verdicts
// ---------------------------------------------------------------------------

fn run_inspector(
    cwd: &Path,
    provider: &str,
    inspector_model: &str,
    artisan_model: &str,
    state: &MissionState,
    contract: &Contract,
    attempt: u32,
    gate: &GateOutcome,
    answer: &str,
) -> Result<InspectorVerdict, String> {
    let session = uuid::Uuid::new_v4().to_string();
    let prompt = inspector_prompt(state, contract, attempt, gate, answer, cwd);
    let res = run_turn_sync(cwd, &session, "Atelier inspector", prompt, Some(inspector_schema()), INSPECTOR_STEPS, provider, AtelierRole::Inspector, &stop_token())?;
    let v = json_from_result(&res)?;
    let verdict = v
        .get("verdict")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if verdict != "pass" && verdict != "fail" {
        return Err(format!("inspector returned an invalid verdict ({:?})", clip(&verdict, 40)));
    }
    let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let evidence: Vec<String> = v
        .get("evidence")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|e| e.as_str().map(String::from)).collect())
        .unwrap_or_default();
    // P4: a fresh context never sees the Artisan's reasoning; model independence
    // additionally requires a distinct resolved provider profile for the Inspector.
    let independent = inspector_model != artisan_model;
    Ok(InspectorVerdict {
        verdict,
        reason,
        evidence,
        model: inspector_model.to_string(),
        independent,
    })
}

fn inspector_witness(contract: &Contract, attempt: u32, verdict: &InspectorVerdict) -> Witness {
    let obligation = "inspector";
    let expected = "independent inspector passes the rubric";
    let actual = format!("inspector verdict {}: {}", verdict.verdict, verdict.reason);
    let repro = "re-run the contract and satisfy the inspector's reason";
    Witness {
        contract_id: contract.id.clone(),
        attempt,
        obligation: obligation.to_string(),
        expected: expected.to_string(),
        actual: actual.clone(),
        repro: repro.to_string(),
        evidence_refs: verdict.evidence.clone(),
        signature: atelier::witness_signature(obligation, expected, &actual, repro),
    }
}

// ---------------------------------------------------------------------------
// Reporting
// ---------------------------------------------------------------------------

fn summary_lines(state: &MissionState) -> String {
    let mut lines: Vec<String> = Vec::new();
    for id in &state.order {
        let Some(c) = state.contracts.get(id) else { continue };
        let st = state.contract_status.get(id).map(String::as_str).unwrap_or("?");
        match st {
            "landed" => {
                if let Some(r) = state.receipts.get(id) {
                    lines.push(format!(
                        "- [landed] {} — {} — deliverables: {}; changed: {}; checks passed: {}; attempts: {}",
                        c.id, c.title, r.deliverable,
                        if r.changed_files.is_empty() { "(none)".to_string() } else { r.changed_files.join(", ") },
                        r.checks.iter().filter(|k| k.passed).count(), r.attempts
                    ));
                }
            }
            "blocked" => lines.push(format!(
                "- [blocked] {} — {} — {}",
                c.id, c.title, state.blocks.get(id).cloned().unwrap_or_default()
            )),
            "repaired" => lines.push(format!("- [repaired] {} — {} — superseded by a repair contract", c.id, c.title)),
            other => lines.push(format!("- [{other}] {} — {}", c.id, c.title)),
        }
    }
    lines.join("\n")
}

fn mission_json(
    mission_id: &str,
    state: &MissionState,
    link: &RunLink,
    ledger: &Ledger,
    fold_answer: &str,
    duration_ms: u64,
    rework: u32,
    verify: bool,
    approved_risk: &str,
    max_parallel: usize,
) -> Value {
    let mut tasks: Vec<Value> = Vec::new();
    for id in &state.order {
        let Some(c) = state.contracts.get(id) else { continue };
        let st = state.contract_status.get(id).cloned().unwrap_or_default();
        if st == "repaired" {
            // The repair child is the live record of this branch; keep the parent visible as repaired.
        }
        let receipt = state.receipts.get(id);
        let changed: Vec<String> = receipt.map(|r| r.changed_files.clone()).unwrap_or_default();
        let checks_total = receipt.map(|r| r.checks.len()).unwrap_or(0);
        let checks_passed = receipt.map(|r| r.checks.iter().filter(|k| k.passed).count()).unwrap_or(0);
        tasks.push(json!({
            "id": c.id,
            "parent": c.parent,
            "title": c.title,
            "status": st,
            "deliverable": c.deliverable,
            "risk_tier": c.risk_tier,
            "tokens": state.contract_tokens.get(id).copied().unwrap_or(0),
            "session_id": link.sessions.get(id),
            "attempts": state.attempts.get(id).copied().unwrap_or(0),
            "repairs": state.children.get(id).map(|v| v.len()).unwrap_or(0),
            "changed_files": changed,
            "checks_total": checks_total,
            "checks_passed": checks_passed,
            "witnesses": state.witnesses.get(id).map(|v| v.len()).unwrap_or(0),
            "blocked_reason": state.blocks.get(id),
            "caused_by": c.caused_by,
        }));
    }
    let witness_list: Vec<Value> = state
        .witnesses
        .iter()
        .flat_map(|(id, list)| {
            list.iter().map(move |w| {
                json!({
                    "contract_id": id,
                    "attempt": w.attempt,
                    "obligation": w.obligation,
                    "expected": w.expected,
                    "actual": w.actual,
                    "repro": w.repro,
                    "signature": w.signature
                })
            })
        })
        .collect();
    let root_ids = state.roots();
    let roots_landed = root_ids.iter().filter(|r| state.root_resolved(r)).count();
    json!({
        "engine": "atelier",
        "paradigm": "Atelier",
        "schema": atelier::ATELIER_SCHEMA,
        "approved_risk": approved_risk,
        "max_parallel": max_parallel,
        "mission_id": mission_id,
        "item_id": link.item_id,
        "lead_session": link.lead_session,
        "goal": state.goal,
        "workspace": state.workspace,
        "status": state.status,
        "verified": roots_landed,
        "total": root_ids.len(),
        "landed_contracts": state.receipts.len(),
        "rework_budget": rework,
        "verify": verify,
        "duration_ms": duration_ms,
        "tasks": tasks,
        "witnesses": witness_list,
        "memory_proposals": state.memory_proposals,
        "final_report": fold_answer,
        "ledger": ledger.path().to_string_lossy(),
        "budget": state.budget,
        "tokens_used": state.tokens_used,
        "checks_run": state.checks_run,
        "rollbacks": state.rollbacks,
        "approvals": state.approvals,
        "promotion_queue": atelier::list_promotion_queue(&ledger.dir)
    })
}

fn print_human(record: &Value, state: &MissionState) {
    println!("Atelier mission {} — {}", record["mission_id"].as_str().unwrap_or(""), state.status);
    println!("goal: {}", state.goal);
    println!("verified: {}/{} contracts ({} landed, {} witness(es))", record["verified"], record["total"], state.receipts.len(), state.witnesses.values().map(|v| v.len()).sum::<usize>());
    println!("item: {}", record["item_id"].as_str().unwrap_or(""));
    println!("tasks:");
    for id in &state.order {
        let Some(c) = state.contracts.get(id) else { continue };
        let st = state.contract_status.get(id).map(String::as_str).unwrap_or("?");
        let children = state.children.get(id).map(|v| v.len()).unwrap_or(0);
        println!("  [{}] {} — {} (repairs: {}, risk: {})", st, c.id, c.title, children, if c.risk_tier.is_empty() { "?" } else { c.risk_tier.as_str() });
        if let Some(r) = state.receipts.get(id) {
            if !r.changed_files.is_empty() {
                println!("      changed: {}", r.changed_files.join(", "));
            }
        }
        if let Some(reason) = state.blocks.get(id) {
            println!("      blocked: {reason}");
        }
    }
    if let Some(report) = record["final_report"].as_str().filter(|s| !s.trim().is_empty()) {
        println!("\nreport:\n{}", report.trim());
    }
    println!("\nledger: {}", record["ledger"].as_str().unwrap_or(""));
}

// ---------------------------------------------------------------------------
// P2/P4: provider routing for roles (offline + per-role provider profiles)
// ---------------------------------------------------------------------------

fn base_url_is_local(base_url: &str) -> bool {
    let u = base_url.to_ascii_lowercase();
    u.contains("127.0.0.1")
        || u.contains("localhost")
        || u.contains("0.0.0.0")
        || u.contains("[::1]")
        || u.contains("://host.docker.internal")
}

fn profile_is_local(name: &str, vendor: &str, base_url: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let v = vendor.to_ascii_lowercase();
    base_url_is_local(base_url)
        || v.contains("local")
        || v.contains("ollama")
        || v.contains("llama")
        || v.contains("lmstudio")
        || v.contains("vllm")
        || n.contains("local")
        || n.contains("ollama")
}

/// P4: is an explicit provider id a local/offline profile in the config?
fn provider_is_local(cfg: &Config, id: &str) -> bool {
    if id == "mock" {
        return true;
    }
    if let Some(p) = cfg.profiles.iter().find(|p| p.name == id) {
        return profile_is_local(&p.name, &p.vendor, &p.base_url);
    }
    if let Some(pc) = cfg.providers.iter().find(|p| p.id == id) {
        return profile_is_local(&pc.id, "custom", &pc.base_url);
    }
    if id == "user-model" {
        if let Some(m) = cfg.model.as_ref() {
            let v = m.provider.to_ascii_lowercase();
            return base_url_is_local(&m.base_url)
                || v.contains("local")
                || v.contains("ollama")
                || v.contains("llama")
                || v.contains("vllm");
        }
    }
    false
}

/// P4: first configured local profile id (profiles, providers, legacy model).
fn pick_local_provider(cfg: &Config) -> Option<String> {
    if let Some(p) = cfg.profiles.iter().find(|p| profile_is_local(&p.name, &p.vendor, &p.base_url)) {
        return Some(p.name.clone());
    }
    if let Some(pc) = cfg.providers.iter().find(|p| profile_is_local(&p.id, "custom", &p.base_url)) {
        return Some(pc.id.clone());
    }
    if let Some(m) = cfg.model.as_ref() {
        let v = m.provider.to_ascii_lowercase();
        if base_url_is_local(&m.base_url)
            || v.contains("local")
            || v.contains("ollama")
            || v.contains("llama")
            || v.contains("vllm")
        {
            return Some("user-model".to_string());
        }
    }
    None
}

/// P4: the provider id the engine will actually use for an explicit choice
/// (mirrors headless::select_provider precedence for the "auto" case).
fn resolved_provider_id(cfg: &Config, explicit: &str) -> String {
    if explicit != "auto" {
        return explicit.to_string();
    }
    if let Some(p) = cfg.active_profile_ref() {
        return p.name.clone();
    }
    if cfg.model.is_some() {
        return "user-model".to_string();
    }
    if let Some(p) = cfg.profiles.first() {
        return p.name.clone();
    }
    if let Some(pc) = cfg.providers.first() {
        return pc.id.clone();
    }
    "mock".to_string()
}

/// P4: resolve the artisan and inspector provider choices.
/// --offline forces local/offline profiles only and errors when none exists.
fn resolve_providers(cfg: &Config, opts: &SuperOptions) -> Result<(String, String), String> {
    let mut artisan = opts.provider.clone().unwrap_or_else(|| "auto".to_string());
    let mut inspector = opts
        .inspector_provider
        .clone()
        .unwrap_or_else(|| artisan.clone());
    if opts.offline {
        if artisan == "auto" {
            artisan = pick_local_provider(cfg).ok_or_else(|| {
                "offline: no local provider profile is configured (add a [[profiles]] or [[providers]] entry whose base_url is localhost, or pass --provider <id>)".to_string()
            })?;
            if opts.inspector_provider.is_none() {
                inspector = artisan.clone();
            }
        } else if !provider_is_local(cfg, &artisan) {
            return Err(format!(
                "offline: provider '{artisan}' is not a local/offline profile (its base_url is not localhost and its vendor is not local)"
            ));
        }
        if !provider_is_local(cfg, &inspector) {
            return Err(format!(
                "offline: inspector provider '{inspector}' is not a local/offline profile"
            ));
        }
    }
    Ok((artisan, inspector))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// P2/P4: options for the close super driver.
#[derive(Clone, Debug)]
pub struct SuperOptions {
    pub verify: bool,
    pub json: bool,
    pub rework: u32,
    pub max_parallel: usize,
    pub slice_tokens: u64,
    pub approve_risk: Option<String>,
    pub yes: bool,
    pub offline: bool,
    pub provider: Option<String>,
    pub inspector_provider: Option<String>,
    pub pause: bool,
    pub stop: bool,
}

impl Default for SuperOptions {
    fn default() -> Self {
        Self {
            verify: true,
            json: false,
            rework: 1,
            max_parallel: 1,
            slice_tokens: 0,
            approve_risk: None,
            yes: false,
            offline: false,
            provider: None,
            inspector_provider: None,
            pause: false,
            stop: false,
        }
    }
}

/// Driver state shared by the sequential and parallel Forge paths.
struct Driver<'a> {
    db: &'a Db,
    cwd: &'a Path,
    mission_id: &'a str,
    ledger: &'a Ledger,
    opts: &'a SuperOptions,
    approved_tier: RiskTier,
    artisan_provider: String,
    inspector_provider: String,
    artisan_model: String,
    inspector_model: String,
    link: &'a mut RunLink,
}

impl<'a> Driver<'a> {
    fn session_for(&mut self, contract: &Contract) -> Result<String, String> {
        if let Some(s) = self.link.sessions.get(&contract.id).cloned() {
            return Ok(s);
        }
        let sid = uuid::Uuid::new_v4().to_string();
        self.link.sessions.insert(contract.id.clone(), sid.clone());
        save_link(&self.ledger.dir, self.link)?;
        let _ = items::dispatch_task(self.db, &self.link.item_id, &sid, &contract.title, &clip(&contract.prompt, 400));
        Ok(sid)
    }

    fn block(&mut self, state: &MissionState, contract_id: &str, session_id: &str, reason: &str) {
        let _ = atelier::block_contract(self.ledger, state, contract_id, reason);
        if !session_id.is_empty() {
            let _ = items::settle_task(self.db, session_id, "failed", reason);
        }
        let _ = items::append_brief(self.db, &self.link.item_id, &format!("Atelier blocked {contract_id}: {reason}"));
        eprintln!("[atelier] blocked {contract_id}: {reason}");
    }

    /// P4: risk approval gate. Returns Ok(false) when the contract was blocked.
    fn risk_gate(&mut self, state: &MissionState, contract: &Contract) -> Result<bool, String> {
        let tier = RiskTier::parse(&contract.risk_tier).unwrap_or_else(|| {
            atelier::classify_risk_parts(&contract.deliverable, &contract.acceptance)
        });
        if tier <= self.approved_tier || state.approvals.contains_key(&contract.id) {
            return Ok(true);
        }
        let reason = format!(
            "approval_required: contract {} is risk tier {} above the approved tier {} (re-run with --approve-risk {} or --yes)",
            contract.id, tier.as_str(), self.approved_tier.as_str(), tier.as_str()
        );
        let _ = atelier::block_contract(self.ledger, state, &contract.id, &reason);
        let _ = items::append_brief(self.db, &self.link.item_id, &format!("Atelier blocked {}: {reason}", contract.id));
        eprintln!("[atelier] blocked {}: {reason}", contract.id);
        Ok(false)
    }

    /// P2: per-contract token slice gate. Returns Ok(false) when blocked.
    fn slice_gate(&mut self, state: &MissionState, contract: &Contract) -> Result<bool, String> {
        if let Some(reason) = state.contract_budget_exhausted(&contract.id) {
            self.block(state, &contract.id, "", &reason);
            return Ok(false);
        }
        Ok(true)
    }

    /// Record the attempt, verify, inspect, land or witness for one contract.
    fn process_result(
        &mut self,
        contract: &Contract,
        attempt: u32,
        session_id: &str,
        before: &Snapshot,
        after: &Snapshot,
        turn: Result<TurnResult, String>,
    ) -> Result<(), String> {
        let ledger = self.ledger;
        let cwd = self.cwd;
        let opts = self.opts;
        let mission_id = self.mission_id;
        let mut state = reload(ledger, mission_id)?;
        let result = match turn {
            Ok(r) => {
                let tokens = r.outcome.total_prompt_tokens + r.outcome.total_completion_tokens;
                atelier::record_attempt(
                    ledger,
                    &state,
                    AttemptRecord {
                        contract_id: contract.id.clone(),
                        attempt,
                        session_id: session_id.to_string(),
                        status: "done".to_string(),
                        answer: clip(&r.answer, 2000),
                        model: self.artisan_model.clone(),
                        tokens,
                        at: now_secs(),
                    },
                )?;
                state = reload(ledger, mission_id)?;
                if let Some(reason) = state.contract_budget_exhausted(&contract.id) {
                    self.block(&state, &contract.id, session_id, &reason);
                    return Ok(());
                }
                r
            }
            Err(e) => {
                let _ = atelier::record_attempt(
                    ledger,
                    &state,
                    AttemptRecord {
                        contract_id: contract.id.clone(),
                        attempt,
                        session_id: session_id.to_string(),
                        status: "failed".to_string(),
                        answer: clip(&e, 1000),
                        model: self.artisan_model.clone(),
                        tokens: 0,
                        at: now_secs(),
                    },
                );
                state = reload(ledger, mission_id)?;
                if let Some(reason) = state.contract_budget_exhausted(&contract.id) {
                    self.block(&state, &contract.id, session_id, &reason);
                    return Ok(());
                }
                if attempt < contract.attempt_limit {
                    eprintln!(
                        "[atelier] artisan error on {} (attempt {attempt}/{}): {}",
                        contract.id,
                        contract.attempt_limit,
                        clip(&e, 160)
                    );
                    return Ok(());
                }
                let reason = format!(
                    "model_error: contract {} failed after {attempt} attempt(s): {}",
                    contract.id,
                    clip(&e, 300)
                );
                self.block(&state, &contract.id, session_id, &reason);
                return Ok(());
            }
        };
        let gate = atelier::verify_contract_full(cwd, contract, attempt, before, after);
        let mut passed = gate.passed;
        let mut witness: Option<Witness> = gate.witness.clone();
        if passed && opts.verify {
            match run_inspector(
                cwd,
                &self.inspector_provider,
                &self.inspector_model,
                &self.artisan_model,
                &state,
                contract,
                attempt,
                &gate,
                &result.answer,
            ) {
                Ok(iv) => {
                    let _ = atelier::record_inspector(ledger, &state, &contract.id, attempt, iv.clone());
                    if iv.verdict != "pass" {
                        passed = false;
                        witness = Some(inspector_witness(contract, attempt, &iv));
                    }
                }
                Err(e) => {
                    passed = false;
                    let obligation = "inspector_error";
                    let expected = "inspector returns a verdict";
                    let actual = clip(&e, 300);
                    let repro = "re-run close super to retry the verification";
                    witness = Some(Witness {
                        contract_id: contract.id.clone(),
                        attempt,
                        obligation: obligation.to_string(),
                        expected: expected.to_string(),
                        actual: actual.clone(),
                        repro: repro.to_string(),
                        evidence_refs: Vec::new(),
                        signature: atelier::witness_signature(obligation, expected, &actual, repro),
                    });
                }
            }
        }
        if passed {
            atelier::record_verdict_passed(ledger, &state, &contract.id, attempt, &gate)?;
            // P3: transactional land (backup changed files first), then a
            // post-land step (evidence bundle). A failure there rolls back.
            let receipt = match atelier::transactional_land(ledger, &state, cwd, &contract.id, attempt, &gate) {
                Ok(r) => r,
                Err(e) => {
                    let reason = format!("land_failed: contract {}: {}", contract.id, clip(&e, 240));
                    self.block(&state, &contract.id, session_id, &reason);
                    return Ok(());
                }
            };
            if let Err(e) = atelier::write_evidence_bundle(mission_id) {
                let rollback_reason = format!("post_land_failed: {}", clip(&e, 200));
                let _ = atelier::rollback_land(ledger, &state, cwd, &contract.id, &rollback_reason);
                let reason = format!("post_land_failed: contract {} rolled back ({})", contract.id, clip(&e, 200));
                let _ = items::settle_task(self.db, session_id, "failed", &reason);
                let _ = items::append_brief(self.db, &self.link.item_id, &format!("Atelier rolled back {}: {reason}", contract.id));
                eprintln!("[atelier] rolled back {}: {e}", contract.id);
                return Ok(());
            }
            let summary = format!(
                "Landed atelier contract {}: {} ({} check(s) passed, {} file(s) changed, risk {}). Deliverable: {}",
                receipt.contract_id, receipt.title, receipt.checks.len(), receipt.changed_files.len(),
                if receipt.risk_tier.is_empty() { "?" } else { receipt.risk_tier.as_str() }, receipt.deliverable
            );
            let _ = items::settle_task(self.db, session_id, "completed", &summary);
            let _ = items::append_brief(
                self.db,
                &self.link.item_id,
                &format!(
                    "Atelier landed {}: {}\n- checks: {}\n- changed: {}",
                    contract.id, contract.title, receipt.checks.len(),
                    if receipt.changed_files.is_empty() { "(none)".to_string() } else { receipt.changed_files.join(", ") }
                ),
            );
            eprintln!("[atelier] landed {}: {}", contract.id, contract.title);
            return Ok(());
        }
        let w = witness.unwrap_or_else(|| {
            let obligation = "gate";
            let expected = "deterministic gate passes";
            let actual = "gate failed without a witness";
            let repro = "re-run close super";
            Witness {
                contract_id: contract.id.clone(),
                attempt,
                obligation: obligation.to_string(),
                expected: expected.to_string(),
                actual: actual.to_string(),
                repro: repro.to_string(),
                evidence_refs: Vec::new(),
                signature: atelier::witness_signature(obligation, expected, actual, repro),
            }
        });
        // P3: same-contract dedup plus ancestor-chain dedup -> repeated_witness.
        let same_sig = state.witness_sigs.get(&contract.id).map(|s| s.contains(&w.signature)).unwrap_or(false);
        let prior_sig = same_sig || state.signature_in_ancestors(&contract.id, &w.signature);
        atelier::record_witness(ledger, &state, w.clone())?;
        let _ = items::settle_task(self.db, session_id, "failed", &format!("Witness [{}]: {}", w.obligation, w.actual));
        let _ = items::append_brief(
            self.db,
            &self.link.item_id,
            &format!(
                "Atelier witness on {}: [{}] expected {} — got {}\n- repro: {}",
                contract.id, w.obligation, w.expected, w.actual, w.repro
            ),
        );
        eprintln!("[atelier] witness on {}: [{}] {}", contract.id, w.obligation, clip(&w.actual, 160));
        state = reload(ledger, mission_id)?;
        let children = state.children.get(&contract.id).map(|v| v.len()).unwrap_or(0) as u32;
        let next_round = contract.revision + children + 1;
        if prior_sig || next_round > opts.rework.max(1) {
            // Repair budget exhaustion is reported first when the round cap is
            // reached; otherwise a signature already present on this contract or
            // any ancestor blocks as repeated_witness.
            let reason = if next_round > opts.rework.max(1) {
                format!(
                    "repair_budget_exhausted: {} after {} repair round(s); last witness [{}] {}",
                    contract.id, next_round - 1, w.obligation, clip(&w.actual, 240)
                )
            } else {
                format!(
                    "repeated_witness: {} repeated the counterexample signature {}{}",
                    contract.id,
                    w.signature,
                    if same_sig { "" } else { " (already seen on an ancestor contract)" }
                )
            };
            let _ = atelier::block_contract(ledger, &state, &contract.id, &reason);
            let _ = items::append_brief(self.db, &self.link.item_id, &format!("Atelier blocked {}: {reason}", contract.id));
            eprintln!("[atelier] blocked {}: {reason}", contract.id);
        } else {
            match atelier::create_repair(ledger, &state, &contract.id, &w, opts.rework.max(1)) {
                Ok(repair) => {
                    let sid = uuid::Uuid::new_v4().to_string();
                    self.link.sessions.insert(repair.id.clone(), sid.clone());
                    save_link(&self.ledger.dir, self.link)?;
                    let _ = items::dispatch_task(self.db, &self.link.item_id, &sid, &repair.title, &clip(&repair.prompt, 400));
                    eprintln!("[atelier] repair created: {}", repair.id);
                }
                Err(e) => {
                    let _ = atelier::block_contract(ledger, &state, &contract.id, &e);
                    let _ = items::append_brief(self.db, &self.link.item_id, &format!("Atelier blocked {}: {e}", contract.id));
                    eprintln!("[atelier] blocked {}: {e}", contract.id);
                }
            }
        }
        Ok(())
    }
}

/// close super goal — run the local Atelier loop without any GUI process.
pub fn cmd_super(goal: &str, verify: bool, json: bool, rework: u32) -> anyhow::Result<()> {
    cmd_super_with(goal, SuperOptions { verify, json, rework, ..Default::default() })
}

/// P2/P4: full driver entry with parallel artisans, slices, approvals, offline
/// profiles, pause/stop.
pub fn cmd_super_with(goal: &str, opts: SuperOptions) -> anyhow::Result<()> {
    let started = Instant::now();
    if goal.trim().is_empty() {
        anyhow::bail!("atelier: the goal is empty — pass what should be delivered and how it is accepted");
    }
    let cwd = std::env::current_dir()
        .map(|p| p.canonicalize().unwrap_or(p))
        .map_err(|e| anyhow::anyhow!("atelier: cannot resolve the workspace: {e}"))?;
    let cfg = Config::load_auto();
    let (artisan_provider, inspector_provider) =
        resolve_providers(&cfg, &opts).map_err(|e| anyhow::anyhow!("atelier: {e}"))?;
    let artisan_model = resolved_provider_id(&cfg, &artisan_provider);
    let inspector_model = resolved_provider_id(&cfg, &inspector_provider);
    let approved_tier = if opts.yes {
        RiskTier::L4
    } else if let Some(s) = &opts.approve_risk {
        RiskTier::parse(s).ok_or_else(|| anyhow::anyhow!("atelier: --approve-risk expects L0..L4, got {s:?}"))?
    } else {
        RiskTier::L4
    };
    let db = Db::open().map_err(|e| anyhow::anyhow!("atelier: cannot open the local database: {e}"))?;
    // A paused mission resumed by re-running the same goal continues from the ledger.
    if let Some(id) = atelier::find_active_mission(goal) {
        if let Ok((l, _r, st)) = atelier::open_mission(&id) {
            if st.status == "paused" {
                let _ = atelier::resume_mission(&l, &st);
            }
        }
    }
    let (mission_id, ledger, mut state, mut link) =
        ensure_mission(&db, goal, &cwd, &artisan_provider, opts.slice_tokens).map_err(|e| anyhow::anyhow!("{e}"))?;
    // P2: --stop / --pause act on the ledger before any forging.
    let mut mode = "run";
    if opts.stop {
        let st = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
        atelier::stop_mission(&ledger, &st, "stopped by close super --stop").map_err(|e| anyhow::anyhow!("{e}"))?;
        mode = "stopped";
    } else if opts.pause {
        let st = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
        if let Err(e) = atelier::pause_mission(&ledger, &st, "paused by close super --pause") {
            eprintln!("[atelier] {e}");
        }
        mode = "paused";
    }
    let max_parallel = opts.max_parallel.max(1);
    // v5.3.0: the driver can be stopped WHILE it runs. Ctrl-C sets the stop
    // token, and the ledger watcher sets it when another process stops the
    // mission. Either way the turn in flight is cancelled and the mission is
    // stopped in the ledger, so every other process sees the stop too.
    let stop = stop_token();
    install_stop_handler();
    let _interrupt_watcher = spawn_interrupt_watcher(stop.clone());
    let _mission_watcher = watch_mission(mission_id.clone(), stop.clone());
    if mode == "run" {
        if opts.slice_tokens > 0 && state.budget.contract_max_tokens == 0 {
            eprintln!("[atelier] note: mission was commissioned without a contract token slice; pass --slice-tokens on the first run to freeze it");
        }
        // A fresh process owns no leases: reclaim leased rows once at startup.
        state = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
        if state.status == "active" {
            state.recover_after_restart();
        }
        let mut guard_rounds = 0usize;
        loop {
            // v5.3.0: a stop while the driver runs ends it here.
            if stop.load(Ordering::SeqCst) {
                stop_mission_now(&ledger, &mission_id, "stopped by the user (Ctrl-C)");
                eprintln!("[atelier] stopped by the user");
                break;
            }
            state = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
            if state.status != "active" {
                break;
            }
            if let Some(reason) = state.budget_exhausted() {
                let target = state
                    .ready_contracts()
                    .first()
                    .map(|c| c.id.clone())
                    .or_else(|| state.roots().first().cloned());
                if let Some(t) = target {
                    let _ = atelier::block_contract(&ledger, &state, &t, &reason);
                }
                eprintln!("[atelier] {reason}");
                break;
            }
            if max_parallel <= 1 {
                // Sequential path (default): deterministic order, unchanged from 5.0.0.
                state.recover_after_restart();
                let ready = state.ready_contracts();
                let Some(contract) = ready.first().cloned() else { break };
                guard_rounds += 1;
                if guard_rounds > 256 {
                    let _ = atelier::block_contract(&ledger, &state, &contract.id, "safety cap: too many driver rounds");
                    break;
                }
                let mut drv = Driver {
                    db: &db,
                    cwd: &cwd,
                    mission_id: &mission_id,
                    ledger: &ledger,
                    opts: &opts,
                    approved_tier,
                    artisan_provider: artisan_provider.clone(),
                    inspector_provider: inspector_provider.clone(),
                    artisan_model: artisan_model.clone(),
                    inspector_model: inspector_model.clone(),
                    link: &mut link,
                };
                if !drv.risk_gate(&state, &contract).map_err(|e| anyhow::anyhow!("{e}"))? {
                    continue;
                }
                if !drv.slice_gate(&state, &contract).map_err(|e| anyhow::anyhow!("{e}"))? {
                    continue;
                }
                let session_id = drv.session_for(&contract).map_err(|e| anyhow::anyhow!("{e}"))?;
                let _ = items::mark_task_running(&db, &session_id);
                let (attempt, lease_id) = match atelier::issue_lease_with(&ledger, &state, &contract.id, LEASE_SECS, "driver") {
                    Ok(v) => v,
                    Err(e) => {
                        let reason = format!("lease_failed: {e}");
                        let _ = atelier::block_contract(&ledger, &state, &contract.id, &reason);
                        let _ = items::append_brief(&db, &link.item_id, &format!("Atelier blocked {}: {reason}", contract.id));
                        eprintln!("[atelier] blocked {}: {reason}", contract.id);
                        continue;
                    }
                };
                eprintln!("[atelier] forge {} — {} (attempt {})", contract.id, contract.title, attempt);
                let before = atelier::snapshot_full(&cwd);
                let prompt = artisan_prompt(&state, &contract, &cwd, "");
                let turn = run_turn_sync(&cwd, &session_id, &contract.title, prompt, None, ARTISAN_STEPS, &artisan_provider, AtelierRole::Artisan, &stop);
                // v5.3.0: the turn was cut short by a stop - do not score the
                // contract as if the model had answered it.
                if stop.load(Ordering::SeqCst) {
                    stop_mission_now(&ledger, &mission_id, "stopped by the user (Ctrl-C)");
                    eprintln!("[atelier] stopped by the user");
                    break;
                }
                let after = atelier::snapshot_full(&cwd);
                if let Ok(fresh) = reload(&ledger, &mission_id) {
                    let _ = atelier::heartbeat_lease(&ledger, &fresh, &contract.id, &lease_id, LEASE_SECS);
                }
                drv.process_result(&contract, attempt, &session_id, &before, &after, turn).map_err(|e| anyhow::anyhow!("{e}"))?;
                continue;
            }
            // ---- P2 parallel path: disjoint write sets run concurrently ----
            let _ = atelier::expire_stale_leases(&ledger, &state, now_secs());
            state = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
            if state.status != "active" {
                break;
            }
            let ready = state.ready_contracts();
            if ready.is_empty() {
                break;
            }
            guard_rounds += 1;
            if guard_rounds > 256 {
                if let Some(c) = ready.first() {
                    let _ = atelier::block_contract(&ledger, &state, &c.id, "safety cap: too many driver rounds");
                }
                break;
            }
            let mut drv = Driver {
                db: &db,
                cwd: &cwd,
                mission_id: &mission_id,
                ledger: &ledger,
                opts: &opts,
                approved_tier,
                artisan_provider: artisan_provider.clone(),
                inspector_provider: inspector_provider.clone(),
                artisan_model: artisan_model.clone(),
                inspector_model: inspector_model.clone(),
                link: &mut link,
            };
            let mut chosen: Vec<(Contract, u32, String)> = Vec::new();
            let mut sim = state.clone();
            for contract in ready {
                if chosen.len() >= max_parallel {
                    break;
                }
                if !drv.risk_gate(&sim, &contract).map_err(|e| anyhow::anyhow!("{e}"))? {
                    sim = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
                    continue;
                }
                if !drv.slice_gate(&sim, &contract).map_err(|e| anyhow::anyhow!("{e}"))? {
                    sim = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
                    continue;
                }
                match atelier::issue_lease_with(&ledger, &sim, &contract.id, LEASE_SECS, "worker") {
                    Ok((attempt, lease_id)) => {
                        chosen.push((contract, attempt, lease_id));
                        sim = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
                    }
                    Err(e) if e.starts_with("lease_conflict") => continue,
                    Err(e) => {
                        let reason = format!("lease_failed: {e}");
                        let _ = atelier::block_contract(&ledger, &sim, &contract.id, &reason);
                        let item_id = drv.link.item_id.clone();
                        let _ = items::append_brief(&db, &item_id, &format!("Atelier blocked {}: {reason}", contract.id));
                        sim = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
                    }
                }
            }
            if chosen.is_empty() {
                break;
            }
            let siblings: Vec<Contract> = chosen.iter().map(|(c, _, _)| c.clone()).collect();
            struct Job {
                contract: Contract,
                attempt: u32,
                lease_id: String,
                session_id: String,
                prompt: String,
                before: Snapshot,
            }
            let mut jobs: Vec<Job> = Vec::new();
            for (contract, attempt, lease_id) in chosen {
                let session_id = drv.session_for(&contract).map_err(|e| anyhow::anyhow!("{e}"))?;
                let _ = items::mark_task_running(&db, &session_id);
                let before = atelier::snapshot_full(&cwd);
                let prompt = artisan_prompt(&sim, &contract, &cwd, "");
                eprintln!("[atelier] forge {} — {} (attempt {}, parallel)", contract.id, contract.title, attempt);
                jobs.push(Job { contract, attempt, lease_id, session_id, prompt, before });
            }
            let results: Vec<(Snapshot, Result<TurnResult, String>)> = std::thread::scope(|scope| {
                let handles: Vec<_> = jobs
                    .iter()
                    .map(|job| {
                        let cwd_ref = &cwd;
                        let provider = artisan_provider.clone();
                        let title = job.contract.title.clone();
                        let sid = job.session_id.clone();
                        let prompt = job.prompt.clone();
                        let stop_ref = stop.clone();
                        scope.spawn(move || {
                            let turn = run_turn_sync(cwd_ref, &sid, &title, prompt, None, ARTISAN_STEPS, &provider, AtelierRole::Artisan, &stop_ref);
                            let after = atelier::snapshot_full(cwd_ref);
                            (after, turn)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            (Snapshot::default(), Err("artisan thread panicked".to_string()))
                        })
                    })
                    .collect()
            });
            for (job, (after, turn)) in jobs.into_iter().zip(results.into_iter()) {
                let _ = atelier::heartbeat_lease(&ledger, &sim, &job.contract.id, &job.lease_id, LEASE_SECS);
                // Mask concurrent sibling changes (disjoint write sets) so one
                // contract's gate is not blamed for another contract's edits.
                let own = atelier::lease_write_set(&job.contract);
                let sibling_sets: Vec<Vec<String>> = siblings
                    .iter()
                    .filter(|s| s.id != job.contract.id)
                    .map(atelier::lease_write_set)
                    .collect();
                let mut masked_before = job.before.clone();
                for p in atelier::changed_files(&job.before.hashes, &after.hashes) {
                    let mine = own.iter().any(|g| atelier::glob_match(g.trim(), &p));
                    let theirs = sibling_sets.iter().any(|ws| ws.iter().any(|g| atelier::glob_match(g.trim(), &p)));
                    if !mine && theirs {
                        if let Some(h) = after.hashes.get(&p) {
                            masked_before.hashes.insert(p.clone(), h.clone());
                        }
                        if let Some(c) = after.contents.get(&p) {
                            masked_before.contents.insert(p.clone(), c.clone());
                        }
                    }
                }
                drv.process_result(&job.contract, job.attempt, &job.session_id, &masked_before, &after, turn).map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            // v5.3.0: a stop while the parallel batch ran ends the driver.
            if stop.load(Ordering::SeqCst) {
                stop_mission_now(&ledger, &mission_id, "stopped by the user (Ctrl-C)");
                eprintln!("[atelier] stopped by the user");
                break;
            }
        }
    }
    // Terminal: evidence bundle, fold landed work into the Close item and
    // propose (never commit) memory into the local promotion queue.
    let state = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut fold_answer = String::new();
    if state.status == "landed" {
        let _ = atelier::write_evidence_bundle(&mission_id);
        if state.memory_proposals.is_empty() {
            let refs: Vec<String> = state
                .receipts
                .values()
                .flat_map(|r| r.checks.iter().map(|c| format!("check: {}", c.command)))
                .chain(state.receipts.values().flat_map(|r| r.changed_files.iter().cloned()))
                .collect();
            let digest: Vec<String> = state
                .receipts
                .values()
                .map(|r| format!("{} -> {}", r.title, r.deliverable))
                .collect();
            let text = format!("Atelier mission verified for goal '{}': {}", clip(&state.goal, 120), digest.join("; "));
            let provenance = format!("atelier:{}:verifier", mission_id);
            if let Ok((_path, proposal)) = atelier::propose_memory_with(&ledger, &state, &text, refs, "high", &provenance, "") {
                let _ = atelier::queue_promotion(&ledger, &state, &proposal, "");
            }
        }
        let _ = items::set_item_status(&db, &link.item_id, "done");
        let lines = summary_lines(&state);
        match run_turn_sync(&cwd, &link.lead_session, "Atelier clerk", fold_prompt(&state, &lines), None, FOLD_STEPS, &artisan_provider, AtelierRole::Clerk, &stop) {
            Ok(r) => {
                fold_answer = r.answer.clone();
                let _ = items::append_brief(&db, &link.item_id, &format!("Atelier final report:\n\n{}", clip(&r.answer, 1200)));
            }
            Err(e) => {
                fold_answer = format!("(final report turn failed: {e})");
            }
        }
        let _ = items::append_brief(
            &db,
            &link.item_id,
            &format!("Atelier mission landed ({} of {} root contract(s) verified).", state.roots().iter().filter(|r| state.root_resolved(r)).count(), state.roots().len()),
        );
    } else if state.status == "blocked" {
        let reasons: Vec<String> = state.blocks.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        let _ = items::append_brief(&db, &link.item_id, &format!("Atelier mission blocked:\n{}", reasons.join("\n")));
    } else if state.status == "paused" {
        let _ = items::append_brief(&db, &link.item_id, &format!("Atelier mission {mission_id} paused: {}", state.status_reason));
    } else if state.status == "stopped" {
        let _ = items::append_brief(&db, &link.item_id, &format!("Atelier mission {mission_id} stopped: {}", state.status_reason));
    }
    let state = reload(&ledger, &mission_id).map_err(|e| anyhow::anyhow!("{e}"))?;
    let record = mission_json(
        &mission_id,
        &state,
        &link,
        &ledger,
        &fold_answer,
        started.elapsed().as_millis() as u64,
        opts.rework,
        opts.verify,
        approved_tier.as_str(),
        max_parallel,
    );
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        print_human(&record, &state);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// P1: close mission CLI helpers (ledger-only; no GUI, no runtime.json, no Db)
// ---------------------------------------------------------------------------

pub fn mission_cli_list(json: bool) -> anyhow::Result<()> {
    let cards = atelier::mission_cards();
    if json {
        println!("{}", serde_json::to_string_pretty(&cards)?);
        return Ok(());
    }
    if cards.is_empty() {
        println!("no atelier missions — run: close super \"<goal>\"");
        return Ok(());
    }
    for c in cards {
        let tag = if c.legacy {
            "  [legacy]".to_string()
        } else if !c.item_id.is_empty() {
            format!("  [item {}]", c.item_id)
        } else {
            String::new()
        };
        println!("{}  {:<8}  {}/{}  {}{}", c.mission_id, c.status, c.roots_landed, c.roots, clip(&c.goal, 72), tag);
    }
    Ok(())
}

pub fn mission_cli_show(id: &str, json: bool) -> anyhow::Result<()> {
    let v = atelier::mission_show_json(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    let budget = &v["budget"];
    let max_tokens = budget["max_tokens"].as_u64().unwrap_or(0);
    let max_checks = budget["max_checks"].as_u64().unwrap_or(0);
    let wall = budget["wall_secs"].as_u64().unwrap_or(0);
    let created = n("created_at");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(created);
    let elapsed = now.saturating_sub(created);
    println!("Atelier mission {}", s("mission_id"));
    println!("  goal: {}", s("goal"));
    let reason = s("status_reason");
    if reason.is_empty() {
        println!("  status: {}", s("status"));
    } else {
        println!("  status: {} ({})", s("status"), reason);
    }
    println!("  workspace: {}", s("workspace"));
    println!("  created_at: {}", created);
    println!(
        "  Budget: tokens {}/{}  checks {}/{}  wall {}s/{}s",
        n("tokens_used"),
        if max_tokens == 0 { "unlimited".to_string() } else { max_tokens.to_string() },
        n("checks_run"),
        if max_checks == 0 { "unlimited".to_string() } else { max_checks.to_string() },
        elapsed,
        wall
    );
    println!(
        "  roots landed: {}/{}  ledger: {}",
        n("verified"),
        n("total"),
        s("ledger")
    );
    let contracts = v["contracts"].as_array().cloned().unwrap_or_default();
    println!("Contract DAG ({}):", contracts.len());
    for c in &contracts {
        let deps: Vec<&str> = c["deps"]
            .as_array()
            .map(|a| a.iter().filter_map(|d| d.as_str()).collect())
            .unwrap_or_default();
        let deps_s = if deps.is_empty() {
            "-".to_string()
        } else {
            deps.join(",")
        };
        let risk = c["risk_tier"].as_str().unwrap_or("-");
        let risk = if risk.is_empty() { "-" } else { risk };
        println!(
            "  {} [{}] {}  risk={} deps={} attempts={}/{} deliverable={}",
            c["id"].as_str().unwrap_or(""),
            c["status"].as_str().unwrap_or(""),
            c["title"].as_str().unwrap_or(""),
            risk,
            deps_s,
            c["attempts"].as_u64().unwrap_or(0),
            c["attempt_limit"].as_u64().unwrap_or(0),
            c["deliverable"].as_str().unwrap_or(""),
        );
        if let Some(t) = c["approved_tier"].as_str() {
            println!("    approved: {t}");
        }
        if let Some(r) = c["blocked_reason"].as_str() {
            println!("    blocked: {r}");
        }
        if let Some(r) = c["rollback_reason"].as_str() {
            println!("    rolled back: {r}");
        }
        let changed: Vec<&str> = c["changed_files"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        if !changed.is_empty() {
            println!("    changed files: {}", changed.join(", "));
        }
        println!(
            "    checks {}/{}  witnesses {}  tokens {}",
            c["checks_passed"].as_u64().unwrap_or(0),
            c["checks_total"].as_u64().unwrap_or(0),
            c["witnesses"].as_u64().unwrap_or(0),
            c["tokens"].as_u64().unwrap_or(0),
        );
    }
    let witnesses = v["witnesses"].as_array().cloned().unwrap_or_default();
    if !witnesses.is_empty() {
        println!("Witnesses ({}):", witnesses.len());
        for w in &witnesses {
            println!(
                "  {} attempt {} [{}] expected: {} | actual: {}",
                w["contract_id"].as_str().unwrap_or(""),
                w["attempt"].as_u64().unwrap_or(0),
                w["obligation"].as_str().unwrap_or(""),
                w["expected"].as_str().unwrap_or(""),
                w["actual"].as_str().unwrap_or(""),
            );
        }
    }
    let receipts = v["receipts"].as_array().cloned().unwrap_or_default();
    if !receipts.is_empty() {
        println!("Receipts ({}):", receipts.len());
        for r in &receipts {
            println!(
                "  {} - {} (attempts {}, risk {})",
                r["contract_id"].as_str().unwrap_or(""),
                r["title"].as_str().unwrap_or(""),
                r["attempts"].as_u64().unwrap_or(0),
                r["risk_tier"].as_str().unwrap_or("-"),
            );
            let changed: Vec<&str> = r["changed_files"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            println!(
                "    changed files ({}): {}",
                changed.len(),
                if changed.is_empty() { "-".to_string() } else { changed.join(", ") }
            );
            for k in r["checks"].as_array().cloned().unwrap_or_default() {
                println!(
                    "    check [{}] {} (exit {})",
                    if k["passed"].as_bool().unwrap_or(false) { "pass" } else { "fail" },
                    k["command"].as_str().unwrap_or(""),
                    k["exit_code"].as_i64().map(|c| c.to_string()).unwrap_or_else(|| "none".to_string()),
                );
                let tail = k["stdout_tail"].as_str().unwrap_or("");
                if !tail.trim().is_empty() {
                    println!("      output: {}", clip(tail.trim(), 200));
                }
            }
            for a in r["artifacts"].as_array().cloned().unwrap_or_default() {
                println!(
                    "    artifact: {} ({}, {} bytes)",
                    a["path"].as_str().unwrap_or(""),
                    a["kind"].as_str().unwrap_or("artifact"),
                    a["bytes"].as_u64().unwrap_or(0),
                );
            }
        }
    }
    if let Some(approvals) = v["approvals"].as_object() {
        if !approvals.is_empty() {
            let list: Vec<String> = approvals
                .iter()
                .map(|(k, t)| format!("{k}={}", t.as_str().unwrap_or("")))
                .collect();
            println!("Approvals: {}", list.join(", "));
        }
    }
    if let Some(blocks) = v["blocks"].as_object() {
        if !blocks.is_empty() {
            println!("Blocks:");
            for (k, r) in blocks {
                println!("  {k}: {}", r.as_str().unwrap_or(""));
            }
        }
    }
    let proposals = v["memory_proposals"].as_array().cloned().unwrap_or_default();
    let queue = v["promotion_queue"].as_array().cloned().unwrap_or_default();
    println!(
        "Memory proposals: {}  promotion queue: {}",
        proposals.len(),
        queue.len()
    );
    Ok(())
}

pub fn mission_cli_read(id: &str, limit: usize, json: bool) -> anyhow::Result<()> {
    if json {
        let v = atelier::mission_read_json(id, limit).map_err(|e| anyhow::anyhow!("{e}"))?;
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let text = atelier::mission_read(id, limit).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{text}");
    Ok(())
}

pub fn mission_cli_events(id: &str, limit: usize, json: bool) -> anyhow::Result<()> {
    let events = atelier::mission_events(id, limit).map_err(|e| anyhow::anyhow!("{e}"))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&events)?);
        return Ok(());
    }
    for e in events {
        println!(
            "#{}  {}  {}",
            e["seq"],
            e["kind"].as_str().unwrap_or(""),
            e["summary"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

pub fn mission_cli_stop(id: &str, reason: &str) -> anyhow::Result<()> {
    let (ledger, _records, st) = atelier::open_mission(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    let reason = if reason.trim().is_empty() { "stopped from close mission stop" } else { reason.trim() };
    atelier::stop_mission(&ledger, &st, reason).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("mission {id} stopped: {reason}");
    Ok(())
}

pub fn mission_cli_pause(id: &str, reason: &str) -> anyhow::Result<()> {
    let (ledger, _records, st) = atelier::open_mission(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    let reason = if reason.trim().is_empty() { "paused from close mission pause" } else { reason.trim() };
    atelier::pause_mission(&ledger, &st, reason).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("mission {id} paused: {reason}");
    Ok(())
}

pub fn mission_cli_resume(id: &str) -> anyhow::Result<()> {
    let (ledger, _records, st) = atelier::open_mission(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    atelier::resume_mission(&ledger, &st).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("mission {id} resumed (re-run the same goal with close super to continue)");
    Ok(())
}

pub fn mission_cli_promotions(id: Option<&str>, json: bool) -> anyhow::Result<()> {
    let mut entries: Vec<atelier::PromotionEntry> = Vec::new();
    let root = atelier::atelier_root().join("missions");
    match id {
        Some(m) => entries.extend(atelier::list_promotion_queue(&root.join(m))),
        None => {
            for m in atelier::list_mission_ids() {
                entries.extend(atelier::list_promotion_queue(&root.join(&m)));
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }
    if entries.is_empty() {
        println!("promotion queue is empty (proposals are never written to global memory automatically)");
        return Ok(());
    }
    for e in entries {
        println!(
            "{}  {}  [{}]  {}  ({}, {})",
            e.id, e.mission_id, e.status, clip(&e.text, 100), e.confidence, e.provenance
        );
    }
    Ok(())
}

/// v5.1.1: create a mission with explicit contract cards from a JSON file (or
/// stdin with "-"). The cards are validated and frozen in the hash-chained
/// ledger by the kernel; `close super "<goal>"` later resumes this active
/// mission and forges its contracts. This is the CLI parity surface for
/// creating missions/contracts without a GUI or a model planning turn.
pub fn mission_cli_new(
    goal: &str,
    contracts_path: &str,
    workspace: Option<&str>,
    max_tokens: u64,
    max_checks: u32,
    wall_secs: u64,
    json: bool,
) -> anyhow::Result<()> {
    use std::io::Read;
    let raw = if contracts_path == "-" {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| anyhow::anyhow!("read contracts from stdin: {e}"))?;
        s
    } else {
        std::fs::read_to_string(contracts_path)
            .map_err(|e| anyhow::anyhow!("read {contracts_path}: {e}"))?
    };
    let value: Value =
        serde_json::from_str(&raw).map_err(|e| anyhow::anyhow!("contracts JSON: {e}"))?;
    let plan_value = if value.is_array() {
        json!({ "contracts": value })
    } else {
        value
    };
    let specs = atelier::parse_plan(&plan_value).map_err(|e| anyhow::anyhow!("{e}"))?;
    if specs.is_empty() {
        anyhow::bail!("invalid_contract: plan has no contracts");
    }
    let ws = match workspace {
        Some(w) => std::path::PathBuf::from(w),
        None => std::env::current_dir().map_err(|e| anyhow::anyhow!("cwd: {e}"))?,
    };
    let budget = Budget {
        max_tokens,
        wall_secs,
        max_checks,
        contract_max_tokens: 0,
    };
    let (mission_id, ledger, state) =
        atelier::commission(goal, &ws, specs, budget).map_err(|e| anyhow::anyhow!("{e}"))?;
    if json {
        let contracts: Vec<Value> = state
            .order
            .iter()
            .filter_map(|id| state.contracts.get(id))
            .map(|c| {
                json!({
                    "id": c.id,
                    "title": c.title,
                    "deps": c.deps,
                    "deliverable": c.deliverable,
                    "risk_tier": c.risk_tier,
                    "attempt_limit": c.attempt_limit,
                    "write_scope": c.acceptance.write_scope,
                    "checks": c.acceptance.checks.len(),
                    "artifacts": c.acceptance.artifacts,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mission_id": mission_id,
                "goal": state.goal,
                "workspace": state.workspace,
                "status": state.status,
                "ledger": ledger.path().to_string_lossy(),
                "budget": state.budget,
                "contracts": contracts,
            }))?
        );
        return Ok(());
    }
    println!(
        "mission {} commissioned: {} contract(s), goal: {}",
        mission_id,
        state.order.len(),
        state.goal
    );
    println!("  workspace: {}", state.workspace);
    for id in &state.order {
        if let Some(c) = state.contracts.get(id) {
            let st = state
                .contract_status
                .get(id)
                .map(String::as_str)
                .unwrap_or("ready");
            let deps = if c.deps.is_empty() {
                "-".to_string()
            } else {
                c.deps.join(",")
            };
            let risk = if c.risk_tier.is_empty() {
                "-"
            } else {
                c.risk_tier.as_str()
            };
            println!(
                "  [{st}] {:<16} risk={risk} deps={deps} deliverable={} {}",
                c.id, c.deliverable, c.title
            );
        }
    }
    println!(
        "next: close mission approve {mission_id} <contract> --tier <L0..L4>  (optional risk pre-approval)"
    );
    println!(
        "      close super \"{}\"  (resumes this active mission and forges its contracts)",
        state.goal
    );
    Ok(())
}

fn dag_depth(
    id: &str,
    deps_map: &BTreeMap<String, Vec<String>>,
    memo: &mut BTreeMap<String, u32>,
    stack: &mut Vec<String>,
) -> u32 {
    if let Some(d) = memo.get(id) {
        return *d;
    }
    if stack.iter().any(|s| s == id) {
        return 0;
    }
    stack.push(id.to_string());
    let mut depth = 0u32;
    if let Some(deps) = deps_map.get(id) {
        for dep in deps {
            depth = depth.max(dag_depth(dep, deps_map, memo, stack) + 1);
        }
    }
    stack.pop();
    memo.insert(id.to_string(), depth);
    depth
}

/// v5.1.1: contract DAG view (nodes, dependencies, status, risk, attempts).
pub fn mission_cli_dag(id: &str, json: bool) -> anyhow::Result<()> {
    let v = atelier::mission_show_json(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    let contracts = v["contracts"].as_array().cloned().unwrap_or_default();
    if json {
        let nodes: Vec<Value> = contracts
            .iter()
            .map(|c| {
                json!({
                    "id": c["id"],
                    "title": c["title"],
                    "status": c["status"],
                    "deps": c["deps"],
                    "parent": c["parent"],
                    "risk_tier": c["risk_tier"],
                    "attempts": c["attempts"],
                    "attempt_limit": c["attempt_limit"],
                    "deliverable": c["deliverable"],
                    "blocked_reason": c["blocked_reason"],
                    "children": c["children"],
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mission_id": v["mission_id"],
                "status": v["status"],
                "verified": v["verified"],
                "total": v["total"],
                "nodes": nodes,
            }))?
        );
        return Ok(());
    }
    let mut deps_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in &contracts {
        let cid = c["id"].as_str().unwrap_or("").to_string();
        let deps: Vec<String> = c["deps"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|d| d.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        deps_map.insert(cid, deps);
    }
    let mut memo: BTreeMap<String, u32> = BTreeMap::new();
    let mut rows: Vec<(u32, usize, &Value)> = Vec::new();
    for (i, c) in contracts.iter().enumerate() {
        let cid = c["id"].as_str().unwrap_or("");
        let mut stack = Vec::new();
        let d = dag_depth(cid, &deps_map, &mut memo, &mut stack);
        rows.push((d, i, c));
    }
    rows.sort_by_key(|(d, i, _)| (*d, *i));
    println!(
        "Atelier mission {} [{}] - contract DAG ({} contract(s), {}/{} root(s) landed)",
        v["mission_id"].as_str().unwrap_or(id),
        v["status"].as_str().unwrap_or(""),
        contracts.len(),
        v["verified"].as_u64().unwrap_or(0),
        v["total"].as_u64().unwrap_or(0),
    );
    for (depth, _, c) in rows {
        let deps: Vec<&str> = c["deps"]
            .as_array()
            .map(|a| a.iter().filter_map(|d| d.as_str()).collect())
            .unwrap_or_default();
        let deps_s = if deps.is_empty() {
            "-".to_string()
        } else {
            deps.join(",")
        };
        let risk = c["risk_tier"].as_str().unwrap_or("-");
        let risk = if risk.is_empty() { "-" } else { risk };
        println!(
            "{}{} [{}] {}  deps: {}  risk: {}  attempts: {}/{}",
            "  ".repeat(depth as usize + 1),
            c["id"].as_str().unwrap_or(""),
            c["status"].as_str().unwrap_or(""),
            c["title"].as_str().unwrap_or(""),
            deps_s,
            risk,
            c["attempts"].as_u64().unwrap_or(0),
            c["attempt_limit"].as_u64().unwrap_or(0),
        );
        if let Some(r) = c["blocked_reason"].as_str() {
            println!("{}  blocked: {}", "  ".repeat(depth as usize + 1), r);
        }
    }
    Ok(())
}

/// v5.1.1: results and deliverables per contract: changed files, artifacts,
/// checks and witnesses (recording a mission landed with evidence, or the
/// current partial state of an active mission).
pub fn mission_cli_deliverables(id: &str, json: bool) -> anyhow::Result<()> {
    let v = atelier::mission_show_json(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    let contracts = v["contracts"].as_array().cloned().unwrap_or_default();
    let receipts = v["receipts"].as_array().cloned().unwrap_or_default();
    let mut items: Vec<Value> = Vec::new();
    for c in &contracts {
        let cid = c["id"].as_str().unwrap_or("");
        let receipt = receipts
            .iter()
            .find(|r| r["contract_id"].as_str() == Some(cid));
        let mut changed: Vec<String> = c["changed_files"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let mut artifacts: Vec<Value> = Vec::new();
        let mut checks: Vec<Value> = Vec::new();
        if let Some(r) = receipt {
            if changed.is_empty() {
                changed = r["changed_files"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
            }
            for a in r["artifacts"].as_array().cloned().unwrap_or_default() {
                artifacts.push(json!({
                    "kind": a["kind"],
                    "path": a["path"],
                    "sha256": a["sha256"],
                    "bytes": a["bytes"],
                }));
            }
            for k in r["checks"].as_array().cloned().unwrap_or_default() {
                checks.push(json!({
                    "command": k["command"],
                    "passed": k["passed"],
                    "exit_code": k["exit_code"],
                    "expected_exit": k["expected_exit"],
                    "stdout_tail": k["stdout_tail"],
                }));
            }
        }
        items.push(json!({
            "contract_id": cid,
            "title": c["title"],
            "status": c["status"],
            "deliverable": c["deliverable"],
            "risk_tier": c["risk_tier"],
            "changed_files": changed,
            "artifacts": artifacts,
            "checks": checks,
            "witnesses": c["witnesses"],
            "blocked_reason": c["blocked_reason"],
            "rollback_reason": c["rollback_reason"],
            "landed": receipt.is_some(),
            "attempts": c["attempts"],
            "attempt_limit": c["attempt_limit"],
        }));
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mission_id": v["mission_id"],
                "goal": v["goal"],
                "status": v["status"],
                "workspace": v["workspace"],
                "verified": v["verified"],
                "total": v["total"],
                "budget": v["budget"],
                "tokens_used": v["tokens_used"],
                "checks_run": v["checks_run"],
                "deliverables": items,
            }))?
        );
        return Ok(());
    }
    let budget = &v["budget"];
    println!(
        "Atelier mission {} [{}] - results and deliverables ({}/{} root(s) landed)",
        v["mission_id"].as_str().unwrap_or(id),
        v["status"].as_str().unwrap_or(""),
        v["verified"].as_u64().unwrap_or(0),
        v["total"].as_u64().unwrap_or(0),
    );
    println!("  goal: {}", v["goal"].as_str().unwrap_or(""));
    println!(
        "  budget: tokens {}/{}  checks {}/{}  wall {}s/{}s",
        v["tokens_used"].as_u64().unwrap_or(0),
        budget["max_tokens"]
            .as_u64()
            .map(|n| if n == 0 { "unlimited".to_string() } else { n.to_string() })
            .unwrap_or_else(|| "unlimited".to_string()),
        v["checks_run"].as_u64().unwrap_or(0),
        budget["max_checks"]
            .as_u64()
            .map(|n| if n == 0 { "unlimited".to_string() } else { n.to_string() })
            .unwrap_or_else(|| "unlimited".to_string()),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            .saturating_sub(v["created_at"].as_u64().unwrap_or(0)),
        budget["wall_secs"].as_u64().unwrap_or(0),
    );
    if items.is_empty() {
        println!("  no contracts in this mission");
        return Ok(());
    }
    for it in &items {
        let status = it["status"].as_str().unwrap_or("");
        println!(
            "[{}] {} - {} (deliverable: {})",
            status,
            it["contract_id"].as_str().unwrap_or(""),
            it["title"].as_str().unwrap_or(""),
            it["deliverable"].as_str().unwrap_or("")
        );
        let changed: Vec<&str> = it["changed_files"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        println!(
            "  changed files ({}): {}",
            changed.len(),
            if changed.is_empty() { "-".to_string() } else { changed.join(", ") }
        );
        let arts: Vec<String> = it["artifacts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| {
                        format!(
                            "{} ({}, {} bytes)",
                            x["path"].as_str().unwrap_or(""),
                            x["kind"].as_str().unwrap_or("artifact"),
                            x["bytes"].as_u64().unwrap_or(0)
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        println!(
            "  artifacts ({}): {}",
            arts.len(),
            if arts.is_empty() { "-".to_string() } else { arts.join(", ") }
        );
        let checks = it["checks"].as_array().cloned().unwrap_or_default();
        if checks.is_empty() {
            println!("  checks (0): -");
        } else {
            println!("  checks ({}):", checks.len());
            for k in checks {
                println!(
                    "    [{}] {} (exit {})",
                    if k["passed"].as_bool().unwrap_or(false) { "pass" } else { "fail" },
                    k["command"].as_str().unwrap_or(""),
                    k["exit_code"]
                        .as_i64()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "none".to_string())
                );
            }
        }
        println!(
            "  witnesses: {}  attempts: {}/{}",
            it["witnesses"].as_u64().unwrap_or(0),
            it["attempts"].as_u64().unwrap_or(0),
            it["attempt_limit"].as_u64().unwrap_or(0)
        );
        if let Some(r) = it["blocked_reason"].as_str() {
            println!("  blocked: {r}");
        }
        if let Some(r) = it["rollback_reason"].as_str() {
            println!("  rolled back: {r}");
        }
    }
    Ok(())
}

/// v5.1.1: record an explicit risk-tier approval for one contract BEFORE
/// `close super` forges it (parity with the GUI approval flow; the ledger
/// records ApprovalGranted and the driver honours it on the next run).
pub fn mission_cli_approve(
    id: &str,
    contract_id: &str,
    tier: &str,
    approved_by: &str,
) -> anyhow::Result<()> {
    let parsed = RiskTier::parse(tier)
        .ok_or_else(|| anyhow::anyhow!("--tier expects L0..L4, got {tier:?}"))?;
    let (ledger, _records, st) = atelier::open_mission(id).map_err(|e| anyhow::anyhow!("{e}"))?;
    if !st.contracts.contains_key(contract_id) {
        anyhow::bail!("unknown contract {contract_id} in mission {id}");
    }
    let by = if approved_by.trim().is_empty() { "cli" } else { approved_by.trim() };
    atelier::record_approval(&ledger, &st, contract_id, parsed.as_str(), by)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "approval recorded: mission {id} contract {contract_id} tier {} by {by}",
        parsed.as_str()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// v5.3.0: the driver can be stopped while it runs
// ---------------------------------------------------------------------------

#[cfg(test)]
mod v530_stop_tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("close-super-stop-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A mission stopped by another process cancels the turn in flight.
    ///
    /// Before this the driver only looked at the ledger BETWEEN rounds, so a
    /// turn that was already running kept burning tokens until it ended.
    #[test]
    fn the_mission_watcher_cancels_the_turn_when_the_mission_stops() {
        let data = scratch("data");
        let ws = scratch("ws");
        let prev = std::env::var_os("CLOSE_CODE_DATA_DIR");
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        let spec = close_core::atelier::ContractSpec {
            id: "c1".into(),
            title: "Task c1".into(),
            trace_to_goal: "goal".into(),
            deliverable: "out.txt".into(),
            prompt: "do the work".into(),
            attempt_limit: 2,
            acceptance: close_core::atelier::Acceptance {
                checks: vec![close_core::atelier::Check {
                    command: "test -f out.txt".into(),
                    expect_exit: 0,
                    timeout_secs: 10,
                    stdout_contains: String::new(),
                }],
                before: "fail".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let (mid, _ledger, state) = close_core::atelier::commission(
            "goal",
            &ws,
            vec![spec],
            close_core::atelier::Budget::default(),
        )
        .expect("the mission must be commissioned");
        assert_eq!(state.status, "active");

        let token = Arc::new(AtomicBool::new(false));
        let watcher = watch_mission(mid.clone(), token.clone());

        // Another process stops the mission (the terminal's Stop, or the
        // close mission stop command).
        close_core::atelier::stop_missions(Some(&mid), "stopped elsewhere").unwrap();

        let mut cancelled = false;
        for _ in 0..60 {
            if token.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            cancelled,
            "the watcher must cancel the turn when the mission is stopped"
        );
        watcher.join().unwrap();
        match prev {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
    }
}
