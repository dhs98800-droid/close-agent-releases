//! v3.1.2 — durable per-session goals and the sequential round driver.
//!
//! One current goal per session, compare-and-set revisions, four durable
//! phases (active / paused / blocked / complete), a process-local armed /
//! disarmed activation bit (never persisted: after a restart an active goal is
//! disarmed until resumed), and a round driver that admits positive sequential
//! rounds, attributes them to the exact goal revision, and stops at the
//! configured cap.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{OnceLock, Mutex};

use serde::{Deserialize, Serialize};

use super::{load_json, new_id, now_ms, save_json, subdir, with_file_lock};

pub const GOAL_STORE_VERSION: u32 = 1;
pub const DEFAULT_MAX_GOAL_ROUNDS: u32 = 256;
pub const MAX_OBJECTIVE_CHARS: usize = 4000;
/// Model tools refuse \`blocked\` before this many admitted rounds, matching the
/// reference policy default.
pub const BLOCKED_AFTER_CONSECUTIVE_ROUNDS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalError {
    pub code: String,
    pub message: String,
}

impl GoalError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("GOAL_INTERNAL", message)
    }
}

impl std::fmt::Display for GoalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for GoalError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalPhase {
    Active,
    Paused,
    Blocked,
    Complete,
}

impl GoalPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            GoalPhase::Active => "active",
            GoalPhase::Paused => "paused",
            GoalPhase::Blocked => "blocked",
            GoalPhase::Complete => "complete",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalBlockReason {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalRecord {
    pub id: String,
    pub session_id: String,
    pub revision: u64,
    pub objective: String,
    pub phase: GoalPhase,
    #[serde(default)]
    pub blocked_reason: Option<GoalBlockReason>,
    pub max_goal_rounds: u32,
    #[serde(default)]
    pub rounds_started: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Last round task id (for the plan ledger linkage).
    #[serde(default)]
    pub last_round_task_id: String,
}

impl GoalRecord {
    pub fn activation(&self) -> &'static str {
        if is_armed(&self.id) { "armed" } else { "disarmed" }
    }

    /// Model-facing compact value, matching the reference tool output shape.
    pub fn tool_value(&self) -> serde_json::Value {
        let mut goal = serde_json::Map::new();
        goal.insert("id".into(), self.id.clone().into());
        goal.insert("revision".into(), self.revision.into());
        goal.insert("objective".into(), self.objective.clone().into());
        goal.insert("phase".into(), self.phase.as_str().into());
        goal.insert("roundsStarted".into(), self.rounds_started.into());
        goal.insert("maxGoalRounds".into(), self.max_goal_rounds.into());
        if let Some(reason) = &self.blocked_reason {
            goal.insert(
                "blockedReason".into(),
                serde_json::json!({"code": reason.code, "message": reason.message}),
            );
        }
        serde_json::json!({"goal": serde_json::Value::Object(goal), "activation": self.activation()})
    }

    /// Full API/CLI/GUI view with timestamps.
    pub fn view_value(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "sessionId": self.session_id,
            "revision": self.revision,
            "objective": self.objective,
            "phase": self.phase.as_str(),
            "blockedReason": self.blocked_reason,
            "roundsStarted": self.rounds_started,
            "maxGoalRounds": self.max_goal_rounds,
            "createdAt": super::iso_utc(self.created_at_ms),
            "updatedAt": super::iso_utc(self.updated_at_ms),
            "activation": self.activation(),
        })
    }
}

/// Process-local activation set: never persisted, so a restart leaves any
/// active goal disarmed until a human resume re-arms it.
fn armed_set() -> &'static Mutex<HashSet<String>> {
    static ARMED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ARMED.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn is_armed(goal_id: &str) -> bool {
    armed_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(goal_id)
}

pub fn arm(goal_id: &str) {
    armed_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(goal_id.to_string());
}

pub fn disarm(goal_id: &str) {
    armed_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(goal_id);
}

