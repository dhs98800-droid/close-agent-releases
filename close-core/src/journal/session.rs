use super::*;

pub(super) fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

pub(super) fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// Effective per-file backup cap (`CLOSE_UNDO_MAX_FILE_BYTES`).
pub fn max_journal_file_bytes() -> u64 {
    env_u64("CLOSE_UNDO_MAX_FILE_BYTES", MAX_JOURNAL_FILE_BYTES)
}

/// Effective per-operation snapshot cap (`CLOSE_UNDO_MAX_SNAPSHOT_FILES`).
pub fn max_snapshot_files() -> usize {
    env_usize("CLOSE_UNDO_MAX_SNAPSHOT_FILES", MAX_SNAPSHOT_FILES)
}

/// Application data root for the undo store. Delegates to [`crate::paths`] so
/// there is exactly one implementation of the platform rules.
pub fn data_root() -> PathBuf {
    crate::paths::data_root()
}

/// Per-task undo directory.
pub fn journal_dir(task_id: &str) -> PathBuf {
    crate::paths::journal_dir(task_id)
}

/// Per-task trash directory.
pub fn trash_dir(task_id: &str) -> PathBuf {
    crate::paths::trash_dir(task_id)
}

/// Attachments root (P8 task 3).
pub fn attachments_dir() -> PathBuf {
    crate::paths::attachments_dir()
}

/// P21 task 1: the plans directory for file-level design documents.
pub fn plans_dir() -> PathBuf {
    crate::paths::plans_dir()
}

/// P22 fix: resolve a relative "plans/xxx.md" path to the data directory's plans
/// folder (so the model can address plans by a simple relative path).
pub fn resolve_plans_path(path: &str) -> PathBuf {
    let p = path.replace('\\', "/");
    if p == "plans" {
        return plans_dir();
    }
    if let Some(rest) = p.strip_prefix("plans/") {
        // Reject traversal: only plain path components are allowed, so
        // "plans/../../x" cannot escape the plans directory.
        let rel: PathBuf = rest.split('/').filter(|s| !s.is_empty()).collect();
        let safe = rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        if safe && !rel.as_os_str().is_empty() {
            return plans_dir().join(rel);
        }
        return plans_dir();
    }
    PathBuf::from(path)
}

/// P21 task 2: the truncations directory for oversized tool outputs.
pub fn truncations_dir() -> PathBuf {
    data_root().join("truncations")
}

/// P21 task 2: if a tool output exceeds the threshold (>2000 lines / >50KB),
/// persist the full content to `<data>/truncations/<call_id>.txt` and return a
/// truncated preview. Otherwise return the output unchanged.
///
/// P25 task 3: the preview is a head+tail sample (first 25 + last 25 lines,
/// each line clipped at 240 chars) so the model can see how the output ENDS -
/// the exact place errors usually live.
///
/// v5.3.1: this legacy entry point does not know which tool produced the
/// output, so it keeps the old behaviour (truncations file only). Runtime call
/// sites use [maybe_truncate_output_for], which ALSO archives the full text in
/// the readable local archive.
pub fn maybe_truncate_output(result: &str, call_id: &str) -> String {
    truncate_output_inner(None, result, call_id)
}

/// v5.3.1: truncate an oversized output AND archive its full text locally.
///
/// The archive (`<data>/tool-outputs/<tool>-<call>-<sha>.txt`) is readable by
/// the agent's read-only tools without an approval prompt
/// (see [crate::tool_output_archive]), so the preview can point at a path the
/// model can actually read back. A tool named in the sensitive list is never
/// written to disk, neither here nor in truncations: the preview says so.
pub fn maybe_truncate_output_for(tool: &str, result: &str, call_id: &str) -> String {
    let trimmed = tool.trim();
    if trimmed.is_empty() {
        truncate_output_inner(None, result, call_id)
    } else {
        truncate_output_inner(Some(trimmed), result, call_id)
    }
}

