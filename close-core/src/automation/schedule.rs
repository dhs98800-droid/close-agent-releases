//! v3.1.2 — durable, host-owned scheduled tasks and reminders.
//!
//! Mirrors Agent Runtime's \`packages/schedule\` contract in one durable JSON
//! store: seven timing kinds (after / at / every / daily / weekly / cron /
//! rrule), three delivery targets (existing session / one reused new session /
//! a fresh session per delivery), active-paused-ended lifecycle, latest-only
//! catch-up after downtime, compare-and-set edits, delivery receipts + history
//! and restart recovery. No Session is opened just to list or view a task.

use std::collections::VecDeque;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::schedule_time::{format_local, Timing};
use super::{
    iso_utc, load_json, new_id, now_ms, parse_rfc3339_ms, safe_segment, save_json, subdir,
    with_file_lock,
};

pub const SCHEDULE_STORE_VERSION: u32 = 1;
pub const DEFAULT_LIST_LIMIT: usize = 50;
pub const MAX_LIST_LIMIT: usize = 100;
pub const MAX_TITLE_LENGTH: usize = 80;
pub const MAX_PROMPT_LENGTH: usize = 8000;
pub const MAX_HISTORY: usize = 100;

/// A structured schedule error: the tool layer passes the code through when it
/// declares it, and the CLI/GUI show the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleError {
    pub code: String,
    pub message: String,
}

impl ScheduleError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal_error", message)
    }
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ScheduleError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Active,
    Paused,
    Ended,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Active => "active",
            TaskStatus::Paused => "paused",
            TaskStatus::Ended => "ended",
        }
    }
}

/// Where a due occurrence is delivered. A target never opens its Session just
/// because a task was read or listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTarget {
    /// Deliver to an existing Session.
    Session { session_id: String },
    /// Deliver to one Session created at the FIRST delivery, then reused.
    NewOnce {
        #[serde(default)]
        session_id: String,
        #[serde(default)]
        cwd: Option<String>,
    },
    /// Open a different new Session for every delivery.
    New {
        #[serde(default)]
        cwd: Option<String>,
    },
}

impl ScheduleTarget {
    pub fn kind_str(&self) -> &'static str {
        match self {
            ScheduleTarget::Session { .. } => "session",
            ScheduleTarget::NewOnce { .. } => "new_once",
            ScheduleTarget::New { .. } => "new",
        }
    }
    pub fn session_id(&self) -> Option<&str> {
        match self {
            ScheduleTarget::Session { session_id } => Some(session_id),
            ScheduleTarget::NewOnce { session_id, .. } if !session_id.is_empty() => Some(session_id),
            _ => None,
        }
    }
}

/// One accepted delivery receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    /// The occurrence timestamp this delivery satisfies.
    pub scheduled_at_ms: i64,
    /// When the delivery was actually accepted.
    pub delivered_at_ms: i64,
    /// Session that received it (allocated for a new target).
    pub target_session_id: String,
    /// True when this delivery opened a new Session.
    #[serde(default)]
    pub new_session: bool,
    /// Task id for the journal / plan ledger on the receiving turn.
    #[serde(default)]
    pub delivery_task_id: String,
    /// Optional one-line note (e.g. dispatch method).
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRecord {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub timing: Timing,
    pub target: ScheduleTarget,
    pub status: TaskStatus,
    /// Committed UTC instant of the next (or only) occurrence.
    pub scheduled_at_ms: i64,
    /// Acceptance instant that anchors a fixed-rate \`every\` rule.
    pub anchor_ms: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Monotonic revision; every durable mutation increments it.
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub last_delivery: Option<DeliveryReceipt>,
    #[serde(default)]
    pub history: VecDeque<DeliveryReceipt>,
    /// Last delivery error, cleared on the next success (not shown to models).
    #[serde(default)]
    pub last_error: Option<String>,
}