/// Drop all process-local activation (used to simulate a process restart in
/// tests and by an explicit UI "disarm" control).
pub fn disarm_all() {
    armed_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Disarm the session's current goal without changing durable phase/revision.
pub fn disarm_session(session: &str) -> Result<Option<GoalRecord>, GoalError> {
    let current = get(session)?;
    if let Some(g) = &current {
        disarm(&g.id);
    }
    Ok(current)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GoalStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    goals: HashMap<String, GoalRecord>,
}

pub fn store_path() -> PathBuf {
    subdir("goals").join("goals.json")
}

fn validate_objective(raw: &str) -> Result<String, GoalError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(GoalError::new("GOAL_INVALID_OBJECTIVE", "objective must not be empty"));
    }
    if t.chars().count() > MAX_OBJECTIVE_CHARS {
        return Err(GoalError::new(
            "GOAL_INVALID_OBJECTIVE",
            format!("objective must be at most {MAX_OBJECTIVE_CHARS} characters"),
        ));
    }
    Ok(t.to_string())
}

fn validate_max_rounds(value: u32) -> Result<u32, GoalError> {
    if value == 0 {
        return Err(GoalError::new(
            "GOAL_INVALID_MAX_ROUNDS",
            "maxGoalRounds must be a positive integer",
        ));
    }
    Ok(value)
}

fn session_key(session: &str) -> String {
    if session.trim().is_empty() { "default".to_string() } else { session.trim().to_string() }
}

/// Read the current goal of a session (never mutates).
pub fn get(session: &str) -> Result<Option<GoalRecord>, GoalError> {
    let path = store_path();
    let key = session_key(session);
    with_file_lock(&path, || {
        let store: GoalStore = load_json(&path).map_err(GoalError::internal)?;
        Ok(store.goals.get(&key).cloned())
    })
}

/// Create and arm a goal. A completed goal may be replaced; another phase must
/// be cleared or resumed instead.
pub fn create_at(
    session: &str,
    objective: &str,
    max_goal_rounds: Option<u32>,
    now: i64,
) -> Result<GoalRecord, GoalError> {
    let objective = validate_objective(objective)?;
    let cap = validate_max_rounds(max_goal_rounds.unwrap_or(DEFAULT_MAX_GOAL_ROUNDS))?;
    let key = session_key(session);
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: GoalStore = load_json(&path).map_err(GoalError::internal)?;
        if store.version == 0 {
            store.version = GOAL_STORE_VERSION;
        }
        if let Some(current) = store.goals.get(&key) {
            if current.phase != GoalPhase::Complete {
                return Err(GoalError::new(
                    "GOAL_ALREADY_EXISTS",
                    format!("goal \"{}\" already exists with phase \"{}\"", current.id, current.phase.as_str()),
                ));
            }
        }
        let record = GoalRecord {
            id: new_id("goal"),
            session_id: key.clone(),
            revision: 1,
            objective,
            phase: GoalPhase::Active,
            blocked_reason: None,
            max_goal_rounds: cap,
            rounds_started: 0,
            created_at_ms: now,
            updated_at_ms: now,
            last_round_task_id: String::new(),
        };
        store.goals.insert(key, record.clone());
        save_json(&path, &store).map_err(GoalError::internal)?;
        arm(&record.id);
        Ok(record)
    })
}

pub fn create(session: &str, objective: &str, max_goal_rounds: Option<u32>) -> Result<GoalRecord, GoalError> {
    create_at(session, objective, max_goal_rounds, now_ms())
}

fn expect_ref(current: &GoalRecord, id: &str, revision: u64) -> Result<(), GoalError> {
    if current.id != id {
        return Err(GoalError::new(
            "GOAL_NOT_FOUND",
            format!("current goal is \"{}\", not \"{id}\"", current.id),
        ));
    }
    if current.revision != revision {
        return Err(GoalError::new(
            "GOAL_CONFLICT",
            format!(
                "goal \"{}\" is at revision {}, not {revision}",
                current.id, current.revision
            ),
        ));
    }
    Ok(())
}

fn mutate<F>(session: &str, f: F) -> Result<GoalRecord, GoalError>
where
    F: FnOnce(&mut GoalRecord, i64) -> Result<(), GoalError>,
{
    let key = session_key(session);
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: GoalStore = load_json(&path).map_err(GoalError::internal)?;
        if store.version == 0 {
            store.version = GOAL_STORE_VERSION;
        }
        let current = store
            .goals
            .get_mut(&key)
            .ok_or_else(|| GoalError::new("GOAL_NOT_FOUND", "no goal is currently set"))?;
        let now = now_ms().max(current.updated_at_ms + 1);
        f(current, now)?;
        current.revision = current.revision.saturating_add(1);
        current.updated_at_ms = now;
        let out = current.clone();
        save_json(&path, &store).map_err(GoalError::internal)?;
        Ok(out)
    })
}

