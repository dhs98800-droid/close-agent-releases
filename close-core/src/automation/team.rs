//! v3.1.2 — shared task board / DAG for an agent team tree.
//!
//! Mirrors Agent Runtime's \`packages/team/agent-team\` task board: one board
//! per root conversation, whole-snapshot compare-and-set revisions, eight task
//! actions (claim / release / edit / set_dependencies / complete / reopen /
//! reassign / delete), dependency-graph validation (missing / duplicate / cycle),
//! advisory write-scope overlap warnings, and numeric task ids (\`task-1\`, ...).

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{load_json, now_ms, safe_segment, save_json, subdir, with_file_lock};

pub const TEAM_STORE_VERSION: u32 = 1;
pub const MAX_TEAM_TASKS: usize = 200;
pub const MAX_SUBJECT_CHARS: usize = 200;
pub const MAX_DESCRIPTION_CHARS: usize = 16_384;
pub const MAX_LIST_LIMIT: usize = 100;
pub const DEFAULT_LIST_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamError {
    pub code: String,
    pub message: String,
}

impl TeamError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("TEAM_INTERNAL", message)
    }
}

impl std::fmt::Display for TeamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for TeamError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamTaskStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

impl TeamTaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TeamTaskStatus::Pending => "pending",
            TeamTaskStatus::InProgress => "in_progress",
            TeamTaskStatus::Completed => "completed",
            TeamTaskStatus::Deleted => "deleted",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "pending" => Some(TeamTaskStatus::Pending),
            "in_progress" => Some(TeamTaskStatus::InProgress),
            "completed" => Some(TeamTaskStatus::Completed),
            "deleted" => Some(TeamTaskStatus::Deleted),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamTaskRecord {
    pub id: String,
    pub revision: u64,
    pub subject: String,
    pub description: String,
    pub status: TeamTaskStatus,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub owner_name: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub write_scopes: Vec<String>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TeamStore {
    #[serde(default)]
    version: u32,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    next_task_number: u64,
    #[serde(default)]
    tasks: Vec<TeamTaskRecord>,
}

fn default_true() -> bool {
    true
}

/// Path of the board file for one root conversation.
pub fn board_path(root: &str) -> PathBuf {
    subdir("teams").join(format!("{}.json", safe_segment(root)))
}

fn task_ready(store: &TeamStore, task: &TeamTaskRecord) -> bool {
    task.blocked_by.iter().all(|id| {
        store
            .tasks
            .iter()
            .find(|t| &t.id == id)
            .map(|t| t.status == TeamTaskStatus::Completed)
            .unwrap_or(false)
    })
}

fn scopes_overlap(left: &str, right: &str) -> bool {
    left == right
        || left.starts_with(&format!("{right}/"))
        || right.starts_with(&format!("{left}/"))
}

/// Derive the model/GUI view of a task (readiness + advisory write warnings).
pub fn project_view(store_tasks: &[TeamTaskRecord], task: &TeamTaskRecord) -> serde_json::Value {
    let store = TeamStore {
        version: TEAM_STORE_VERSION,
        enabled: true,
        next_task_number: 0,
        tasks: store_tasks.to_vec(),
    };
    let mut warnings: Vec<String> = Vec::new();
    if matches!(task.status, TeamTaskStatus::Pending | TeamTaskStatus::InProgress) {
        for other in store_tasks {
            if other.id == task.id || other.status != TeamTaskStatus::InProgress {
                continue;
            }
            if task
                .write_scopes
                .iter()
                .any(|left| other.write_scopes.iter().any(|right| scopes_overlap(left, right)))
            {
                let w = format!("write scopes overlap with {}", other.id);
                if !warnings.contains(&w) {
                    warnings.push(w);
                }
            }
        }
    }
    let ready = task.status == TeamTaskStatus::Pending && task_ready(&store, task);
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), task.id.clone().into());
    obj.insert("revision".into(), task.revision.into());
    obj.insert("subject".into(), task.subject.clone().into());
    obj.insert("description".into(), task.description.clone().into());
    obj.insert("status".into(), task.status.as_str().into());
    if let Some(owner) = &task.owner_name {
        obj.insert("owner".into(), owner.clone().into());
    } else if let Some(owner) = &task.owner_id {
        obj.insert("owner".into(), owner.clone().into());
    }
    obj.insert("blockedBy".into(), serde_json::json!(task.blocked_by));
    obj.insert("writeScopes".into(), serde_json::json!(task.write_scopes));
    obj.insert("ready".into(), ready.into());
    obj.insert("writeScopeWarnings".into(), serde_json::json!(warnings));
    serde_json::Value::Object(obj)
}

