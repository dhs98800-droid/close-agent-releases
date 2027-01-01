use super::*;

use std::path::{Path, PathBuf};

/// v5.3.1: the GUI half of the session worktree feature.
///
/// A conversation may enter a git worktree of its own workspace and work
/// there; leaving it reports what changed and leaves the worktree on disk.
/// Nothing in this file ever merges anything: merging stays a separate,
/// explicit act the user triggers.
///
/// The state itself lives in close_core::session_worktree, which is
/// process-wide, so two conversations can be in two worktrees at once.
///
/// Every answer here is plain English. A session that is not in a worktree
/// is NOT an error: the route says so with `in_worktree: false` and keeps
/// going, because "not yet" is a normal state, not a failure.

/// The body of POST /api/worktree/enter.
#[derive(Deserialize, Default)]
pub(super) struct WorktreeEnterBody {
    /// The conversation that enters the worktree.
    #[serde(default)]
    pub session: String,
    /// The worktree name; it becomes the directory name in the pool.
    #[serde(default)]
    pub name: String,
    /// The branch to check out; empty means the Close worktree namespace.
    #[serde(default)]
    pub branch: String,
    /// The commit the worktree starts at; empty means HEAD.
    #[serde(default)]
    pub base_ref: String,
}

/// The body of POST /api/worktree/exit.
#[derive(Deserialize, Default)]
pub(super) struct WorktreeExitBody {
    /// The conversation that leaves its worktree.
    #[serde(default)]
    pub session: String,
}

/// The directory a session's tools resolve against.
///
/// This is the session's recorded working directory, else the configured
/// workspace, else the process directory. It is the base a worktree is
/// created from, and the checkout a session returns to when it leaves.
fn session_base_dir(state: &Arc<ServerState>, session: &str) -> PathBuf {
    let trimmed = session.trim();
    let workspace = crate::automation::session_workspace(
        state,
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        },
    );
    PathBuf::from(workspace)
}

/// One worktree, as the front end reads it.
fn worktree_json(
    session: &close_core::session_worktree::WorktreeSession,
    in_worktree: bool,
) -> serde_json::Value {
    serde_json::json!({
        "session_id": session.session_id,
        "path": session.path.to_string_lossy(),
        "branch": session.branch,
        "repo": session.repo.to_string_lossy(),
        "base_dir": session.base_dir.to_string_lossy(),
        "in_worktree": in_worktree,
    })
}

/// The same shape for a session that is NOT in a worktree.
///
/// The empty strings are the point: the front end must be able to render
/// "not in a worktree" without a special case, and must never be handed a
/// half-filled worktree.
fn no_worktree_json(session_id: &str, base_dir: &Path) -> serde_json::Value {
    serde_json::json!({
        "session_id": session_id,
        "path": "",
        "branch": "",
        "repo": "",
        "base_dir": base_dir.to_string_lossy(),
        "in_worktree": false,
    })
}

/// A worktree name is ONE directory name in the pool.
///
/// Separators and traversal are REFUSED (None) rather than rewritten: the
/// name becomes a path, and silently turning "../escape" into another name
/// would hide the mistake instead of telling the caller.
fn sanitize_worktree_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Turn a worktree failure into the HTTP answer the other routes use.
///
/// The core error already says what went wrong; this only picks the status
/// and keeps the message inside plain English.
fn worktree_error_response(err: &close_core::worktree::WorktreeError) -> Response {
    use close_core::worktree::WorktreeError as E;
    let (status, code, message) = match err {
        E::NotAGitRepo { path, detail } => (
            StatusCode::BAD_REQUEST,
            "not_a_git_repository",
            format!(
                "the session workspace '{path}' is not inside a git repository: {detail}"
            ),
        ),
        E::BadPath { path } => (
            StatusCode::BAD_REQUEST,
            "bad_worktree_path",
            format!("'{path}' is not a usable worktree path"),
        ),
        E::NotFound { path } => (
            StatusCode::NOT_FOUND,
            "worktree_not_found",
            format!("'{path}' is not a registered worktree of this repository"),
        ),
        E::PathExists { path } => (
            StatusCode::CONFLICT,
            "worktree_path_exists",
            format!("the worktree path '{path}' already exists"),
        ),
        E::BranchInUse { branch, path } => (
            StatusCode::CONFLICT,
            "branch_in_use",
            format!("the branch '{branch}' is already checked out at '{path}'"),
        ),
        E::UnknownBase { base, .. } => (
            StatusCode::BAD_REQUEST,
            "unknown_base_ref",
            format!("the base ref '{base}' does not name a commit"),
        ),
        E::UnknownBranch { branch, .. } => (
            StatusCode::BAD_REQUEST,
            "unknown_branch",
            format!("the branch '{branch}' does not exist"),
        ),
        E::BranchWouldReset { branch, .. } => (
            StatusCode::CONFLICT,
            "branch_would_reset",
            format!("the branch '{branch}' carries commits that are not in the requested base"),
        ),
        E::Git { argv, code, stderr } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "git_failed",
            format!("git {argv} failed (exit {code:?}): {stderr}"),
        ),
        E::Io { path, source } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "git_unavailable",
            format!("git could not be started in '{path}': {source}"),
        ),
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "worktree_failed",
            other.to_string(),
        ),
    };
    error_response(status, code, &ascii_message(&message))
}