impl ScheduleRecord {
    pub fn updated_at_iso(&self) -> String {
        iso_utc(self.updated_at_ms)
    }
    pub fn scheduled_at_iso(&self) -> String {
        iso_utc(self.scheduled_at_ms)
    }
    pub fn scheduled_at_local(&self) -> String {
        format_local(self.scheduled_at_ms, self.timing.render_offset_secs())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ScheduleStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    tasks: Vec<ScheduleRecord>,
}

/// Path of the single host-wide task store.
pub fn store_path() -> PathBuf {
    subdir("schedule").join("tasks.json")
}

fn bump_updated(record: &mut ScheduleRecord, now: i64) {
    let next = if now <= record.updated_at_ms {
        record.updated_at_ms + 1
    } else {
        now
    };
    record.updated_at_ms = next;
    record.revision = record.revision.saturating_add(1);
}

fn validate_title(title: &str) -> Result<String, ScheduleError> {
    let t = title.trim();
    if t.is_empty() {
        return Err(ScheduleError::new(
            "invalid_selector",
            "title must not be empty",
        ));
    }
    if t.chars().count() > MAX_TITLE_LENGTH {
        return Err(ScheduleError::new(
            "invalid_rule",
            format!("title must be at most {MAX_TITLE_LENGTH} characters"),
        ));
    }
    Ok(t.to_string())
}

fn validate_prompt(prompt: &str) -> Result<String, ScheduleError> {
    let p = prompt.trim();
    if p.is_empty() {
        return Err(ScheduleError::new(
            "invalid_prompt",
            "prompt must not be empty",
        ));
    }
    if p.chars().count() > MAX_PROMPT_LENGTH {
        return Err(ScheduleError::new(
            "invalid_prompt",
            format!("prompt must be at most {MAX_PROMPT_LENGTH} characters"),
        ));
    }
    Ok(p.to_string())
}

/// Validate a timing rule and map its error text to a stable tool error code.
pub fn check_timing(timing: &Timing) -> Result<(), ScheduleError> {
    timing.validate().map_err(|e| {
        let code = if e.starts_with("invalid_time_zone") {
            "invalid_time_zone"
        } else if e.starts_with("not_future") {
            "not_future"
        } else if e.starts_with("frequency_too_high") {
            "frequency_too_high"
        } else if e.starts_with("time_out_of_range") {
            "time_out_of_range"
        } else {
            "invalid_rule"
        };
        ScheduleError::new(code, e)
    })
}

#[derive(Debug, Clone, Default)]
pub struct ScheduleListFilter {
    /// \`Some(true)\` active only, \`Some(false)\` paused + ended only.
    pub active: Option<bool>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleListPage {
    pub items: Vec<ScheduleRecord>,
    pub shown: usize,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub struct ScheduleCreateRequest {
    pub title: String,
    pub prompt: String,
    pub timing: Timing,
    pub target: ScheduleTarget,
}

/// Create a new task. \`now\` is the acceptance instant (explicit for tests).
pub fn create_at(req: ScheduleCreateRequest, now: i64) -> Result<ScheduleRecord, ScheduleError> {
    let title = validate_title(&req.title)?;
    let prompt = validate_prompt(&req.prompt)?;
    check_timing(&req.timing)?;
    let scheduled_at = req
        .timing
        .first_after(now, now)
        .map_err(|e| map_timing_err(&e))?;
    if scheduled_at <= now {
        return Err(ScheduleError::new("not_future", "the first occurrence must be strictly future"));
    }
    if let ScheduleTarget::Session { session_id } = &req.target {
        if session_id.trim().is_empty() {
            return Err(ScheduleError::new("invalid_selector", "target.sessions must name a session_id"));
        }
    }
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: ScheduleStore = load_json(&path).map_err(ScheduleError::internal)?;
        if store.version == 0 {
            store.version = SCHEDULE_STORE_VERSION;
        }
        let record = ScheduleRecord {
            id: new_id("sch"),
            title,
            prompt,
            timing: req.timing,
            target: req.target,
            status: TaskStatus::Active,
            scheduled_at_ms: scheduled_at,
            anchor_ms: now,
            created_at_ms: now,
            updated_at_ms: now,
            revision: 1,
            last_delivery: None,
            history: VecDeque::new(),
            last_error: None,
        };
        store.tasks.push(record.clone());
        save_json(&path, &store).map_err(ScheduleError::internal)?;
        Ok(record)
    })
}

pub fn create(req: ScheduleCreateRequest) -> Result<ScheduleRecord, ScheduleError> {
    create_at(req, now_ms())
}

fn map_timing_err(e: &str) -> ScheduleError {
    let code = if e.starts_with("invalid_time_zone") {
        "invalid_time_zone"
    } else if e.starts_with("not_future") {
        "not_future"
    } else if e.starts_with("frequency_too_high") {
        "frequency_too_high"
    } else if e.starts_with("time_out_of_range") {
        "time_out_of_range"
    } else {
        "invalid_rule"
    };
    ScheduleError::new(code, e)
}

/// List tasks host-wide: active first ordered by scheduledAt, then the rest.
pub fn list_at(filter: &ScheduleListFilter) -> Result<ScheduleListPage, ScheduleError> {
    let path = store_path();
    let store: ScheduleStore = with_file_lock(&path, || load_json(&path))
        .map_err(ScheduleError::internal)?;
    let limit = filter.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let offset = filter.offset.unwrap_or(0);
    let mut rows: Vec<ScheduleRecord> = store
        .tasks
        .into_iter()
        .filter(|t| match filter.active {
            Some(true) => t.status == TaskStatus::Active,
            Some(false) => t.status != TaskStatus::Active,
            None => true,
        })
        .collect();
    rows.sort_by(|a, b| {
        let rank = |s: TaskStatus| match s {
            TaskStatus::Active => 0,
            TaskStatus::Paused => 1,
            TaskStatus::Ended => 2,
        };
        (rank(a.status), a.scheduled_at_ms, a.id.as_str()).cmp(&(rank(b.status), b.scheduled_at_ms, b.id.as_str()))
    });
    let total = rows.len();
    let items: Vec<ScheduleRecord> = rows.into_iter().skip(offset).take(limit).collect();
    Ok(ScheduleListPage {
        shown: items.len(),
        items,
        total,
        limit,
        offset,
    })
}

pub fn list(filter: &ScheduleListFilter) -> Result<ScheduleListPage, ScheduleError> {
    list_at(filter)
}

pub fn view(id: &str) -> Result<Option<ScheduleRecord>, ScheduleError> {
    let path = store_path();
    let store: ScheduleStore = with_file_lock(&path, || load_json(&path))
        .map_err(ScheduleError::internal)?;
    Ok(store.tasks.into_iter().find(|t| t.id == id))
}

#[derive(Debug, Clone, Default)]
pub struct SchedulePatch {
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub timing: Option<Timing>,
    pub target: Option<ScheduleTarget>,
    /// \`Some(false)\` pauses; \`Some(true)\` resumes.
    pub active: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum ScheduleEditOutcome {
    Updated(ScheduleRecord),
    Deleted { id: String },
}

/// Apply a compare-and-set update or delete. Returns \`schedule_not_found\`,
/// \`schedule_conflict\` or an input error; nothing mutates on any of them.
pub fn edit_at(
    id: &str,
    patch: Option<&SchedulePatch>,
    delete: bool,
    expected_updated_at: Option<&str>,
    expected_revision: Option<u64>,
    now: i64,
) -> Result<ScheduleEditOutcome, ScheduleError> {
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: ScheduleStore = load_json(&path).map_err(ScheduleError::internal)?;
        let idx = store
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| ScheduleError::new("schedule_not_found", format!("no scheduled task with id {id}")))?;
        let current = store.tasks[idx].clone();
        if let Some(exp) = expected_updated_at {
            if exp.trim() != current.updated_at_iso() {
                return Err(ScheduleError::new(
                    "schedule_conflict",
                    format!(
                        "task {id} changed after {exp}; current updatedAt is {}",
                        current.updated_at_iso()
                    ),
                ));
            }
        }
        if let Some(rev) = expected_revision {
            if rev != current.revision {
                return Err(ScheduleError::new(
                    "schedule_conflict",
                    format!("task {id} is at revision {}, not {rev}", current.revision),
                ));
            }
        }
        if delete {
            store.tasks.remove(idx);
            save_json(&path, &store).map_err(ScheduleError::internal)?;
            return Ok(ScheduleEditOutcome::Deleted { id: id.to_string() });
        }
        let patch = match patch {
            Some(p) => p,
            None => {
                return Err(ScheduleError::new(
                    "invalid_selector",
                    "update requires at least one of title, prompt, timing/rrule, target, or active",
                ))
            }
        };
        let mut next = current.clone();
        let mut timing_changed = false;
        if let Some(title) = &patch.title {
            next.title = validate_title(title)?;
        }
        if let Some(prompt) = &patch.prompt {
            next.prompt = validate_prompt(prompt)?;
        }
        if let Some(timing) = &patch.timing {
            check_timing(timing)?;
            next.timing = timing.clone();
            timing_changed = true;
        }
        if let Some(target) = &patch.target {
            if let ScheduleTarget::Session { session_id } = target {
                if session_id.trim().is_empty() {
                    return Err(ScheduleError::new("invalid_selector", "target.session requires a session_id"));
                }
            }
            next.target = target.clone();
        }
        if timing_changed {
            let first = next
                .timing
                .first_after(now, now)
                .map_err(|e| map_timing_err(&e))?;
            next.scheduled_at_ms = first;
            next.anchor_ms = now;
            next.status = TaskStatus::Active;
            next.last_error = None;
        }
        if let Some(active) = patch.active {
            if active {
                if next.status != TaskStatus::Active {
                    // Resuming is allowed only when the stored timing still has
                    // a future occurrence; an exhausted one-shot or rrule asks
                    // the caller to provide a new timing.
                    let future = match next.timing {
                        Timing::After { .. } | Timing::At { .. } => {
                            if next.scheduled_at_ms > now {
                                Some(next.scheduled_at_ms)
                            } else {
                                None
                            }
                        }
                        _ => next
                            .timing
                            .next_after(now, next.anchor_ms, next.scheduled_at_ms),
                    };
                    match future {
                        Some(at) => {
                            next.scheduled_at_ms = at;
                            next.status = TaskStatus::Active;
                            next.last_error = None;
                        }
                        None => {
                            return Err(ScheduleError::new(
                                "not_future",
                                "cannot resume: the task has no future occurrence; provide a new timing rule",
                            ))
                        }
                    }
                }
            } else if next.status == TaskStatus::Active {
                next.status = TaskStatus::Paused;
            }
        }
        if !timing_changed && patch.active.is_none() && patch.title.is_none() && patch.prompt.is_none() && patch.target.is_none() {
            return Err(ScheduleError::new(
                "invalid_selector",
                "update requires at least one of title, prompt, timing/rrule, target, or active",
            ));
        }
        bump_updated(&mut next, now);
        store.tasks[idx] = next.clone();
        save_json(&path, &store).map_err(ScheduleError::internal)?;
        Ok(ScheduleEditOutcome::Updated(next))
    })
}