/// Edit objective and/or round cap without changing phase (CAS).
pub fn edit(
    session: &str,
    id: &str,
    revision: u64,
    objective: Option<&str>,
    max_goal_rounds: Option<u32>,
) -> Result<GoalRecord, GoalError> {
    if objective.is_none() && max_goal_rounds.is_none() {
        return Err(GoalError::new(
            "GOAL_INVALID_EDIT",
            "goal edit requires objective and/or maxGoalRounds",
        ));
    }
    let objective = match objective {
        Some(o) => Some(validate_objective(o)?),
        None => None,
    };
    let cap = match max_goal_rounds {
        Some(c) => Some(validate_max_rounds(c)?),
        None => None,
    };
    mutate(session, |g, _now| {
        expect_ref(g, id, revision)?;
        if let Some(o) = objective {
            g.objective = o;
        }
        if let Some(c) = cap {
            g.max_goal_rounds = c;
        }
        Ok(())
    })
}

/// Pause an active goal and disarm continuation.
pub fn pause(session: &str, id: &str, revision: u64) -> Result<GoalRecord, GoalError> {
    let out = mutate(session, |g, _now| {
        expect_ref(g, id, revision)?;
        if g.phase != GoalPhase::Active {
            return Err(GoalError::new(
                "GOAL_INVALID_TRANSITION",
                format!("cannot pause a goal in phase \"{}\"", g.phase.as_str()),
            ));
        }
        g.phase = GoalPhase::Paused;
        Ok(())
    })?;
    disarm(&out.id);
    Ok(out)
}

/// Resume a stopped goal (or re-arm an active one), provided budget remains.
pub fn resume(session: &str, id: &str, revision: u64) -> Result<GoalRecord, GoalError> {
    let out = mutate(session, |g, _now| {
        expect_ref(g, id, revision)?;
        if !matches!(g.phase, GoalPhase::Active | GoalPhase::Paused | GoalPhase::Blocked) {
            return Err(GoalError::new(
                "GOAL_INVALID_TRANSITION",
                format!("cannot resume a goal in phase \"{}\"", g.phase.as_str()),
            ));
        }
        if g.phase == GoalPhase::Active && is_armed(&g.id) {
            return Err(GoalError::new(
                "GOAL_INVALID_TRANSITION",
                format!("goal \"{}\" is already active and armed", g.id),
            ));
        }
        if g.rounds_started >= g.max_goal_rounds {
            return Err(GoalError::new(
                "GOAL_INVALID_TRANSITION",
                format!(
                    "goal \"{}\" exhausted {} goal rounds; increase maxGoalRounds before resuming",
                    g.id, g.max_goal_rounds
                ),
            ));
        }
        g.phase = GoalPhase::Active;
        g.blocked_reason = None;
        Ok(())
    })?;
    arm(&out.id);
    Ok(out)
}

/// Mark a current non-complete goal complete and disarm it.
pub fn complete(session: &str, id: &str, revision: u64) -> Result<GoalRecord, GoalError> {
    let out = mutate(session, |g, _now| {
        expect_ref(g, id, revision)?;
        if !matches!(g.phase, GoalPhase::Active | GoalPhase::Paused | GoalPhase::Blocked) {
            return Err(GoalError::new(
                "GOAL_INVALID_TRANSITION",
                format!("cannot complete a goal in phase \"{}\"", g.phase.as_str()),
            ));
        }
        g.phase = GoalPhase::Complete;
        g.blocked_reason = None;
        Ok(())
    })?;
    disarm(&out.id);
    Ok(out)
}

