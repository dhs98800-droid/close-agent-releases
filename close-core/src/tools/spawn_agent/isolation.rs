use super::*;

// ---------------------------------------------------------------------------
// Per-child worktrees (parallel isolation)
//
// Two sub-agents editing one checkout overwrite each other's files and fight
// over .git/index -- a child running "cargo test" can leave the parent's tree
// half-built. When a batch dispatches SEVERAL children from inside a git
// working tree, each child therefore gets its own worktree, its own branch and
// its own cwd. Everything else keeps the historical shared-cwd behaviour:
//
// - a single child cannot collide with anyone, so no branch is created for it;
// - outside a git working tree there is nothing to fork from;
// - a worktree that cannot be created DEGRADES to the shared cwd and says so
//   in the result -- one unusable checkout never fails the whole dispatch;
// - a created worktree is KEPT by default (inspectable, mergeable) and removed
//   only on an explicit "worktree_cleanup: true", always with force = false, so
//   a child's uncommitted or untracked work survives a cleanup.
//
// The worktrees live under <data>/worktrees/, never inside the user's checkout,
// so creating one never dirties "git status".
// ---------------------------------------------------------------------------

/// Directory holding every worktree this tool creates.
pub(super) fn worktree_root() -> PathBuf {
    crate::journal::data_root().join("worktrees")
}

/// The repository to fork worktrees from, or None when this batch must keep the
/// shared cwd.
///
/// Both conditions are required: at least TWO sub-tasks (`task_count >= 2`) and
/// a cwd inside a git working tree (`worktree::repo_root`). A bare repository
/// has no working tree, so it returns None as well.
pub(super) fn isolation_repo(cwd: &Path, task_count: usize) -> Option<PathBuf> {
    if task_count < 2 {
        return None;
    }
    worktree::repo_root(cwd)
}

impl ChildIsolation {
    /// Isolation was not attempted for this child.
    pub(super) fn shared() -> Self {
        Self {
            worktree: None,
            line: None,
        }
    }
}

/// Create this child's worktree, degrading to the shared cwd on failure.
///
/// Never returns Err: a git failure (unknown base, path taken, git missing) must
/// not fail the dispatch -- it only changes where the child runs and what the
/// parent reads about it. The base is the repository's HEAD commit, so a child
/// starts from the last commit, NOT from the parent's uncommitted edits.
pub(super) fn isolate_child(
    repo: &Path,
    root: &Path,
    shared_cwd: &Path,
    child_id: &str,
) -> ChildIsolation {
    let path = root.join(child_id);
    match worktree::create(repo, &WorktreeSpec::new(repo, child_id, "HEAD", path)) {
        Ok(wt) => ChildIsolation {
            line: Some(format!(
                "worktree: branch {} at {} (base {})",
                wt.branch,
                wt.path.display(),
                wt.head.chars().take(8).collect::<String>()
            )),
            worktree: Some(wt),
        },
        Err(e) => ChildIsolation {
            line: Some(format!(
                "worktree unavailable ({e}); this sub-agent ran in the shared cwd {}",
                shared_cwd.display()
            )),
            worktree: None,
        },
    }
}