pub fn delete(id: &str, expected_updated_at: Option<&str>, now: i64) -> Result<ScheduleEditOutcome, ScheduleError> {
    edit_at(id, None, true, expected_updated_at, None, now)
}

/// Resolve a target into the concrete session id for one delivery.
fn resolve_target(target: &ScheduleTarget, existing_new_once: bool) -> (String, bool, Option<ScheduleTarget>) {
    match target {
        ScheduleTarget::Session { session_id } => (session_id.clone(), false, None),
        ScheduleTarget::NewOnce { session_id, cwd } => {
            if !session_id.is_empty() {
                (session_id.clone(), false, None)
            } else if existing_new_once {
                (session_id.clone(), false, None)
            } else {
                let id = uuid::Uuid::new_v4().to_string();
                (
                    id.clone(),
                    true,
                    Some(ScheduleTarget::NewOnce {
                        session_id: id,
                        cwd: cwd.clone(),
                    }),
                )
            }
        }
        ScheduleTarget::New { .. } => (uuid::Uuid::new_v4().to_string(), true, None),
    }
}

/// A delivery callback: receives the task, the concrete target session, whether
/// a new Session must be opened, and the occurrence being delivered. Returning
/// \`Err\` leaves the task due so the next tick retries; returning \`Ok\` records
/// the receipt and advances/ends the task.
pub type DeliveryFn<'a> = &'a mut dyn FnMut(&ScheduleRecord, &str, bool, i64) -> Result<(), String>;