/// GET /api/worktree?session=<id> - the session's worktree, plus every
/// session that is currently in one.
///
/// The session id is optional: without one the DEFAULT bucket is reported,
/// which is where a run with no conversation lands.
pub(super) async fn api_worktree_get(
    State(state): State<Arc<ServerState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let session = params.get("session").map(|s| s.trim()).unwrap_or("");
    let bucket = close_core::session_worktree::session_key(session);
    let base = session_base_dir(&state, session);
    let current = close_core::session_worktree::current(session);
    let in_worktree = current.is_some();
    let worktree = match &current {
        Some(found) => worktree_json(found, true),
        None => no_worktree_json(&bucket, &base),
    };
    let active: Vec<serde_json::Value> = close_core::session_worktree::active_sessions()
        .iter()
        .map(|found| worktree_json(found, true))
        .collect();
    // The pool is repository-local (.agents/worktrees); report it when the
    // session's workspace is inside a git repository.
    let pool_root = close_core::worktree::repo_root(&base)
        .map(|repo| {
            close_core::session_worktree::pool_root(&repo)
                .to_string_lossy()
                .to_string()
        })
        .unwrap_or_default();
    Json(serde_json::json!({
        "ok": true,
        "session": bucket,
        "in_worktree": in_worktree,
        "worktree": worktree,
        "active_sessions": active,
        "pool_root": pool_root,
    }))
    .into_response()
}

/// POST /api/worktree/enter - put the session into a worktree of its own
/// workspace, creating it or reusing an existing one.
pub(super) async fn api_worktree_enter(
    State(state): State<Arc<ServerState>>,
    BomJson(req): BomJson<WorktreeEnterBody>,
) -> Response {
    let session = req.session.trim().to_string();
    let bucket = close_core::session_worktree::session_key(&session);
    let base = session_base_dir(&state, &session);
    let raw_name = req.name.trim();
    let name = if raw_name.is_empty() {
        // No name given: derive one from the session id.
        sanitize_worktree_name(&bucket).unwrap_or_else(|| "session".to_string())
    } else {
        match sanitize_worktree_name(raw_name) {
            Some(name) => name,
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "bad_worktree_name",
                    "a worktree name is one plain directory name (no path separators, not . or ..)",
                );
            }
        }
    };
    match close_core::session_worktree::enter(&bucket, &base, &name, &req.branch, &req.base_ref) {
        Ok(found) => {
            tracing::info!(
                session = %bucket,
                path = %found.path.to_string_lossy(),
                "session entered a worktree"
            );
            Json(serde_json::json!({
                "ok": true,
                "session": bucket,
                "in_worktree": true,
                "worktree": worktree_json(&found, true),
                "summary": found.summary(),
            }))
            .into_response()
        }
        Err(err) => {
            tracing::warn!(
                session = %bucket,
                error = %err,
                "refused to enter a worktree"
            );
            worktree_error_response(&err)
        }
    }
}

/// POST /api/worktree/exit - leave the worktree and report what changed.
///
/// NOTHING is merged here. The worktree stays on disk and stays registered
/// with git; the session simply goes back to its own checkout.
pub(super) async fn api_worktree_exit(
    State(_state): State<Arc<ServerState>>,
    BomJson(req): BomJson<WorktreeExitBody>,
) -> Response {
    let session = req.session.trim().to_string();
    let bucket = close_core::session_worktree::session_key(&session);
    match close_core::session_worktree::leave(&bucket) {
        Some(found) => {
            let diff = close_core::session_worktree::diff_summary(&found);
            tracing::info!(
                session = %bucket,
                files = diff.files,
                insertions = diff.insertions,
                deletions = diff.deletions,
                "session left its worktree; nothing was merged"
            );
            Json(serde_json::json!({
                "ok": true,
                "session": bucket,
                "left": true,
                "in_worktree": false,
                "worktree": worktree_json(&found, false),
                "diff": {
                    "files": diff.files,
                    "insertions": diff.insertions,
                    "deletions": diff.deletions,
                },
                "merged": false,
                "note": "the worktree was left in place; nothing was merged",
            }))
            .into_response()
        }
        None => {
            // Not being in a worktree is a normal state, not a failure.
            Json(serde_json::json!({
                "ok": true,
                "session": bucket,
                "left": false,
                "in_worktree": false,
                "worktree": serde_json::Value::Null,
                "diff": {
                    "files": 0,
                    "insertions": 0,
                    "deletions": 0,
                },
                "merged": false,
                "note": "the session was not in a worktree; there was nothing to leave",
            }))
            .into_response()
        }
    }
}