/// Remove a worktree this tool created, NEVER forcing.
///
/// `remove` refuses a dirty or locked checkout and names the offending files, so
/// a child's uncommitted (or untracked) work cannot be destroyed by a cleanup
/// that was only asked to tidy up. A refusal is reported to the caller; it is
/// never retried with force.
pub(super) fn cleanup_worktree(wt: &Worktree) -> std::result::Result<(), String> {
    wt.remove(false).map_err(|e| e.to_string())?;
    // v3.1.2 (P2-12): git worktree remove leaves the close/wt/* branch behind.
    // Delete it too, with -d (refuses if it holds unmerged commits), so a
    // cleaned batch leaves neither .git/worktrees entries nor branches.
    let out = std::process::Command::new("git")
        .args(["branch", "-d", &wt.branch])
        .current_dir(&wt.repo)
        .output()
        .map_err(|e| format!("remove branch {}: {e}", wt.branch))?;
    if !out.status.success() {
        return Err(format!(
            "branch {} kept: {}",
            wt.branch,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

impl TokenLink {
    pub(super) fn start(
        token: CancelToken,
        child_cancel: Arc<AtomicBool>,
        child_task_id: String,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                if token.is_cancelled() {
                    child_cancel.store(true, Ordering::SeqCst);
                    crate::process_registry::request_cancel_task(&child_task_id);
                    let killed = crate::process_registry::kill_processes_for_task(&child_task_id);
                    tracing::warn!(
                        subagent = %child_task_id,
                        killed_processes = killed,
                        "pooled sub-agent cancelled (batch stop or its own deadline); its processes were killed"
                    );
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    /// The child returned on its own: stop watching and reap the watcher.
    pub(super) fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(super) fn child_end_from_result(result: Result<String, String>) -> ChildEnd {
    match result {
        Ok(text) => ChildEnd::Done(text),
        Err(reason) => match reason.strip_prefix(CANCELLED_RESULT_PREFIX) {
            Some(detail) => ChildEnd::Stopped(detail.trim().to_string()),
            None => ChildEnd::Failed(reason),
        },
    }
}

/// Render the per-child sections, keeping the pre-pool text format:
/// "=== Sub-agent N ===" for a result, "=== Sub-agent N ERROR ===" for a
/// failure, in submission order, with the isolation line under the header.
pub(super) fn render_sections(rows: &[ChildEndRow]) -> String {
    let mut combined = String::new();
    for row in rows {
        let header = match row.ended {
            ChildEnd::Done(_) => format!("=== Sub-agent {} ===", row.idx + 1),
            ChildEnd::Failed(_) => format!("=== Sub-agent {} ERROR ===", row.idx + 1),
            ChildEnd::Cancelled | ChildEnd::Stopped(_) => {
                format!("=== Sub-agent {} CANCELLED ===", row.idx + 1)
            }
        };
        combined.push_str(&header);
        combined.push('\n');
        if let Some(line) = row.isolation.as_deref() {
            combined.push('[');
            combined.push_str(line);
            combined.push(']');
            combined.push('\n');
        }
        match &row.ended {
            ChildEnd::Done(body) => combined.push_str(body),
            ChildEnd::Failed(reason) => {
                combined.push_str(&format!("sub-agent {}: {}", row.idx, reason))
            }
            ChildEnd::Cancelled => {
                combined.push_str("cancelled before it started (the batch was cancelled)")
            }
            ChildEnd::Stopped(reason) => {
                combined.push_str(&format!("sub-agent {}: {reason}", row.idx))
            }
        }
        combined.push('\n');
        combined.push('\n');
    }
    combined
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(self.0));
    }
}

/// Whether a child at `child_depth` must claim its own concurrency slot
/// (T-P1-28).
///
/// Only a child of the MAIN loop (depth 1) does. A grandchild (depth 2) runs
/// inside the slot its parent already holds — the parent is blocked waiting for
/// it, so with a cap of 1 (the default for a local model) asking for a second
/// slot deadlocked: the parent held the only one and waited for the child, the
/// child waited for a slot only the parent could release. `MAX_DEPTH` is 2, so
/// one slot covers at most two levels and the cap still bounds how many MODEL
/// STREAMS run at once.
pub(super) fn child_claims_slot(child_depth: u32) -> bool {
    child_depth <= 1
}

#[inline]
pub(super) fn release_slot() {
    RUNNING.fetch_sub(1, Ordering::SeqCst);
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        release_slot();
    }
}

/// v1.0.58 (A): wait for a free concurrency slot, then claim it. `None` cap =
/// unlimited (never blocks). Returns `None` after ~30s if the cap stays full.
/// This is a per-agent budget, NOT a batch limit — the caller spawns a thread
/// for every task and each waits here, so no task is ever dropped.
pub(super) fn acquire_slot_blocking(
    cap: Option<u32>,
    task_id: &str,
    cancel: &AtomicBool,
) -> Option<SlotGuard> {
    loop {
        match cap {
            None => {
                RUNNING.fetch_add(1, Ordering::SeqCst);
                return Some(SlotGuard);
            }
            Some(c) => {
                let current = RUNNING.load(Ordering::Relaxed);
                if current < c {
                    // Optimistic claim; retry if another thread won the race.
                    if RUNNING
                        .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return Some(SlotGuard);
                    }
                    continue;
                }
                // v1.0.90: NEVER fail a task because the cap is busy. The old
                // hard 30s deadline made queued tasks error out ("timed out
                // waiting for a concurrency slot") whenever the cap was small —
                // local models cap at 2-4 — which directly contradicted the
                // documented "tasks are never dropped". Waiting is now
                // unbounded; only a Stop gives up.
                //
                // v1.0.126 (review §16, test stability): the PROCESS-GLOBAL
                // `is_cancel_requested()` flag is not consulted here. It is set
                // by a Stop in ANY session (and by unrelated tests), so a queue
                // belonging to a healthy parent could be torn down by a stop
                // that had nothing to do with it. THIS call's own cancel flag is
                // set by its parent's Stop; the child's own id covers a
                // per-task stop. A global stop still reaches the child through
                // `is_cancel_requested_here()` once it starts running.
                if cancel.load(Ordering::Relaxed)
                    || crate::process_registry::is_task_cancelled(task_id)
                {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

/// P2-50 same family: private temp path next to the history file, unique per
/// process and call, so two writers never share one *.jsonl.tmp.
pub(super) fn history_tmp_path(path: &std::path::Path) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "history.jsonl".to_string());
    path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), nanos))
}

pub(super) fn history_path() -> std::path::PathBuf {
    crate::paths::data_root().join(HISTORY_FILE)
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Append this sub-agent's final state. Best-effort by design: a sub-agent that
/// did its work must not be reported as failed because a history line could
/// not be written.
pub(super) fn record_finished(task_id: &str) {
    let Some(entry) = live_get(task_id) else {
        return;
    };
    let tail: Vec<String> = entry.log.iter().rev().take(20).rev().cloned().collect();
    let record = serde_json::json!({
        "task_id": entry.task_id,
        "task": entry.task,
        "status": entry.status,
        "step": entry.step,
        "tool_calls": entry.tool_calls,
        "finished_at_ms": now_ms(),
        "report_path": entry.report_path,
        // R23-A: completed is per-conversation too, so the record must say which.
        "session": entry.session_id,
        "log": tail,
    });
    let path = history_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let line = format!("{record}\n");
    if let Err(e) = append_line(&path, &line) {
        tracing::warn!(error = %e, subagent = %task_id, "could not record a finished sub-agent");
    }
}

pub(super) fn append_line(path: &std::path::Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    let _guard = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())?;
    drop(file);
    // Trim only when the file has clearly outgrown the cap: rewriting it on
    // every completion would turn a long run into a write storm.
    if let Ok(text) = std::fs::read_to_string(path) {
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if lines.len() > HISTORY_CAP * 2 {
            let keep = &lines[lines.len() - HISTORY_CAP..];
            let mut out = keep.join("\n");
            out.push('\n');
            // P2-50 same family: a fixed *.jsonl.tmp is shared by every process
            // that writes this history (GUI + CLI). Use a private temp name in
            // the same directory so two writers can never interleave one file.
            let tmp = history_tmp_path(path);
            std::fs::write(&tmp, out)?;
            if let Err(e) = std::fs::rename(&tmp, path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
    }
    Ok(())
}

/// The recorded finished sub-agents, newest first. A line that does not parse
/// is skipped: a half-written last line (the process died mid-append) must not
/// hide the 36 good ones above it.
pub fn finished_history() -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(history_path()) else {
        return Vec::new();
    };
    let mut out: Vec<serde_json::Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    if out.len() > HISTORY_CAP {
        out = out.split_off(out.len() - HISTORY_CAP);
    }
    out.reverse();
    out
}

/// R23-A: the recorded sub-agents of ONE conversation, newest first.
///
/// v3.0.3 B-04 returned records written before the `session` field existed in
/// every conversation's list (flagged `session_unknown`). R27: that put an
/// earlier conversation's finished work — "Done · two", "Done · one" — on a
/// brand-new chat's screen, so such a record belongs to NO conversation's list.
/// It is counted by `unknown_session_count()` and listed only by
/// `unknown_session_records()`, behind the UI's unknown-session row.
pub fn finished_history_for(session: &str) -> Vec<serde_json::Value> {
    if session.is_empty() {
        return Vec::new();
    }
    finished_history()
        .into_iter()
        .filter(|record| record_owner(record) == session)
        .collect()
}

/// The conversation a history record names, or "" when it names none. A missing
/// field, JSON null and a non-string value all mean "no conversation".
pub(super) fn record_owner(record: &serde_json::Value) -> &str {
    record.get("session").and_then(|s| s.as_str()).unwrap_or("")
}

/// v3.0.3 R27: records that belong to no conversation (written before the
/// `session` field existed). The records are handed out only when the user
/// opens unknown sessions; nothing migrates them on its own.
pub fn unknown_session_records() -> Vec<serde_json::Value> {
    finished_history()
        .into_iter()
        .filter(|r| record_owner(r).is_empty())
        .collect()
}

/// v3.0.3 B-04 / R27: how many records name no conversation. Drives the
/// unknown session (N) row; the per-conversation list never contains them.
pub fn unknown_session_count() -> usize {
    unknown_session_records().len()
}

/// v3.0.3 R27: the user's Clear for the unknown session row. Removes ONLY records that
/// name no conversation; every record that names one, and every line that does
/// not parse, is kept in its original order. Reads never rewrite the file —
/// this runs only when the user asks.
pub fn clear_unknown_session_records() -> std::io::Result<usize> {
    let path = history_path();
    let _guard = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut kept = String::with_capacity(text.len());
    let mut removed = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let unknown = match serde_json::from_str::<serde_json::Value>(line) {
            Ok(v) => record_owner(&v).is_empty(),
            // A half-written line belongs to nobody, but a button that says
            // "clear the unknown sessions" must not delete data it cannot read.
            Err(_) => false,
        };
        if unknown {
            removed += 1;
        } else {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    if removed == 0 {
        return Ok(0);
    }
    let tmp = history_tmp_path(&path);
    std::fs::write(&tmp, kept)?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(removed)
}

/// P12 task 3: write a sub-agent report with a table of contents and `##`
/// sections to `<data_root>/reports/<task_id>.md`.
pub(super) fn write_report(
    task_id: &str,
    task: &str,
    answer: &str,
    steps: usize,
    tool_calls: usize,
    duration_ms: u64,
) -> anyhow::Result<std::path::PathBuf> {
    let dir = crate::journal::data_root().join("reports");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{task_id}.md"));
    let body = format!(
        "# Sub-agent report\n\n## Contents\n- [Task](#task)\n- [Conclusion](#conclusion)\n- [Metadata](#metadata)\n\n## Task\n{task}\n\n## Conclusion\n{answer}\n\n## Metadata\n- steps: {steps}\n- tool_calls: {tool_calls}\n- duration_ms: {duration_ms}\n"
    );
    std::fs::write(&path, body)?;
    Ok(path)
}

/// First non-empty line of a multi-line text, truncated to `max` chars.
pub(super) fn first_line(text: &str, max: usize) -> String {
    text.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(max)
        .collect()
}

/// Last non-empty line of a multi-line text, truncated to `max` chars.
pub(super) fn last_line(text: &str, max: usize) -> String {
    text.lines()
        .map(|l| l.trim())
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(max)
        .collect()
}