/// One due scan. Returns receipts accepted in this scan.
pub fn tick_at(now: i64, deliver: DeliveryFn<'_>) -> Result<Vec<DeliveryReceipt>, ScheduleError> {
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: ScheduleStore = load_json(&path).map_err(ScheduleError::internal)?;
        let mut due_indices: Vec<usize> = store
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.status == TaskStatus::Active && t.scheduled_at_ms <= now && t.history.len() < usize::MAX)
            .map(|(i, _)| i)
            .collect();
        due_indices.sort_by_key(|&i| (store.tasks[i].scheduled_at_ms, i));
        let mut receipts = Vec::new();
        let mut changed = false;
        for idx in due_indices {
            let task = store.tasks[idx].clone();
            let occurrence = task
                .timing
                .latest_at_or_before(now, task.anchor_ms, task.scheduled_at_ms)
                .unwrap_or(task.scheduled_at_ms);
            let (target_session, new_session, updated_target) = match &task.target {
                ScheduleTarget::Session { session_id } if session_id.trim().is_empty() => {
                    let msg = "target session id is empty".to_string();
                    store.tasks[idx].last_error = Some(msg);
                    changed = true;
                    continue;
                }
                other => resolve_target(other, false),
            };
            match deliver(&task, &target_session, new_session, occurrence) {
                Ok(()) => {
                    let receipt = DeliveryReceipt {
                        scheduled_at_ms: occurrence,
                        delivered_at_ms: now,
                        target_session_id: target_session.clone(),
                        new_session,
                        delivery_task_id: new_id("sched"),
                        note: String::new(),
                    };
                    let rec = &mut store.tasks[idx];
                    rec.last_delivery = Some(receipt.clone());
                    rec.history.push_back(receipt.clone());
                    while rec.history.len() > MAX_HISTORY {
                        rec.history.pop_front();
                    }
                    rec.last_error = None;
                    if let Some(target) = updated_target {
                        rec.target = target;
                    }
                    match rec
                        .timing
                        .next_after(now, rec.anchor_ms, rec.scheduled_at_ms)
                    {
                        Some(next_at) => rec.scheduled_at_ms = next_at,
                        None => rec.status = TaskStatus::Ended,
                    }
                    bump_updated(rec, now);
                    receipts.push(receipt);
                    changed = true;
                }
                Err(e) => {
                    let rec = &mut store.tasks[idx];
                    rec.last_error = Some(e);
                    bump_updated(rec, now);
                    changed = true;
                }
            }
        }
        if changed {
            save_json(&path, &store).map_err(ScheduleError::internal)?;
        }
        Ok(receipts)
    })
}

