use super::*;

pub(super) fn store() -> &'static Mutex<Option<HashMap<String, Plan>>> {
    &STORE
}

pub(super) fn ledger_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_LEDGER_DIR.with(|d| d.borrow().clone()) {
        return dir;
    }
    crate::paths::plans_dir().join("ledger")
}

/// Persistence is on in a real build, and in a unit test only when that test
/// opted into a temp dir (see TEST_LEDGER_DIR).
pub(super) fn persist_enabled() -> bool {
    #[cfg(test)]
    {
        TEST_LEDGER_DIR.with(|d| d.borrow().is_some())
    }
    #[cfg(not(test))]
    {
        true
    }
}

pub(super) fn ledger_path(task_id: &str) -> PathBuf {
    let safe: String = task_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    ledger_dir().join(format!("{safe}.json"))
}

pub(super) fn load_from_disk(task_id: &str) -> Option<Plan> {
    if !persist_enabled() {
        return None;
    }
    let path = ledger_path(task_id);
    // v3.0.6 (issue-32): a read error and a corrupt file both used to return
    // None, which the caller reads as "this task has no plan" — and the next
    // save then OVERWROTE the old plan. The read error is logged; the corrupt
    // file is moved aside first, so the only copy of a damaged plan survives.
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "the plan ledger could not be READ; this task starts from an empty plan"
            );
            return None;
        }
    };
    let plan: Plan = match serde_json::from_str(&raw) {
        Ok(plan) => plan,
        Err(e) => {
            let quarantine = path.with_extension("json.corrupt");
            let moved = std::fs::rename(&path, &quarantine);
            tracing::warn!(
                path = %path.display(),
                quarantine = %quarantine.display(),
                moved = moved.is_ok(),
                error = %e,
                "the plan ledger is unreadable; it was moved aside so a new plan cannot silently destroy it"
            );
            return None;
        }
    };
    if plan.version != LEDGER_VERSION {
        // An older shape is not silently re-interpreted: a plan whose evidence
        // pointers mean something else is worse than no plan at all.
        // v3.1.2 (P2-23): move it aside like a corrupt ledger before returning
        // None. The next save overwrites the ledger path; without quarantine
        // the only copy of the old-version plan was destroyed.
        let quarantine = path.with_extension(format!("json.v{}", plan.version));
        let moved = std::fs::rename(&path, &quarantine);
        tracing::warn!(
            task = task_id,
            found = plan.version,
            want = LEDGER_VERSION,
            quarantine = %quarantine.display(),
            moved = moved.is_ok(),
            "plan ledger version mismatch; old ledger moved aside, starting a fresh plan"
        );
        return None;
    }
    Some(plan)
}

pub(super) fn save_to_disk(plan: &Plan) {
    if plan.task_id.is_empty() || !persist_enabled() {
        return;
    }
    let dir = ledger_dir();
    // v3.0.6 (issue-32): all four early returns here used to be SILENT, so a
    // plan that never reached the disk looked exactly like one that did — until
    // a restart showed an empty board.
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(dir = %dir.display(), error = %e, "the plan ledger directory cannot be created; this turn's plan is memory-only");
        return;
    }
    let json = match serde_json::to_string_pretty(plan) {
        Ok(json) => json,
        Err(e) => {
            tracing::warn!(task = %plan.task_id, error = %e, "the plan ledger cannot be serialised; not saved");
            return;
        }
    };
    // Atomic: a reader never sees a half-written ledger. A torn file would
    // silently reset progress, which is the exact failure this module prevents.
    let path = ledger_path(&plan.task_id);
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json) {
        tracing::warn!(path = %tmp.display(), error = %e, "the plan ledger temp file cannot be written; not saved");
        return;
    }
    // Atomic where the platform lets one call replace a file. Windows does not:
    // there, rename fails when the destination exists, and the old code just
    // dropped the temp file — so the SECOND and every later save silently kept
    // the FIRST revision on disk (memory was right, a restart was wrong). One
    // retry through a delete covers that without a cfg branch and without
    // giving up atomicity anywhere it exists.
    if let Err(first) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&path);
        if let Err(second) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            tracing::warn!(
                first = %first,
                second = %second,
                path = %path.display(),
                "the plan ledger could not be replaced on disk"
            );
        }
    }
}

/// Load the plan for a task id, from memory, else from disk.
pub fn plan_for(task_id: &str) -> Option<Plan> {
    if task_id.is_empty() {
        return None;
    }
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(plan) = map.get(task_id) {
        return Some(plan.clone());
    }
    let plan = load_from_disk(task_id)?;
    map.insert(task_id.to_string(), plan.clone());
    Some(plan)
}

/// Store (and persist) a plan.
pub fn store_plan(plan: Plan) {
    if plan.task_id.is_empty() {
        return;
    }
    save_to_disk(&plan);
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(plan.task_id.clone(), plan);
}

/// Look up (or create) the checklist for a task id — the 3.0.5 view.
pub fn list_for(task_id: &str) -> TodoList {
    match plan_for(task_id) {
        Some(plan) => TodoList {
            items: plan
                .items
                .iter()
                .map(|i| TodoItem {
                    content: i.content.clone(),
                    status: i.status,
                })
                .collect(),
        },
        None => TodoList::default(),
    }
}