/// Mark an active goal blocked with a policy reason and disarm it.
pub fn block(
    session: &str,
    id: &str,
    revision: u64,
    code: &str,
    message: &str,
) -> Result<GoalRecord, GoalError> {
    let code = code.trim();
    let message = message.trim();
    if code.is_empty() || message.is_empty() {
        return Err(GoalError::new(
            "GOAL_INVALID_BLOCK_REASON",
            "block requires a non-empty code and message",
        ));
    }
    if !code.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err(GoalError::new(
            "GOAL_INVALID_BLOCK_REASON",
            "block reason code must be lower-kebab-case",
        ));
    }
    let out = mutate(session, |g, _now| {
        expect_ref(g, id, revision)?;
        if g.phase != GoalPhase::Active {
            return Err(GoalError::new(
                "GOAL_INVALID_TRANSITION",
                format!("cannot block a goal in phase \"{}\"", g.phase.as_str()),
            ));
        }
        g.phase = GoalPhase::Blocked;
        g.blocked_reason = Some(GoalBlockReason {
            code: code.to_string(),
            message: message.to_string(),
        });
        Ok(())
    })?;
    disarm(&out.id);
    Ok(out)
}

/// Clear the current goal (CAS), returning the tombstone revision (one past the
/// cleared snapshot).
pub fn clear(session: &str, id: &str, revision: u64) -> Result<u64, GoalError> {
    let key = session_key(session);
    let path = store_path();
    let removed = with_file_lock(&path, || {
        let mut store: GoalStore = load_json(&path).map_err(GoalError::internal)?;
        let current = store
            .goals
            .get(&key)
            .ok_or_else(|| GoalError::new("GOAL_NOT_FOUND", "no goal is currently set"))?
            .clone();
        expect_ref(&current, id, revision)?;
        store.goals.remove(&key);
        save_json(&path, &store).map_err(GoalError::internal)?;
        Ok::<GoalRecord, GoalError>(current)
    })?;
    disarm(&removed.id);
    Ok(removed.revision.saturating_add(1))
}

/// Render the continuation prompt for one admitted round (the exact contract
/// the model sees; shared by the GUI, CLI and foreground driver).
pub fn render_goal_round_prompt(goal: &GoalRecord, round: u32) -> String {
    format!(
        "<goal_round>\nObjective: {}\nRound: {}/{}\n\nContinue working toward the objective in this same session. Treat the current workspace, tool results, and durable session state as authoritative; inspect them instead of assuming earlier narration is still current. Make concrete progress and verify the result. Before claiming completion, gather evidence that the whole objective is achieved, read the current goal, and mark it complete. If work remains, leave the goal active for the next round. Follow the configured goal-tool policy before reporting a blocker.\n</goal_round>",
        serde_json::to_string(&goal.objective).unwrap_or_else(|_| "\"\"".into()),
        round,
        goal.max_goal_rounds
    )
}

/// One admitted round: the durable state after admission and the prompt text.
#[derive(Debug, Clone)]
pub struct AdmittedRound {
    pub goal: GoalRecord,
    pub round: u32,
    pub task_id: String,
    pub prompt: String,
}

/// Admit the next positive sequential round for an active, armed goal. Bumps
/// \`roundsStarted\` and the revision atomically (CAS on the current state).
pub fn admit_round(session: &str) -> Result<Option<AdmittedRound>, GoalError> {
    let key = session_key(session);
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: GoalStore = load_json(&path).map_err(GoalError::internal)?;
        let Some(current) = store.goals.get(&key).cloned() else {
            return Ok(None);
        };
        if current.phase != GoalPhase::Active || !is_armed(&current.id) {
            return Ok(None);
        }
        if current.rounds_started >= current.max_goal_rounds {
            return Ok(None);
        }
        let round = current.rounds_started + 1;
        let task_id = format!("{}-r{}", current.id, round);
        let updated = {
            let g = store.goals.get_mut(&key).expect("checked above");
            g.rounds_started = round;
            g.revision = g.revision.saturating_add(1);
            g.updated_at_ms = now_ms().max(g.updated_at_ms + 1);
            g.last_round_task_id = task_id.clone();
            g.clone()
        };
        save_json(&path, &store).map_err(GoalError::internal)?;
        let prompt = render_goal_round_prompt(&updated, round);
        Ok(Some(AdmittedRound { goal: updated, round, task_id, prompt }))
    })
}

/// Stop reason of a foreground goal drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveStop {
    Complete,
    Blocked,
    Paused,
    Disarmed,
    RoundLimit,
    NoGoal,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct DriveReport {
    pub stop: DriveStop,
    pub rounds_admitted: u32,
    pub goal: Option<GoalRecord>,
    pub error: Option<String>,
}