/// Run one task immediately (the UI / CLI "Run now" action). Does not consume
/// the committed occurrence or change the task's schedule, but records a
/// delivery receipt in history and lastDelivery.
pub fn run_now_at(
    id: &str,
    now: i64,
    deliver: &mut dyn FnMut(&ScheduleRecord, &str, bool, i64) -> Result<(), String>,
) -> Result<ScheduleRecord, ScheduleError> {
    let path = store_path();
    with_file_lock(&path, || {
        let mut store: ScheduleStore = load_json(&path).map_err(ScheduleError::internal)?;
        let idx = store
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| ScheduleError::new("schedule_not_found", format!("no scheduled task with id {id}")))?;
        let task = store.tasks[idx].clone();
        let (target_session, new_session, updated_target) = resolve_target(&task.target, false);
        deliver(&task, &target_session, new_session, now).map_err(ScheduleError::internal)?;
        let receipt = DeliveryReceipt {
            scheduled_at_ms: now,
            delivered_at_ms: now,
            target_session_id: target_session,
            new_session,
            delivery_task_id: new_id("sched"),
            note: "run_now".into(),
        };
        let rec = &mut store.tasks[idx];
        if let Some(target) = updated_target {
            rec.target = target;
        }
        rec.last_delivery = Some(receipt.clone());
        rec.history.push_back(receipt);
        while rec.history.len() > MAX_HISTORY {
            rec.history.pop_front();
        }
        rec.last_error = None;
        bump_updated(rec, now);
        let out = rec.clone();
        save_json(&path, &store).map_err(ScheduleError::internal)?;
        Ok(out)
    })
}

/// Delivery history for one task (newest first), or \`None\` when unknown.
pub fn history_for(id: &str) -> Result<Option<Vec<DeliveryReceipt>>, ScheduleError> {
    Ok(view(id)?.map(|t| t.history.into_iter().rev().collect()))
}