fn truncate_output_inner(tool: Option<&str>, result: &str, call_id: &str) -> String {
    const MAX_LINES: usize = 2000;
    const MAX_BYTES: usize = 51200;
    const HEAD_LINES: usize = 25;
    const TAIL_LINES: usize = 25;
    const LINE_CLIP: usize = 240;
    // P1.9 (doc 12.3): redact secrets in EVERY tool result before it reaches the
    // model context / logs, so API keys and tokens never leak.
    let redacted = redact_secrets_preserving_payloads(result);
    // Screenshot/vision payloads embed base64 between IMAGE_DATA markers; the
    // per-line clip below would corrupt the image silently. Only a real payload
    // (a marker followed by a long base64 run) is passed through untouched; a
    // result that merely mentions the marker stays text and is truncated.
    if crate::output_truncate::carries_inline_payload(&redacted) {
        return redacted;
    }
    let lines = redacted.lines().count();
    let bytes = redacted.len();
    if lines <= MAX_LINES && bytes <= MAX_BYTES {
        return redacted;
    }
    let sensitive = tool
        .map(crate::tool_output_archive::is_sensitive_tool)
        .unwrap_or(false);
    let dir = truncations_dir();
    let path = dir.join(format!("{call_id}.txt"));
    // v3.1.2 (P2-10): a failed write used to be ignored while the banner still
    // promised "saved to <path>"; the model then read a file that never existed.
    // v5.3.1: a sensitive tool is never written to disk at all.
    let save_error = if sensitive {
        Some("the tool is marked sensitive".to_string())
    } else {
        match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, &redacted)) {
            Ok(()) => None,
            Err(e) => Some(e.to_string()),
        }
    };
    // v5.3.1: the readable local archive. `archive` itself refuses a sensitive
    // tool and any write failure, so a failure here never loses the preview.
    let archive_ref = match tool {
        Some(tool) if !sensitive && crate::tool_output_archive::archive_enabled() => {
            crate::tool_output_archive::archive(tool, call_id, &redacted)
        }
        _ => None,
    };

    fn clip(s: &str, cap: usize) -> String {
        let chars: Vec<char> = s.chars().collect();
        if chars.len() <= cap {
            return s.to_string();
        }
        let head: String = chars[..cap / 2].iter().collect();
        let tail: String = chars[chars.len() - cap / 2..].iter().collect();
        format!("{head}...<{} chars clipped>...{tail}", chars.len() - cap)
    }

    let all: Vec<&str> = redacted.lines().collect();
    let head_n = all.len().min(HEAD_LINES);
    let show_tail = all.len() > head_n + TAIL_LINES;
    let mut preview = String::new();
    for l in &all[..head_n] {
        preview.push_str(&clip(l, LINE_CLIP));
        preview.push('\n');
    }
    if show_tail {
        preview.push_str("\n... ...\n\n");
        for l in &all[all.len() - TAIL_LINES..] {
            preview.push_str(&clip(l, LINE_CLIP));
            preview.push('\n');
        }
    }
    // v3.1.2 (P2-10): the old banner carried mojibake (a broken CJK marker) and
    // claimed a save that may have failed. State the truth in plain text.
    // v5.3.1: name the readable archive when one was written.
    let banner = if sensitive {
        format!(
            "[Truncated: output exceeded the limit ({lines} lines / {bytes} bytes). The output of this tool is marked sensitive, so the full content was not written to disk; only this preview is available.]"
        )
    } else {
        match (&archive_ref, &save_error) {
            (Some(reference), None) => format!(
                "[Truncated: output exceeded the limit ({lines} lines / {bytes} bytes). The full content was saved to {path}. A readable copy is archived at {archive} - read it back with read_file (offset/limit) or grep_files.]",
                path = path.display(),
                archive = reference.path.display()
            ),
            (Some(reference), Some(_)) => format!(
                "[Truncated: output exceeded the limit ({lines} lines / {bytes} bytes). A readable copy is archived at {archive} - read it back with read_file (offset/limit) or grep_files.]",
                archive = reference.path.display()
            ),
            (None, None) => format!(
                "[Truncated: output exceeded the limit ({lines} lines / {bytes} bytes). The full content was saved to {path}. Read it back with read_file offset/limit, or use grep for exact search.]",
                path = path.display()
            ),
            (None, Some(e)) => format!(
                "[Truncated: output exceeded the limit ({lines} lines / {bytes} bytes). The full content could NOT be saved (writing {} failed: {e}); only this preview is available.]",
                path.display()
            ),
        }
    };
    format!(
        "{banner}\n\n--- first {head_n} / last {tail_n} lines ---\n{preview}",
        tail_n = if show_tail { TAIL_LINES } else { 0 },
    )
}