/// Replace the checklist wholesale (session load / replay).
pub fn set_for(task_id: &str, list: TodoList) {
    let mut plan = plan_for(task_id).unwrap_or_else(|| Plan::new(task_id));
    let seq = plan.seq;
    plan.items = list
        .items
        .into_iter()
        .enumerate()
        .map(|(idx, item)| PlanItem {
            id: item_id(&item.content, idx),
            content: item.content,
            status: item.status,
            evidence: Vec::new(),
            watermark: seq,
            note: String::new(),
        })
        .collect();
    store_plan(plan);
}

/// Drop one plan (tests, and a session the user deleted).
pub fn reset(task_id: &str) {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = guard.as_mut() {
        map.remove(task_id);
    }
    let _ = std::fs::remove_file(ledger_path(task_id));
}

/// Drop every in-memory plan (tests only; files stay).
pub fn reset_all() {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = guard.as_mut() {
        map.clear();
    }
}

impl TaskScope {
    pub fn install(task_id: &str) -> Self {
        let previous = CURRENT_TASK.with(|c| c.borrow().clone());
        if !task_id.is_empty() {
            CURRENT_TASK.with(|c| *c.borrow_mut() = Some(task_id.to_string()));
        }
        Self { previous }
    }
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT_TASK.with(|c| *c.borrow_mut() = previous);
    }
}

/// Publish the turn's task id for this thread.
pub fn set_current_task(task_id: &str) {
    CURRENT_TASK.with(|c| {
        *c.borrow_mut() = if task_id.is_empty() {
            None
        } else {
            Some(task_id.to_string())
        }
    });
}

/// Clear the published id (turn end).
pub fn clear_current_task() {
    set_current_task("");
}

/// The task this thread is serving.
pub fn current_task() -> Option<String> {
    CURRENT_TASK.with(|c| c.borrow().clone())
}

/// Which task id a todo_write call belongs to.
///
/// The model is never told the real task id, so the id it sends is a guess; the
/// published one is authoritative while a turn is running. Outside a turn (a
/// test, a replay) the caller's own id is used, then "default".
pub fn resolve_task(from_model: &str) -> String {
    if let Some(current) = current_task() {
        return current;
    }
    let trimmed = from_model.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

// ─────────────────────── the loop's two entry points ────────────────────────

/// Record what one finished tool call really did. Called by the agent loop.
///
/// Only a plan that already exists is extended: a task that never used the todo
/// tool must not grow an empty ledger file for every turn.
pub fn observe(
    task_id: &str,
    tool: &str,
    args: &serde_json::Value,
    ok: bool,
    result: &str,
    changes: &[crate::journal::FileChange],
) {
    if task_id.is_empty() {
        return;
    }
    let actions = derive_actions(tool, args, ok, result, changes);
    if actions.is_empty() {
        return;
    }
    // v3.0.6 (issue-34): the actions are recorded inside the SAME lock that
    // reads the plan. Reading it out, appending in memory and writing it back
    // meant two concurrent calls could each keep only their own action.
    with_existing_plan_mut(task_id, |plan| {
        for (kind, target, detail) in &actions {
            plan.push_action(*kind, tool, target, ok, detail);
        }
    });
}

/// The block to inject into the next request, if this task has a plan.
pub fn prompt_block_for(task_id: &str) -> Option<String> {
    let plan = plan_for(task_id)?;
    if plan.items.is_empty() {
        return None;
    }
    Some(plan.render_block())
}

/// Read, modify and persist one plan under a SINGLE lock.
///
/// v3.0.6 (issue-34): plan_for and store_plan each take the lock on their own,
/// so two writers of the same task (a parallel tool block, a sub-agent) could
/// both read the same plan and write it back whole — the later write silently
/// dropped the earlier one's actions, its evidence, and any step it completed.
/// The whole read-modify-write now happens inside one critical section.
pub(super) fn with_plan_mut<T>(task_id: &str, f: impl FnOnce(&mut Plan) -> T) -> Option<T> {
    if task_id.is_empty() {
        return None;
    }
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if !map.contains_key(task_id) {
        let loaded = load_from_disk(task_id).unwrap_or_else(|| Plan::new(task_id));
        map.insert(task_id.to_string(), loaded);
    }
    let plan = map.get_mut(task_id)?;
    let out = f(plan);
    save_to_disk(plan);
    Some(out)
}

/// The same critical section, but it does NOT invent a plan: a task that never
/// used the todo tool must not grow a ledger file for every turn.
pub(super) fn with_existing_plan_mut<T>(
    task_id: &str,
    f: impl FnOnce(&mut Plan) -> T,
) -> Option<T> {
    if task_id.is_empty() {
        return None;
    }
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if !map.contains_key(task_id) {
        let loaded = load_from_disk(task_id)?;
        map.insert(task_id.to_string(), loaded);
    }
    let plan = map.get_mut(task_id)?;
    let out = f(plan);
    save_to_disk(plan);
    Some(out)
}

/// Apply one todo_write request, persist it, and return the report.
pub fn write(task_id: &str, req: PlanRequest) -> Result<ApplyReport, Refused> {
    let mut result = Err(Refused {
        message: "todo_write: this run has no task scope, so there is nowhere to store the plan"
            .to_string(),
    });
    with_plan_mut(task_id, |plan| {
        result = plan.apply(&req);
    });
    result
}