/// Tool/CLI-facing serialisable form (matches the reference model task shape).
pub fn model_task(record: &ScheduleRecord) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), record.id.clone().into());
    obj.insert("revision".into(), record.revision.into());
    obj.insert("title".into(), record.title.clone().into());
    obj.insert("prompt".into(), record.prompt.clone().into());
    obj.insert("kind".into(), record.timing.kind_str().into());
    match &record.timing {
        Timing::Rrule { rrule } => {
            obj.insert("rrule".into(), rrule.clone().into());
        }
        Timing::Cron { expression, time_zone } => {
            obj.insert("expression".into(), expression.clone().into());
            obj.insert("timeZone".into(), time_zone.clone().into());
        }
        Timing::Every { every_seconds } => {
            obj.insert("everySeconds".into(), (*every_seconds).into());
        }
        Timing::After { after_seconds } => {
            obj.insert("afterSeconds".into(), (*after_seconds).into());
        }
        Timing::Daily { time, time_zone } => {
            obj.insert("time".into(), time.clone().into());
            obj.insert("timeZone".into(), time_zone.clone().into());
        }
        Timing::Weekly { time, time_zone, weekdays } => {
            obj.insert("time".into(), time.clone().into());
            obj.insert("timeZone".into(), time_zone.clone().into());
            obj.insert("weekdays".into(), serde_json::json!(weekdays));
        }
        Timing::At { at } => {
            obj.insert("at".into(), at.clone().into());
        }
    }
    let mut target = serde_json::Map::new();
    target.insert("kind".into(), record.target.kind_str().into());
    if let Some(sid) = record.target.session_id() {
        target.insert("sessionId".into(), sid.into());
    }
    obj.insert("target".into(), serde_json::Value::Object(target));
    obj.insert("status".into(), record.status.as_str().into());
    obj.insert("scheduledAt".into(), record.scheduled_at_iso().into());
    obj.insert("scheduledAtLocal".into(), record.scheduled_at_local().into());
    obj.insert("updatedAt".into(), record.updated_at_iso().into());
    if let Some(last) = &record.last_delivery {
        obj.insert(
            "lastDelivery".into(),
            serde_json::json!({
                "scheduledAt": iso_utc(last.scheduled_at_ms),
                "deliveredAt": iso_utc(last.delivered_at_ms),
                "targetSessionId": last.target_session_id,
            }),
        );
    }
    if let Some(err) = &record.last_error {
        obj.insert("lastError".into(), err.clone().into());
    }
    let _ = parse_rfc3339_ms;
    let _ = safe_segment;
    serde_json::Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::schedule_time::Timing;

    use crate::automation::TEST_ENV_LOCK as ENV_LOCK;

    fn isolate(tag: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let _ = tag;
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        dir
    }

    #[test]
    fn create_list_view_and_cas_edit_round_trip() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("crud");
        let now = 1_800_000_000_000i64;
        let a = create_at(
            ScheduleCreateRequest {
                title: "Daily standup".into(),
                prompt: "summarize yesterday".into(),
                timing: Timing::Every { every_seconds: 60 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        assert_eq!(a.status, TaskStatus::Active);
        assert_eq!(a.scheduled_at_ms, now + 60_000);

        let page = list_at(&ScheduleListFilter::default()).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, a.id);

        let current = view(&a.id).unwrap().unwrap();
        assert_eq!(current.title, "Daily standup");

        // Wrong expectedUpdatedAt is a conflict and mutates nothing.
        let err = edit_at(
            &a.id,
            Some(&SchedulePatch { title: Some("Renamed".into()), ..Default::default() }),
            false,
            Some("1999-01-01T00:00:00.000Z"),
            None,
            now + 1,
        )
        .unwrap_err();
        assert_eq!(err.code, "schedule_conflict");
        assert_eq!(view(&a.id).unwrap().unwrap().title, "Daily standup");

        let out = edit_at(
            &a.id,
            Some(&SchedulePatch {
                title: Some("Renamed".into()),
                active: Some(false),
                ..Default::default()
            }),
            false,
            Some(&a.updated_at_iso()),
            None,
            now + 2,
        )
        .unwrap();
        let ScheduleEditOutcome::Updated(updated) = out else { panic!("expected update") };
        assert_eq!(updated.title, "Renamed");
        assert_eq!(updated.status, TaskStatus::Paused);

        let out = edit_at(&a.id, None, true, Some(&updated.updated_at_iso()), None, now + 3).unwrap();
        assert!(matches!(out, ScheduleEditOutcome::Deleted { .. }));
        assert!(view(&a.id).unwrap().is_none());
    }

    #[test]
    fn tick_delivers_once_coalesces_and_ends_one_shots() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("tick");
        let now = 1_800_000_000_000i64;
        let task = create_at(
            ScheduleCreateRequest {
                title: "ping".into(),
                prompt: "ping prompt".into(),
                timing: Timing::After { after_seconds: 30 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        // Before due: nothing happens.
        let calls = std::cell::RefCell::new(Vec::new());
        let mut deliver = |t: &ScheduleRecord, target: &str, new: bool, occ: i64| {
            calls.borrow_mut().push((t.id.clone(), target.to_string(), new, occ));
            Ok(())
        };
        assert!(tick_at(now + 1_000, &mut deliver).unwrap().is_empty());
        assert!(calls.borrow().is_empty());
        // After due: one delivery, task ends, restart sees ended.
        let receipts = tick_at(now + 30_000, &mut deliver).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].scheduled_at_ms, now + 30_000);
        assert_eq!(receipts[0].target_session_id, "s1");
        assert_eq!(view(&task.id).unwrap().unwrap().status, TaskStatus::Ended);
        assert!(tick_at(now + 60_000, &mut deliver).unwrap().is_empty());
        assert_eq!(calls.borrow().len(), 1);
        assert_eq!(history_for(&task.id).unwrap().unwrap().len(), 1);
    }

    #[test]
    fn restart_recovery_coalesces_missed_recurring_occurrences() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("recovery");
        let now = 1_800_000_000_000i64;
        let task = create_at(
            ScheduleCreateRequest {
                title: "every minute".into(),
                prompt: "tick".into(),
                timing: Timing::Every { every_seconds: 60 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        let mut delivered = 0usize;
        let mut deliver = |_t: &ScheduleRecord, _target: &str, _new: bool, _occ: i64| {
            delivered += 1;
            Ok(())
        };
        // Simulate 10 minutes of downtime (process killed and restarted).
        let receipts = tick_at(now + 600_000 + 5_000, &mut deliver).unwrap();
        assert_eq!(delivered, 1, "missed intervals coalesce into one delivery");
        assert_eq!(receipts[0].scheduled_at_ms, now + 600_000);
        let after = view(&task.id).unwrap().unwrap();
        assert_eq!(after.status, TaskStatus::Active);
        assert_eq!(after.scheduled_at_ms, now + 660_000);
    }

    #[test]
    fn failed_delivery_stays_due_and_retries_next_tick() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("retry");
        let now = 1_800_000_000_000i64;
        let task = create_at(
            ScheduleCreateRequest {
                title: "retry".into(),
                prompt: "work".into(),
                timing: Timing::After { after_seconds: 10 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        let mut fail_once = true;
        let mut deliver = |_t: &ScheduleRecord, _target: &str, _new: bool, _occ: i64| {
            if fail_once {
                fail_once = false;
                Err("runtime down".into())
            } else {
                Ok(())
            }
        };
        assert!(tick_at(now + 10_000, &mut deliver).unwrap().is_empty());
        let still = view(&task.id).unwrap().unwrap();
        assert_eq!(still.status, TaskStatus::Active);
        assert_eq!(still.last_error.as_deref(), Some("runtime down"));
        let receipts = tick_at(now + 11_000, &mut deliver).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(view(&task.id).unwrap().unwrap().status, TaskStatus::Ended);
    }

    #[test]
    fn new_once_reuses_one_allocated_session_across_occurrences() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("newonce");
        let now = 1_800_000_000_000i64;
        let task = create_at(
            ScheduleCreateRequest {
                title: "report".into(),
                prompt: "report".into(),
                timing: Timing::Every { every_seconds: 60 },
                target: ScheduleTarget::NewOnce { session_id: String::new(), cwd: None },
            },
            now,
        )
        .unwrap();
        let mut sessions = Vec::new();
        let mut deliver = |_t: &ScheduleRecord, target: &str, new: bool, _occ: i64| {
            sessions.push((target.to_string(), new));
            Ok(())
        };
        tick_at(now + 60_000, &mut deliver).unwrap();
        let after = view(&task.id).unwrap().unwrap();
        assert!(matches!(&after.target, ScheduleTarget::NewOnce { session_id, .. } if !session_id.is_empty()));
        tick_at(now + 120_000, &mut deliver).unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0].1 && !sessions[1].1);
        assert_eq!(sessions[0].0, sessions[1].0);
    }

    #[test]
    fn paused_task_is_not_delivered_until_resumed_and_expired_one_shot_cannot_resume() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("pause");
        let now = 1_800_000_000_000i64;
        let task = create_at(
            ScheduleCreateRequest {
                title: "paused".into(),
                prompt: "p".into(),
                timing: Timing::Every { every_seconds: 60 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        let paused = edit_at(
            &task.id,
            Some(&SchedulePatch { active: Some(false), ..Default::default() }),
            false,
            None,
            None,
            now + 1,
        )
        .unwrap();
        let ScheduleEditOutcome::Updated(paused) = paused else { panic!() };
        assert_eq!(paused.status, TaskStatus::Paused);
        let calls = std::cell::Cell::new(0usize);
        let mut deliver = |_t: &ScheduleRecord, _target: &str, _new: bool, _occ: i64| {
            calls.set(calls.get() + 1);
            Ok(())
        };
        // Paused tasks never deliver while time passes.
        assert!(tick_at(now + 10 * 60_000, &mut deliver).unwrap().is_empty());
        assert_eq!(calls.get(), 0);
        // Resume re-anchors the next occurrence into the future.
        let resumed = edit_at(
            &task.id,
            Some(&SchedulePatch { active: Some(true), ..Default::default() }),
            false,
            None,
            None,
            now + 10 * 60_000,
        )
        .unwrap();
        let ScheduleEditOutcome::Updated(resumed) = resumed else { panic!() };
        assert_eq!(resumed.status, TaskStatus::Active);
        assert!(resumed.scheduled_at_ms > now + 10 * 60_000);
        assert!(tick_at(now + 10 * 60_000 + 1, &mut deliver).unwrap().is_empty());
        let receipts = tick_at(resumed.scheduled_at_ms, &mut deliver).unwrap();
        assert_eq!(receipts.len(), 1);

        // One-shot already delivered -> ended and cannot be resumed without a new timing.
        let one = create_at(
            ScheduleCreateRequest {
                title: "once".into(),
                prompt: "p".into(),
                timing: Timing::After { after_seconds: 5 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        tick_at(now + 5_000, &mut deliver).unwrap();
        assert_eq!(view(&one.id).unwrap().unwrap().status, TaskStatus::Ended);
        let err = edit_at(
            &one.id,
            Some(&SchedulePatch { active: Some(true), ..Default::default() }),
            false,
            None,
            None,
            now + 6_000,
        )
        .unwrap_err();
        assert_eq!(err.code, "not_future");
    }

    #[test]
    fn concurrent_ticks_deliver_a_due_task_exactly_once() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("concurrent");
        let now = 1_800_000_000_000i64;
        let task = create_at(
            ScheduleCreateRequest {
                title: "race".into(),
                prompt: "once".into(),
                timing: Timing::After { after_seconds: 5 },
                target: ScheduleTarget::Session { session_id: "s1".into() },
            },
            now,
        )
        .unwrap();
        let delivered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let delivered = delivered.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut deliver = |_t: &ScheduleRecord, _target: &str, _new: bool, _occ: i64| {
                    delivered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                };
                barrier.wait();
                tick_at(now + 5_000, &mut deliver).unwrap().len()
            }));
        }
        let total: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(total, 1, "exactly one concurrent tick may deliver the occurrence");
        assert_eq!(delivered.load(std::sync::atomic::Ordering::SeqCst), 1);
        let after = view(&task.id).unwrap().unwrap();
        assert_eq!(after.status, TaskStatus::Ended);
        assert_eq!(after.history.len(), 1);
    }

    #[test]
    fn corrupt_store_is_reported_not_reset() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("corrupt");
        let path = store_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        let err = list_at(&ScheduleListFilter::default()).unwrap_err();
        assert_eq!(err.code, "internal_error");
        assert!(std::fs::read_to_string(&path).unwrap().contains("not json"));
    }
}