fn view_in_store(store: &TeamStore, task: &TeamTaskRecord) -> serde_json::Value {
    project_view(&store.tasks, task)
}

fn required_text(raw: &str, field: &str, max: usize) -> Result<String, TeamError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(TeamError::new(
            "TEAM_INVALID_ARGUMENT",
            format!("{field} must be non-empty"),
        ));
    }
    if t.chars().count() > max {
        return Err(TeamError::new(
            "TEAM_INVALID_ARGUMENT",
            format!("{field} exceeds {max} characters"),
        ));
    }
    Ok(t.to_string())
}

fn normalize_write_scope(raw: &str) -> Result<String, TeamError> {
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim_start_matches("./");
    let normalized = trimmed.trim_end_matches('/');
    let segments: Vec<&str> = normalized.split('/').collect();
    let drive_letter = normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':';
    if normalized.is_empty()
        || normalized.starts_with('/')
        || drive_letter
        || segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(TeamError::new(
            "TEAM_INVALID_WRITE_SCOPE",
            format!("invalid workspace-relative write scope {raw:?}"),
        ));
    }
    Ok(normalized.to_string())
}

fn normalize_write_scopes(values: &[String]) -> Result<Vec<String>, TeamError> {
    let mut out = Vec::new();
    for v in values {
        let s = normalize_write_scope(v)?;
        if !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}

fn validate_dependencies(
    tasks: &[TeamTaskRecord],
    values: &[String],
    self_id: Option<&str>,
) -> Result<Vec<String>, TeamError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in values {
        if Some(id.as_str()) == self_id {
            return Err(TeamError::new(
                "TEAM_TASK_DEPENDENCY_CYCLE",
                "a team task cannot block itself",
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(TeamError::new(
                "TEAM_INVALID_ARGUMENT",
                format!("duplicate blocker \"{id}\""),
            ));
        }
        match tasks.iter().find(|t| &t.id == id) {
            Some(t) if t.status != TeamTaskStatus::Deleted => out.push(id.clone()),
            _ => {
                return Err(TeamError::new(
                    "TEAM_TASK_NOT_FOUND",
                    format!("blocker task \"{id}\" not found"),
                ))
            }
        }
    }
    Ok(out)
}

/// Validate the complete active dependency graph after replacing/inserting \`candidate\`.
fn assert_graph_candidate(tasks: &[TeamTaskRecord], candidate: &TeamTaskRecord) -> Result<(), TeamError> {
    let mut all: Vec<TeamTaskRecord> = tasks
        .iter()
        .filter(|t| t.id != candidate.id)
        .cloned()
        .collect();
    if candidate.status != TeamTaskStatus::Deleted {
        all.push(candidate.clone());
    }
    let map: std::collections::HashMap<&str, &TeamTaskRecord> =
        all.iter().map(|t| (t.id.as_str(), t)).collect();
    for task in &all {
        for blocker in &task.blocked_by {
            if blocker == &task.id {
                return Err(TeamError::new(
                    "TEAM_TASK_DEPENDENCY_CYCLE",
                    format!("team task \"{}\" cannot block itself", task.id),
                ));
            }
            match map.get(blocker.as_str()) {
                Some(b) if b.status != TeamTaskStatus::Deleted => {}
                _ => {
                    return Err(TeamError::new(
                        "TEAM_TASK_NOT_FOUND",
                        format!("blocker task \"{blocker}\" for \"{}\" is missing or deleted", task.id),
                    ))
                }
            }
        }
    }
    // Cycle detection over the whole active graph (three-colour DFS).
    let mut visiting: HashSet<&str> = HashSet::new();
    let mut visited: HashSet<&str> = HashSet::new();
    fn visit<'a>(
        id: &'a str,
        map: &std::collections::HashMap<&'a str, &'a TeamTaskRecord>,
        visiting: &mut HashSet<&'a str>,
        visited: &mut HashSet<&'a str>,
    ) -> Result<(), TeamError> {
        if visiting.contains(id) {
            return Err(TeamError::new(
                "TEAM_TASK_DEPENDENCY_CYCLE",
                format!("task dependency cycle includes \"{id}\""),
            ));
        }
        if visited.contains(id) {
            return Ok(());
        }
        let Some(task) = map.get(id) else { return Ok(()) };
        visiting.insert(id);
        for blocker in &task.blocked_by {
            if let Some((key, _)) = map.get_key_value(blocker.as_str()) {
                visit(key, map, visiting, visited)?;
            }
        }
        visiting.remove(id);
        visited.insert(id);
        Ok(())
    }
    for task in &all {
        visit(task.id.as_str(), &map, &mut visiting, &mut visited)?;
    }
    Ok(())
}

/// Whether Agent Teams mode is enabled for this root.
pub fn is_enabled(root: &str) -> Result<bool, TeamError> {
    let path = board_path(root);
    let store: TeamStore = with_file_lock(&path, || load_json(&path))
        .map_err(TeamError::internal)?;
    Ok(store.enabled)
}

/// Enable or disable the board for this root.
pub fn set_enabled(root: &str, enabled: bool) -> Result<(), TeamError> {
    let path = board_path(root);
    with_file_lock(&path, || {
        let mut store: TeamStore = load_json(&path).map_err(TeamError::internal)?;
        store.version = TEAM_STORE_VERSION;
        store.enabled = enabled;
        save_json(&path, &store).map_err(TeamError::internal)
    })
}

fn with_store<T>(
    root: &str,
    f: impl FnOnce(&mut TeamStore) -> Result<T, TeamError>,
) -> Result<T, TeamError> {
    let path = board_path(root);
    with_file_lock(&path, || {
        let mut store: TeamStore = load_json(&path).map_err(TeamError::internal)?;
        if store.version == 0 {
            store.version = TEAM_STORE_VERSION;
            store.enabled = true;
        }
        if !store.enabled {
            return Err(TeamError::new(
                "TEAM_DISABLED",
                "enable Agent Teams for this Session before using the task board",
            ));
        }
        f(&mut store)
    })
}

/// Create one unowned pending task on the board.
pub fn create(root: &str, subject: &str, description: &str, blocked_by: &[String], write_scopes: &[String]) -> Result<serde_json::Value, TeamError> {
    let subject = required_text(subject, "subject", MAX_SUBJECT_CHARS)?;
    let description = required_text(description, "description", MAX_DESCRIPTION_CHARS)?;
    with_store(root, |store| {
        let active = store.tasks.iter().filter(|t| t.status != TeamTaskStatus::Deleted).count();
        if active >= MAX_TEAM_TASKS {
            return Err(TeamError::new(
                "TEAM_TASK_LIMIT",
                format!("Team task limit {MAX_TEAM_TASKS} reached"),
            ));
        }
        let deps = validate_dependencies(&store.tasks, blocked_by, None)?;
        let scopes = normalize_write_scopes(write_scopes)?;
        let now = now_ms();
        let candidate = loop {
            store.next_task_number += 1;
            let id = format!("task-{}", store.next_task_number);
            if !store.tasks.iter().any(|t| t.id == id) {
                break TeamTaskRecord {
                    id,
                    revision: 1,
                    subject: subject.clone(),
                    description: description.clone(),
                    status: TeamTaskStatus::Pending,
                    owner_id: None,
                    owner_name: None,
                    blocked_by: deps.clone(),
                    write_scopes: scopes.clone(),
                    created_at_ms: now,
                    updated_at_ms: now,
                };
            }
        };
        assert_graph_candidate(&store.tasks, &candidate)?;
        let view = project_view(&store.tasks, &candidate);
        store.tasks.push(candidate);
        save_json(&board_path(root), store).map_err(TeamError::internal)?;
        Ok(view)
    })
}

/// Read one task (including a deleted tombstone).
pub fn get(root: &str, task_id: &str) -> Result<serde_json::Value, TeamError> {
    with_store(root, |store| {
        let task = store
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .ok_or_else(|| TeamError::new("TEAM_TASK_NOT_FOUND", format!("team task \"{task_id}\" not found")))?;
        Ok(view_in_store(store, task))
    })
}

#[derive(Debug, Clone, Default)]
pub struct TeamListFilter {
    pub status: Option<String>,
    pub owner: Option<String>,
    pub unowned: Option<bool>,
    pub ready: Option<bool>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
}

/// List current non-deleted tasks in creation order.
pub fn list(root: &str, filter: &TeamListFilter) -> Result<serde_json::Value, TeamError> {
    if filter.owner.is_some() && filter.unowned.is_some() {
        return Err(TeamError::new(
            "TEAM_INVALID_ARGUMENT",
            "owner and unowned filters cannot be combined",
        ));
    }
    let status_filter = match &filter.status {
        Some(s) => Some(
            TeamTaskStatus::parse(s)
                .ok_or_else(|| TeamError::new("TEAM_INVALID_ARGUMENT", format!("unknown status filter {s:?}")))?,
        ),
        None => None,
    };
    let cursor = filter.cursor.unwrap_or(0);
    let limit = filter.limit.unwrap_or(DEFAULT_LIST_LIMIT);
    if !(1..=MAX_LIST_LIMIT).contains(&limit) {
        return Err(TeamError::new(
            "TEAM_INVALID_ARGUMENT",
            format!("limit must be an integer from 1 through {MAX_LIST_LIMIT}"),
        ));
    }
    with_store(root, |store| {
        let views: Vec<serde_json::Value> = store
            .tasks
            .iter()
            .filter(|t| t.status != TeamTaskStatus::Deleted)
            .filter(|t| status_filter.map(|s| t.status == s).unwrap_or(true))
            .filter(|t| match &filter.owner {
                Some(name) => t.owner_name.as_deref() == Some(name.as_str()) || t.owner_id.as_deref() == Some(name.as_str()),
                None => true,
            })
            .filter(|t| filter.unowned.map(|u| t.owner_id.is_none() == u).unwrap_or(true))
            .map(|t| view_in_store(store, t))
            .filter(|v| filter.ready.map(|r| v["ready"].as_bool().unwrap_or(false) == r).unwrap_or(true))
            .collect();
        let mut out = serde_json::Map::new();
        let page: Vec<serde_json::Value> = views.iter().skip(cursor).take(limit).cloned().collect();
        let next = cursor + limit;
        out.insert("tasks".into(), serde_json::Value::Array(page));
        if next < views.len() {
            out.insert("nextCursor".into(), next.into());
        }
        Ok(serde_json::Value::Object(out))
    })
}

/// Compare-and-set task mutation request.
#[derive(Debug, Clone)]
pub struct TeamUpdateRequest {
    pub task_id: String,
    pub expected_revision: u64,
    pub action: String,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub blocked_by: Option<Vec<String>>,
    pub write_scopes: Option<Vec<String>>,
    pub owner: Option<Option<String>>,
}

/// Apply one authorised task transition. \`caller\` is the acting agent name
/// (\`root\` is the team lead).
pub fn update(root: &str, caller: &str, req: &TeamUpdateRequest) -> Result<serde_json::Value, TeamError> {
    with_store(root, |store| {
        let idx = store
            .tasks
            .iter()
            .position(|t| t.id == req.task_id)
            .ok_or_else(|| TeamError::new("TEAM_TASK_NOT_FOUND", format!("team task \"{}\" not found", req.task_id)))?;
        let current = store.tasks[idx].clone();
        if current.revision != req.expected_revision {
            return Err(TeamError::new(
                "TEAM_TASK_STALE_REVISION",
                format!(
                    "stale team task \"{}\" revision {}; current revision is {}",
                    current.id, req.expected_revision, current.revision
                ),
            ));
        }
        if current.status == TeamTaskStatus::Deleted {
            return Err(TeamError::new(
                "TEAM_TASK_DELETED",
                format!("team task \"{}\" is deleted", current.id),
            ));
        }
        let lead = caller == "root";
        let owner = current.owner_id.as_deref() == Some(caller);
        let authorize_owner = || -> Result<(), TeamError> {
            if !lead && !owner {
                return Err(TeamError::new(
                    "TEAM_TASK_UNAUTHORIZED",
                    "task mutation requires its owner or Team Lead",
                ));
            }
            Ok(())
        };
        let mut next = current.clone();
        match req.action.as_str() {
            "claim" => {
                if let Some(existing) = &current.owner_id {
                    if existing != caller {
                        return Err(TeamError::new(
                            "TEAM_TASK_ALREADY_CLAIMED",
                            format!("team task \"{}\" is owned by another member", current.id),
                        ));
                    }
                }
                if current.status != TeamTaskStatus::Pending {
                    return Err(TeamError::new(
                        "TEAM_TASK_BLOCKED",
                        format!("team task \"{}\" is {}; claim requires pending", current.id, current.status.as_str()),
                    ));
                }
                if !task_ready(store, &current) {
                    return Err(TeamError::new(
                        "TEAM_TASK_BLOCKED",
                        format!("team task \"{}\" has unfinished dependencies; complete them before claiming", current.id),
                    ));
                }
                next.status = TeamTaskStatus::InProgress;
                next.owner_id = Some(caller.to_string());
                next.owner_name = Some(caller.to_string());
            }
            "release" => {
                authorize_owner()?;
                if current.status != TeamTaskStatus::InProgress {
                    return Err(TeamError::new(
                        "TEAM_TASK_INVALID_TRANSITION",
                        "only an in-progress task can be released",
                    ));
                }
                next.status = TeamTaskStatus::Pending;
                next.owner_id = None;
                next.owner_name = None;
            }
            "edit" => {
                authorize_owner()?;
                if req.subject.is_none() && req.description.is_none() && req.write_scopes.is_none() {
                    return Err(TeamError::new(
                        "TEAM_INVALID_ARGUMENT",
                        "task edit requires subject, description, or write_scopes",
                    ));
                }
                if let Some(s) = &req.subject {
                    next.subject = required_text(s, "subject", MAX_SUBJECT_CHARS)?;
                }
                if let Some(d) = &req.description {
                    next.description = required_text(d, "description", MAX_DESCRIPTION_CHARS)?;
                }
                if let Some(scopes) = &req.write_scopes {
                    next.write_scopes = normalize_write_scopes(scopes)?;
                }
            }
            "set_dependencies" => {
                authorize_owner()?;
                let Some(blocked_by) = &req.blocked_by else {
                    return Err(TeamError::new(
                        "TEAM_INVALID_ARGUMENT",
                        "set_dependencies requires blocked_by",
                    ));
                };
                next.blocked_by = validate_dependencies(&store.tasks, blocked_by, Some(&current.id))?;
            }
            "complete" => {
                authorize_owner()?;
                if current.status != TeamTaskStatus::InProgress {
                    return Err(TeamError::new(
                        "TEAM_TASK_INVALID_TRANSITION",
                        "only an in-progress task can complete",
                    ));
                }
                next.status = TeamTaskStatus::Completed;
            }
            "reopen" => {
                authorize_owner()?;
                if current.status != TeamTaskStatus::Completed {
                    return Err(TeamError::new(
                        "TEAM_TASK_INVALID_TRANSITION",
                        "only a completed task can reopen",
                    ));
                }
                next.status = TeamTaskStatus::Pending;
                next.owner_id = None;
                next.owner_name = None;
            }
            "reassign" => {
                if !lead {
                    return Err(TeamError::new(
                        "TEAM_LEAD_REQUIRED",
                        "only the Team Lead can reassign tasks",
                    ));
                }
                if !matches!(current.status, TeamTaskStatus::Pending | TeamTaskStatus::InProgress) {
                    return Err(TeamError::new(
                        "TEAM_TASK_INVALID_TRANSITION",
                        "only a pending or in-progress task can be reassigned",
                    ));
                }
                match &req.owner {
                    Some(None) => {
                        next.status = TeamTaskStatus::Pending;
                        next.owner_id = None;
                        next.owner_name = None;
                    }
                    Some(Some(owner_name)) => {
                        let owner_name = required_text(owner_name, "owner", 120)?;
                        if !task_ready(store, &current) {
                            return Err(TeamError::new(
                                "TEAM_TASK_BLOCKED",
                                format!("team task \"{}\" is blocked", current.id),
                            ));
                        }
                        next.status = TeamTaskStatus::InProgress;
                        next.owner_id = Some(owner_name.clone());
                        next.owner_name = Some(owner_name);
                    }
                    None => {
                        return Err(TeamError::new(
                            "TEAM_INVALID_ARGUMENT",
                            "reassign requires owner (a name or null to unassign)",
                        ));
                    }
                }
            }
            "delete" => {
                authorize_owner()?;
                if let Some(dependent) = store.tasks.iter().find(|t| {
                    t.status != TeamTaskStatus::Deleted
                        && t.id != current.id
                        && t.blocked_by.contains(&current.id)
                }) {
                    return Err(TeamError::new(
                        "TEAM_TASK_HAS_DEPENDENTS",
                        format!("team task \"{}\" still blocks \"{}\"", current.id, dependent.id),
                    ));
                }
                next.status = TeamTaskStatus::Deleted;
            }
            other => {
                return Err(TeamError::new(
                    "TEAM_INVALID_ARGUMENT",
                    format!("unsupported task action {other:?}"),
                ))
            }
        }
        next.id = current.id.clone();
        next.revision = current.revision + 1;
        next.updated_at_ms = now_ms().max(current.updated_at_ms + 1);
        assert_graph_candidate(&store.tasks, &next)?;
        let view = project_view(&store.tasks, &next);
        store.tasks[idx] = next;
        save_json(&board_path(root), store).map_err(TeamError::internal)?;
        Ok(view)
    })
}

/// Convenience claim used by CLI/TUI/GUI one-click actions.
pub fn claim(root: &str, caller: &str, task_id: &str, expected_revision: u64) -> Result<serde_json::Value, TeamError> {
    update(
        root,
        caller,
        &TeamUpdateRequest {
            task_id: task_id.to_string(),
            expected_revision,
            action: "claim".into(),
            ..Default::default()
        },
    )
}

impl Default for TeamUpdateRequest {
    fn default() -> Self {
        Self {
            task_id: String::new(),
            expected_revision: 0,
            action: String::new(),
            subject: None,
            description: None,
            blocked_by: None,
            write_scopes: None,
            owner: None,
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
        dir
    }

    fn claim_req(id: &str, rev: u64) -> TeamUpdateRequest {
        TeamUpdateRequest { task_id: id.into(), expected_revision: rev, action: "claim".into(), ..Default::default() }
    }

    #[test]
    fn create_dag_ready_claim_complete_and_dependents() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("dag");
        let a = create("root1", "Design API", "write the spec", &[], &["src/api".into()]).unwrap();
        assert_eq!(a["id"], "task-1");
        assert_eq!(a["status"], "pending");
        assert_eq!(a["ready"], true);
        let b = create("root1", "Implement API", "code it", &["task-1".into()], &["src/api/v2".into()]).unwrap();
        assert_eq!(b["id"], "task-2");
        assert_eq!(b["ready"], false);

        // Blocked task cannot be claimed.
        let err = claim("root1", "agent-1", "task-2", 1).unwrap_err();
        assert_eq!(err.code, "TEAM_TASK_BLOCKED");

        let claimed = claim("root1", "agent-1", "task-1", 1).unwrap();
        assert_eq!(claimed["status"], "in_progress");
        assert_eq!(claimed["owner"], "agent-1");
        assert_eq!(claimed["revision"], 2);

        // Another member cannot claim someone else's task.
        let err = claim("root1", "agent-2", "task-1", 2).unwrap_err();
        assert_eq!(err.code, "TEAM_TASK_ALREADY_CLAIMED");

        let done = update(
            "root1",
            "agent-1",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 2,
                action: "complete".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(done["status"], "completed");

        // Now task-2 is ready and claimable.
        let listed = list("root1", &TeamListFilter { ready: Some(true), ..Default::default() }).unwrap();
        assert_eq!(listed["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(listed["tasks"][0]["id"], "task-2");
        let c2 = claim("root1", "agent-2", "task-2", 1).unwrap();
        assert_eq!(c2["status"], "in_progress");
        // Write scope overlap is advisory and reported.
        assert!(c2["writeScopeWarnings"].as_array().unwrap().is_empty() || c2["writeScopeWarnings"].as_array().unwrap().iter().all(|w| w.as_str().unwrap().contains("task-1")));
    }

    #[test]
    fn dependency_cycle_missing_duplicate_and_delete_with_dependents_are_refused() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("graph");
        create("r", "a", "a", &[], &[]).unwrap();
        create("r", "b", "b", &[], &[]).unwrap();
        // Duplicate blocker.
        let err = create("r", "c", "c", &["task-1".into(), "task-1".into()], &[]).unwrap_err();
        assert_eq!(err.code, "TEAM_INVALID_ARGUMENT");
        // Missing blocker.
        let err = create("r", "c", "c", &["task-99".into()], &[]).unwrap_err();
        assert_eq!(err.code, "TEAM_TASK_NOT_FOUND");
        // Cycle: task-1 blocked by task-2, then set task-2 blocked by task-1.
        let t2 = update(
            "r",
            "root",
            &TeamUpdateRequest {
                task_id: "task-2".into(),
                expected_revision: 1,
                action: "set_dependencies".into(),
                blocked_by: Some(vec!["task-1".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(t2["blockedBy"][0], "task-1");
        let err = update(
            "r",
            "root",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 1,
                action: "set_dependencies".into(),
                blocked_by: Some(vec!["task-2".into()]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "TEAM_TASK_DEPENDENCY_CYCLE");
        // Deleting a blocker with an active dependent is refused.
        let err = update(
            "r",
            "root",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 1,
                action: "delete".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "TEAM_TASK_HAS_DEPENDENTS");
    }

    #[test]
    fn stale_revision_and_concurrent_claims_have_one_winner() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("race");
        create("race-root", "only one", "claim race", &[], &[]).unwrap();
        let root = "race-root";
        let handles: Vec<_> = (0..8)
            .map(|i| {
                std::thread::spawn(move || {
                    claim(root, &format!("agent-{i}"), "task-1", 1).map(|_| format!("agent-{i}"))
                })
            })
            .collect();
        let mut winners = Vec::new();
        let mut codes = Vec::new();
        for h in handles {
            match h.join().unwrap() {
                Ok(name) => winners.push(name),
                Err(e) => codes.push(e.code),
            }
        }
        assert_eq!(winners.len(), 1, "exactly one concurrent claim may win");
        assert_eq!(codes.len(), 7);
        assert!(codes.iter().all(|c| c == "TEAM_TASK_STALE_REVISION" || c == "TEAM_TASK_ALREADY_CLAIMED"));
        let winner = &winners[0];
        let done = update(
            root,
            winner,
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 2,
                action: "complete".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(done["status"], "completed");
    }

    #[test]
    fn write_scope_validation_owner_actions_and_reopen() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _dir = isolate("scopes");
        let bad = ["/abs", "../x", "a//b", "C:\\x", "a/./b"];
        for b in bad {
            let err = create("s", "t", "d", &[], &[b.to_string()]).unwrap_err();
            assert_eq!(err.code, "TEAM_INVALID_WRITE_SCOPE", "scope {b}");
        }
        create("s", "t", "d", &[], &["src\\a/".into(), "./src/a".into()]).unwrap();
        let v = get("s", "task-1").unwrap();
        assert_eq!(v["writeScopes"], serde_json::json!(["src/a"]));

        // Only the owner or root may edit/complete; root can reassign.
        let err = update(
            "s",
            "agent-9",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 1,
                action: "edit".into(),
                subject: Some("new".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "TEAM_TASK_UNAUTHORIZED");
        let reassigned = update(
            "s",
            "root",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 1,
                action: "reassign".into(),
                owner: Some(Some("agent-1".into())),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(reassigned["status"], "in_progress");
        assert_eq!(reassigned["owner"], "agent-1");
        let completed = update(
            "s",
            "agent-1",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 2,
                action: "complete".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(completed["status"], "completed");
        let reopened = update(
            "s",
            "agent-1",
            &TeamUpdateRequest {
                task_id: "task-1".into(),
                expected_revision: 3,
                action: "reopen".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(reopened["status"], "pending");
        assert!(reopened.get("owner").is_none());
    }
}