/// Drive admitted rounds in the foreground with a caller-supplied runner.
///
/// Each round installs the automation session + plan ledger task scope so tools
/// called inside the round (todo_write, update_goal, team_task_*) bind to the
/// right session and ledger. The loop stops as soon as the goal leaves active +
/// armed, the cap is reached (the goal is durably blocked with code
/// \`round-limit\`), the caller cancels, or the runner errors (disarms).
pub fn drive(
    session: &str,
    max_rounds_this_call: Option<u32>,
    runner: &mut dyn FnMut(&AdmittedRound) -> Result<(), String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<DriveReport, GoalError> {
    let mut admitted_total = 0u32;
    let cap_this_call = max_rounds_this_call.unwrap_or(u32::MAX);
    loop {
        if cancelled() {
            return Ok(DriveReport {
                stop: DriveStop::Cancelled,
                rounds_admitted: admitted_total,
                goal: get(session)?,
                error: None,
            });
        }
        let Some(current) = get(session)? else {
            return Ok(DriveReport { stop: DriveStop::NoGoal, rounds_admitted: admitted_total, goal: None, error: None });
        };
        if current.phase == GoalPhase::Complete {
            return Ok(DriveReport { stop: DriveStop::Complete, rounds_admitted: admitted_total, goal: Some(current), error: None });
        }
        if current.phase == GoalPhase::Blocked {
            return Ok(DriveReport { stop: DriveStop::Blocked, rounds_admitted: admitted_total, goal: Some(current), error: None });
        }
        if current.phase == GoalPhase::Paused {
            return Ok(DriveReport { stop: DriveStop::Paused, rounds_admitted: admitted_total, goal: Some(current), error: None });
        }
        if !is_armed(&current.id) {
            return Ok(DriveReport { stop: DriveStop::Disarmed, rounds_admitted: admitted_total, goal: Some(current), error: None });
        }
        if current.rounds_started >= current.max_goal_rounds {
            let blocked = block(
                session,
                &current.id,
                current.revision,
                "round-limit",
                &format!("Goal reached its configured limit of {} rounds.", current.max_goal_rounds),
            )?;
            return Ok(DriveReport {
                stop: DriveStop::RoundLimit,
                rounds_admitted: admitted_total,
                goal: Some(blocked),
                error: None,
            });
        }
        if admitted_total >= cap_this_call {
            return Ok(DriveReport {
                stop: DriveStop::Paused,
                rounds_admitted: admitted_total,
                goal: Some(current),
                error: None,
            });
        }
        let Some(round) = admit_round(session)? else {
            return Ok(DriveReport {
                stop: DriveStop::Disarmed,
                rounds_admitted: admitted_total,
                goal: get(session)?,
                error: None,
            });
        };
        admitted_total += 1;
        // Bind tool calls inside the runner to this session + round ledger.
        let prev_session = super::current_session();
        super::set_current_session(session);
        super::set_current_goal_round(Some(&round.goal.id));
        let _scope = crate::plan_ledger::TaskScope::install(&round.task_id);
        let outcome = runner(&round);
        super::set_current_session(&prev_session);
        super::set_current_goal_round(None);
        drop(_scope);
        if let Err(e) = outcome {
            // A failed round disarms continuation but keeps durable phase.
            disarm(&round.goal.id);
            return Ok(DriveReport {
                stop: DriveStop::Failed,
                rounds_admitted: admitted_total,
                goal: get(session)?,
                error: Some(e),
            });
        }
    }
}

/// The full session command surface behind \`/goal\` (used by CLI/GUI):
/// interprets one raw argument string.
pub fn run_command(session: &str, raw: &str) -> Result<serde_json::Value, GoalError> {
    let input = raw.trim();
    if input.is_empty() {
        return Ok(serde_json::json!({
            "action": "show",
            "goal": get(session)?.map(|g| g.view_value()),
        }));
    }
    let lower = input.to_ascii_lowercase();
    let current = get(session)?;
    let require = |current: &Option<GoalRecord>| -> Result<GoalRecord, GoalError> {
        current
            .clone()
            .ok_or_else(|| GoalError::new("GOAL_NOT_FOUND", "No goal is currently set"))
    };
    match lower.as_str() {
        "clear" => {
            let g = require(&current)?;
            let rev = clear(session, &g.id, g.revision)?;
            Ok(serde_json::json!({"action":"clear","id":g.id,"revision":rev}))
        }
        "pause" => {
            let g = require(&current)?;
            let out = pause(session, &g.id, g.revision)?;
            Ok(serde_json::json!({"action":"pause","goal":out.view_value()}))
        }
        "resume" => {
            let g = require(&current)?;
            let out = resume(session, &g.id, g.revision)?;
            Ok(serde_json::json!({"action":"resume","goal":out.view_value()}))
        }
        "complete" => {
            let g = require(&current)?;
            let out = complete(session, &g.id, g.revision)?;
            Ok(serde_json::json!({"action":"complete","goal":out.view_value()}))
        }
        "edit" => Err(GoalError::new("GOAL_INVALID_EDIT", "Goal editing requires a replacement objective.")),
        other if other.starts_with("edit ") || other.starts_with("edit\t") => {
            let g = require(&current)?;
            let objective = input[4..].trim();
            let out = if g.phase == GoalPhase::Complete {
                create(session, objective, None)?
            } else {
                edit(session, &g.id, g.revision, Some(objective), None)?
            };
            Ok(serde_json::json!({"action":"edit","goal":out.view_value()}))
        }
        _ => {
            if let Some(g) = &current {
                if g.phase != GoalPhase::Complete {
                    return Err(GoalError::new(
                        "GOAL_ALREADY_EXISTS",
                        format!("A goal is already {}. Use /goal edit <objective> to change it or /goal clear before replacing it.", g.phase.as_str()),
                    ));
                }
            }
            let out = create(session, input, None)?;
            Ok(serde_json::json!({"action":"create","goal":out.view_value()}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::automation::TEST_ENV_LOCK as ENV_LOCK;

    fn isolate(tag: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let _ = tag;
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        disarm_all();
        dir
    }

    #[test]
    fn create_edit_pause_resume_complete_block_clear_lifecycle() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("lifecycle");
        let g = create_at("s1", "ship the release", None, 1000).unwrap();
        assert_eq!(g.phase, GoalPhase::Active);
        assert_eq!(g.activation(), "armed");
        assert_eq!(g.max_goal_rounds, 256);

        // A second create while active is refused.
        let err = create_at("s1", "another", None, 1001).unwrap_err();
        assert_eq!(err.code, "GOAL_ALREADY_EXISTS");

        let edited = edit("s1", &g.id, g.revision, Some("ship v3.1.2"), Some(10)).unwrap();
        assert_eq!(edited.objective, "ship v3.1.2");
        assert_eq!(edited.max_goal_rounds, 10);
        assert_eq!(edited.revision, g.revision + 1);

        // Stale revision is a conflict.
        let err = edit("s1", &g.id, g.revision, Some("x"), None).unwrap_err();
        assert_eq!(err.code, "GOAL_CONFLICT");

        let paused = pause("s1", &edited.id, edited.revision).unwrap();
        assert_eq!(paused.phase, GoalPhase::Paused);
        assert_eq!(paused.activation(), "disarmed");
        let resumed = resume("s1", &paused.id, paused.revision).unwrap();
        assert_eq!(resumed.phase, GoalPhase::Active);
        assert_eq!(resumed.activation(), "armed");
        let completed = complete("s1", &resumed.id, resumed.revision).unwrap();
        assert_eq!(completed.phase, GoalPhase::Complete);
        assert_eq!(completed.activation(), "disarmed");
        // A completed goal may be replaced.
        let replaced = create_at("s1", "next objective", Some(5), 2000).unwrap();
        assert_eq!(replaced.objective, "next objective");
        let rev = clear("s1", &replaced.id, replaced.revision).unwrap();
        assert_eq!(rev, replaced.revision + 1);
        assert!(get("s1").unwrap().is_none());

        let blocked = {
            let g = create_at("s1", "block me", None, 3000).unwrap();
            block("s1", &g.id, g.revision, "model-reported", "needs a credential").unwrap()
        };
        assert_eq!(blocked.phase, GoalPhase::Blocked);
        assert_eq!(blocked.blocked_reason.as_ref().unwrap().code, "model-reported");
    }

    #[test]
    fn restart_disarms_an_active_goal_until_resumed() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("restart");
        let g = create_at("s1", "survive restart", None, 1000).unwrap();
        assert_eq!(g.activation(), "armed");
        // Simulate process restart: durable record survives, activation does not.
        disarm_all();
        let loaded = get("s1").unwrap().unwrap();
        assert_eq!(loaded.phase, GoalPhase::Active);
        assert_eq!(loaded.activation(), "disarmed");
        // A disarmed goal admits no round until a human resumes it.
        assert!(admit_round("s1").unwrap().is_none());
        let resumed = resume("s1", &loaded.id, loaded.revision).unwrap();
        assert_eq!(resumed.activation(), "armed");
        let round = admit_round("s1").unwrap().unwrap();
        assert_eq!(round.round, 1);
        assert_eq!(round.goal.rounds_started, 1);
    }

    #[test]
    fn round_driver_admits_sequential_rounds_and_stops_on_completion_or_limit() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("driver");
        let g = create_at("s1", "finish feature", Some(3), 1000).unwrap();
        let mut seen_rounds = Vec::new();
        let mut runner = |round: &AdmittedRound| -> Result<(), String> {
            seen_rounds.push(round.round);
            assert!(round.prompt.contains(&format!("Round: {}/3", round.round)));
            let cur = get("s1").unwrap().unwrap();
            if round.round == 2 {
                complete("s1", &cur.id, cur.revision).map_err(|e| e.to_string())?;
            }
            Ok(())
        };
        let report = drive("s1", None, &mut runner, &|| false).unwrap();
        assert_eq!(report.stop, DriveStop::Complete);
        assert_eq!(report.rounds_admitted, 2);
        assert_eq!(seen_rounds, vec![1, 2]);
        let done = get("s1").unwrap().unwrap();
        assert_eq!(done.rounds_started, 2);
        assert_eq!(done.phase, GoalPhase::Complete);
        let _ = g;
    }

    #[test]
    fn round_limit_blocks_with_round_limit_code() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("limit");
        let _g1 = create_at("s1", "tiny cap", Some(2), 1000).unwrap();
        let mut runner = |_round: &AdmittedRound| Ok(());
        let report = drive("s1", None, &mut runner, &|| false).unwrap();
        assert_eq!(report.stop, DriveStop::RoundLimit);
        assert_eq!(report.rounds_admitted, 2);
        let cur = get("s1").unwrap().unwrap();
        assert_eq!(cur.phase, GoalPhase::Blocked);
        assert_eq!(cur.blocked_reason.unwrap().code, "round-limit");
    }

    #[test]
    fn round_admission_writes_the_plan_ledger_scope_and_runner_errors_disarm() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("scope");
        let _g1 = create_at("s1", "scope check", Some(5), 1000).unwrap();
        let mut runner = |round: &AdmittedRound| -> Result<(), String> {
            // The plan ledger scope is installed for this admitted round.
            assert_eq!(
                crate::plan_ledger::current_task().as_deref(),
                Some(round.task_id.as_str())
            );
            Err("runner exploded".into())
        };
        let report = drive("s1", None, &mut runner, &|| false).unwrap();
        assert_eq!(report.stop, DriveStop::Failed);
        assert_eq!(report.error.as_deref(), Some("runner exploded"));
        let cur = get("s1").unwrap().unwrap();
        assert_eq!(cur.phase, GoalPhase::Active);
        assert_eq!(cur.activation(), "disarmed");
    }

    #[test]
    fn human_command_grammar_matches_show_create_edit_pause_resume_clear() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("command");
        assert!(run_command("s1", "").unwrap()["goal"].is_null());
        let created = run_command("s1", "ship it").unwrap();
        assert_eq!(created["goal"]["objective"], "ship it");
        let edited = run_command("s1", "edit ship it faster").unwrap();
        assert_eq!(edited["goal"]["objective"], "ship it faster");
        let paused = run_command("s1", "pause").unwrap();
        assert_eq!(paused["goal"]["phase"], "paused");
        let resumed = run_command("s1", "resume").unwrap();
        assert_eq!(resumed["goal"]["phase"], "active");
        let cleared = run_command("s1", "clear").unwrap();
        assert_eq!(cleared["action"], "clear");
        assert!(run_command("s1", "").unwrap()["goal"].is_null());
        assert!(run_command("s1", "clear").is_err());
    }
}