/// Redact secrets in the text around any real inline base64 payload, leaving
/// the base64 bytes themselves untouched (rewriting them would corrupt the
/// attachment). A result with no payload is redacted as a whole.
pub(super) fn redact_secrets_preserving_payloads(text: &str) -> String {
    let runs = crate::output_truncate::inline_payload_runs(text);
    if runs.is_empty() {
        return redact_secrets(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end) in runs {
        if start > cursor {
            out.push_str(&redact_secrets(&text[cursor..start]));
        }
        out.push_str(&text[start..end]);
        cursor = end;
    }
    if cursor < text.len() {
        out.push_str(&redact_secrets(&text[cursor..]));
    }
    out
}

/// Mask common secret patterns in tool output (doc 12.3): API keys, bearer
/// tokens, and `key=value` / `key: value` assignments for sensitive fields.
/// Applied to every tool result before it reaches the model.
pub fn redact_secrets(text: &str) -> String {
    // v3.1.2 (P2-9): there is NO byte short-circuit any more. The old whitelist
    // (k/t/s/p/a/A/B/=/:) missed a credential like "SK-123456789012345678"
    // (upper-case SK + digits), and also xoxb-/eyJ- shapes without those
    // letters, so those secrets were returned verbatim while the regexes below
    // would have masked them.
    let mut out = text.to_string();
    // API keys: sk-... / AKIA... / eyJ... (JWT) — long alnum tokens.
    for pat in [
        r"(?i)\bsk-[a-z0-9_\-]{12,}\b",
        r"(?i)\bAKIA[a-z0-9]{16,}\b",
        r"(?i)\beyj[a-z0-9_\-]{20,}\.[a-z0-9_\-]{10,}\.[a-z0-9_\-]{10,}\b",
        r"(?i)\bbearer\s+[a-z0-9._\-]{12,}\b",
        r"(?i)\bxox[baprs]-[a-z0-9\-]{20,}\b",
    ] {
        out = mask_pattern(&out, pat);
    }
    // v3.0.6 (P0-B): a credential that names its scheme loses the WHOLE token.
    // "Authorization: Bearer abc" used to become "Authorization: *** abc" - the
    // header word masked, the secret left in clear, on a line that then LOOKS
    // redacted. That is worse than no redaction at all.
    out = mask_keep(out, r"(?i)\b(bearer|basic)\s+([a-z0-9._~+/=\-]+)");
    // key: value where the KEY names a credential. The value is consumed whole
    // (to the end of its line, or inside its quotes): masking only the first
    // word is exactly the leak this fixes.
    for key in SECRET_KEYS {
        let k = regex::escape(key);
        // JSON / quoted shape: "api_key": "value"
        out = mask_quoted(out, &format!(r#"(?i)("[^"]*{k}[^"]*"\s*:\s*")([^"]*)(")"#));
        // Header shape: the value runs to the end of its line.
        out = mask_keep(out, &format!(r"(?im)^(\s*{k}\s*[:=]\s*)(.*)$"));
        // Inline shape (env dump, URL query): key=value up to a delimiter.
        out = mask_keep(out, &format!(r#"(?i)(\b{k}\s*=\s*)([^\s&,;"'<>]+)"#));
    }
    out
}

/// Replace every match with its first group followed by the redaction marker.
///
/// The marker is fixed text, never a prefix of the secret: a "first four
/// characters" marker leaks the start of the credential.
pub(super) fn mask_keep(text: String, regex: &str) -> String {
    let Ok(re) = regex::Regex::new(regex) else {
        return text;
    };
    re.replace_all(&text, |caps: &regex::Captures| {
        format!("{}***REDACTED***", &caps[1])
    })
    .into_owned()
}

/// Mask the middle of a group1 / value / group3 match (a quoted pair).
pub(super) fn mask_quoted(text: String, regex: &str) -> String {
    let Ok(re) = regex::Regex::new(regex) else {
        return text;
    };
    re.replace_all(&text, |caps: &regex::Captures| {
        format!("{}***REDACTED***{}", &caps[1], &caps[3])
    })
    .into_owned()
}

pub(super) fn mask_pattern(text: &str, regex: &str) -> String {
    let Ok(re) = regex::Regex::new(regex) else {
        return text.to_string();
    };
    // The marker is fixed text: NOT a prefix of the secret. Keeping the first
    // four characters (what this did before v3.0.6) still leaked the head of
    // every `sk-...` key, AKIA id and JWT into every log line.
    re.replace_all(text, "***REDACTED***").into_owned()
}

/// P12 task 4: append a one-line audit record to `<data_root>/audit.log`
/// (best-effort; never fails the caller).
pub fn append_audit(message: &str) {
    append_audit_at(&data_root(), message);
}

/// Root-scoped [`append_audit`], so tests (and the startup prune, which is
/// handed an explicit root) never write into the real audit log.
pub fn append_audit_at(root: &Path, message: &str) {
    let path = root.join("audit.log");
    let ts = chrono::Utc::now().to_rfc3339();
    let line = format!("[{ts}] {message}\n");
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Set the current task id (called at the start of each agent task).
pub fn set_current_task(task_id: &str) {
    CURRENT_TASK.with(|t| *t.borrow_mut() = task_id.to_string());
}

impl Drop for TaskIdGuard {
    fn drop(&mut self) {
        CURRENT_TASK.with(|t| *t.borrow_mut() = self.previous.clone());
    }
}

/// Install \`task_id\` as the current journal task for this thread's scope.
pub fn enter_task(task_id: &str) -> TaskIdGuard {
    let previous = CURRENT_TASK.with(|t| t.borrow().clone());
    CURRENT_TASK.with(|t| *t.borrow_mut() = task_id.to_string());
    TaskIdGuard { previous }
}

/// The current task id (may be empty when not inside an agent task).
pub fn current_task() -> String {
    CURRENT_TASK.with(|t| t.borrow().clone())
}

pub(super) fn with_task_sessions<R>(
    f: impl FnOnce(&mut std::collections::HashMap<String, String>) -> R,
) -> R {
    let mut guard = TASK_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(std::collections::HashMap::new))
}

/// Record which conversation a task belongs to. Call this when a task starts,
/// before any mutating tool runs.
pub fn set_task_session(task_id: &str, session: &str) {
    with_task_sessions(|m| {
        m.insert(task_id.to_string(), session.to_string());
    });
    // v1.0.95 (audit BUG-01): persist it. Startup cleanup must know which
    // conversation a task directory belongs to; without that it can only guess
    // from timestamps, and guessing is what used to delete another
    // conversation's rollback data.
    persist_task_sessions_to(&data_root());
}

/// The conversation recorded for `task_id`, if known in this process.
pub fn task_session(task_id: &str) -> Option<String> {
    with_task_sessions(|m| m.get(task_id).cloned())
}

/// v1.0.90: drop a task's session mapping once it has finished.
///
/// Sub-agents are registered under their parent's session so a per-session
/// Stop can reach them; without this the map would grow for the life of the
/// process (one entry per sub-agent ever spawned).
pub fn forget_task_session(task_id: &str) {
    remove_task_session_local(task_id);
    persist_task_sessions_to(&data_root());
}

/// Drop a task's mapping from the in-process map only (no disk write).
pub(super) fn remove_task_session_local(task_id: &str) {
    with_task_sessions(|m| {
        m.remove(task_id);
    });
}

/// File holding the persisted task → conversation mapping.
pub fn session_store_path(root: &Path) -> PathBuf {
    root.join("task_sessions.json")
}

/// Write the in-process mapping to `root`'s store. Best effort: the mapping is
/// a convenience for scoped cleanup, never required for undo itself.
pub fn persist_task_sessions_to(root: &Path) {
    let snapshot = with_task_sessions(|m| m.clone());
    let Ok(json) = serde_json::to_vec(&snapshot) else {
        return;
    };
    let _ = std::fs::create_dir_all(root);
    let path = session_store_path(root);
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Merge `root`'s persisted mapping into the in-process map.
///
/// Merging (never clearing) keeps this safe to call repeatedly and safe to run
/// from tests that execute in parallel in one process: a freshly started app
/// has an empty map, so the result is identical to a clean load, while an
/// already-populated map only ever gains entries.
pub fn load_task_sessions_from(root: &Path) {
    let loaded: std::collections::HashMap<String, String> = std::fs::read(session_store_path(root))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    with_task_sessions(|m| {
        for (k, v) in loaded {
            m.entry(k).or_insert(v);
        }
    });
}

/// v1.0.68: every task id known to belong to `session`.
///
/// Used by the per-session Stop: the process registry books child processes
/// under the OWNING TASK id, so killing "this session's" commands means
/// resolving the session back to its tasks first.
pub fn tasks_for_session(session: &str) -> Vec<String> {
    with_task_sessions(|m| {
        m.iter()
            .filter(|(_, s)| s.as_str() == session)
            .map(|(t, _)| t.clone())
            .collect()
    })
}
