//! Session-scoped git worktrees the USER can see and steer.
//!
//! Close already had a git worktree kernel (crate::worktree), but it was used
//! only for the internal isolation of parallel sub-agents: the pool lived
//! under the data directory, the child was invisible, and nothing the user
//! could see or control.
//!
//! This module is the user-facing half. A session may ENTER a worktree: the
//! session's tools then resolve their paths inside that worktree, so the user
//! can run two experiments side by side without switching directories by
//! hand. Exiting returns the session to the checkout it came from.
//!
//! Rules that make this safe to expose to a model:
//!
//! * **Nothing is merged automatically.** Leaving a worktree reports what
//!   changed in it and leaves the worktree in place. Merging is a separate,
//!   explicit act (see crate::worktree::merge_back).
//! * **The pool is bounded.** A worktree this module creates lives in the
//!   repository's own pool (`.agents/worktrees/<name>`), an ordinary workspace
//!   path that every safety gate accepts and `.git/info/exclude` keeps out of
//!   `git status`. A path that is not inside that pool and not a registered
//!   worktree of the same repository is REFUSED: a session must not be
//!   pointed at an arbitrary directory.
//! * **The checkout is never destroyed.** Leaving a worktree does not delete
//!   it, and an existing worktree is reused rather than recreated.
//!
//! The state is keyed by SESSION, so two conversations in one process can be
//! in two different worktrees at the same time.
//!
//! Persistence boundary: the session-to-worktree POINTER lives in process
//! memory only. The worktree directory and its branch are durable git state
//! and leaving never deletes them; a conversation created with `new_worktree`
//! also records the worktree path as its working directory, so its tools keep
//! resolving there after a restart. After a process restart, however, the GUI
//! worktree chip and `exit_worktree` need the session to enter the existing
//! worktree again (`/worktree enter <name>` or `enter_worktree`), because the
//! in-memory pointer is not rehydrated from the database.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::RwLock;

use crate::worktree::{self, WorktreeError};

/// The state of one session's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSession {
    /// The conversation this worktree belongs to.
    pub session_id: String,
    /// The repository the worktree is attached to.
    pub repo: PathBuf,
    /// The branch checked out in the worktree.
    pub branch: String,
    /// The working directory of the worktree.
    pub path: PathBuf,
    /// The checkout the session was in before it entered.
    pub base_dir: PathBuf,
}

impl WorktreeSession {
    /// One line describing the state, for a tool result or a status line.
    pub fn summary(&self) -> String {
        format!(
            "worktree at {} on branch '{}' (repository {})",
            self.path.display(),
            self.branch,
            self.repo.display()
        )
    }
}

/// The key a session is stored under.
///
/// An empty session id is a real case (a CLI run with no conversation), so it
/// gets its own bucket instead of colliding with a named one.
pub fn session_key(session_id: &str) -> String {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

fn store() -> &'static RwLock<HashMap<String, WorktreeSession>> {
    static STORE: OnceLock<RwLock<HashMap<String, WorktreeSession>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// The directory that holds the worktree pool of a repository.
///
/// It sits INSIDE the repository (`.agents/worktrees/<name>`), NOT in the Close
/// data directory: everything under the data directory is protected by the
/// safety classifier and the sandbox (writes and reads are refused), so a
/// session told to work in a data-directory worktree could not edit a single
/// file. The repository-local pool is an ordinary workspace path to every
/// gate. Its entry is added to `.git/info/exclude` so the main checkout
/// stays clean.
pub fn pool_root(repo: &Path) -> PathBuf {
    repo.join(".agents").join("worktrees")
}

/// Add the pool directory to the repository's local excludes, best-effort.
///
/// This only touches `.git/info/exclude` (local git metadata, never a tracked
/// file), so `git status` in the main checkout stays clean without changing
/// the project's own ignore rules.
fn exclude_pool_from_status(repo: &Path) {
    let entry = ".agents/worktrees/";
    let output = std::process::Command::new("git")
        .args(["-C", &repo.to_string_lossy(), "rev-parse", "--git-common-dir"])
        .output();
    let Ok(output) = output else { return };
    if !output.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() {
        return;
    }
    let git_dir = {
        let candidate = PathBuf::from(&raw);
        if candidate.is_absolute() {
            candidate
        } else {
            repo.join(candidate)
        }
    };
    let exclude = git_dir.join("info").join("exclude");
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == entry) {
        return;
    }
    let _ = std::fs::create_dir_all(git_dir.join("info"));
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(entry);
    next.push('\n');
    let _ = std::fs::write(&exclude, next);
}

/// The worktree this session is in, if any.
pub fn current(session_id: &str) -> Option<WorktreeSession> {
    store().read().get(&session_key(session_id)).cloned()
}

/// The directory the session's tools must resolve against.
///
/// Returns the worktree when the session is in one, and the given base
/// otherwise. The base is never changed in place, so a caller can always fall
/// back to the session's own workspace.
pub fn effective_cwd(session_id: &str, base: &Path) -> PathBuf {
    current(session_id)
        .map(|w| w.path)
        .unwrap_or_else(|| base.to_path_buf())
}

/// Every session that is currently in a worktree.
pub fn active_sessions() -> Vec<WorktreeSession> {
    let mut out: Vec<WorktreeSession> = store().read().values().cloned().collect();
    out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    out
}

/// Forget a session's worktree WITHOUT touching the worktree itself.
///
/// The worktree stays on disk and stays registered with git; only the
/// session's pointer to it is dropped. This is what "exit" means: the session
/// goes back to its own checkout and the worktree is left for the user to
/// inspect, merge or remove.
pub fn leave(session_id: &str) -> Option<WorktreeSession> {
    store().write().remove(&session_key(session_id))
}

/// Record a worktree as this session's active one.
pub fn remember(session: WorktreeSession) {
    store()
        .write()
        .insert(session_key(&session.session_id), session);
}

/// Enter an EXISTING worktree of the repository.
///
/// The path must be a worktree git knows about (it appears in
/// "git worktree list" for that repository). A path that is merely a
/// directory is refused: pointing a session at an arbitrary folder is not
/// what this feature is for.
pub fn enter_existing(
    session_id: &str,
    repo: &Path,
    path: &Path,
    base_dir: &Path,
) -> Result<WorktreeSession, WorktreeError> {
    let repo = worktree::repo_root(repo).ok_or(WorktreeError::NotAGitRepo {
        path: repo.display().to_string(),
        detail: "no git repository found".to_string(),
    })?;
    let list = worktree::list(&repo)?;
    let wanted = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let found = list.into_iter().find(|info| {
        let candidate = info
            .path
            .canonicalize()
            .unwrap_or_else(|_| info.path.clone());
        candidate == wanted
    });
    let Some(info) = found else {
        return Err(WorktreeError::NotFound {
            path: path.display().to_string(),
        });
    };
    if info.bare {
        return Err(WorktreeError::NotFound {
            path: path.display().to_string(),
        });
    }
    let session = WorktreeSession {
        session_id: session_key(session_id),
        repo,
        branch: info.branch.clone().unwrap_or_default(),
        path: info.path.clone(),
        base_dir: base_dir.to_path_buf(),
    };
    remember(session.clone());
    Ok(session)
}

/// Create (or reuse) a worktree for this session and enter it.
///
/// * name names the worktree; it becomes the directory name in the pool and
///   the branch suffix.
/// * branch overrides the branch name; the default is the Close worktree
///   namespace ("close/wt/<name>").
/// * base_ref is the commit the worktree starts at; the default is HEAD.
///
/// An existing worktree with the same directory is REUSED (entered), never
/// recreated: recreating it would discard the branch the user worked on.
pub fn enter(
    session_id: &str,
    base_dir: &Path,
    name: &str,
    branch: &str,
    base_ref: &str,
) -> Result<WorktreeSession, WorktreeError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(WorktreeError::BadPath {
            path: String::new(),
        });
    }
    // A worktree name is ONE plain directory component. Reject anything else
    // BEFORE touching git or the filesystem: `../escape` must never create a
    // worktree outside the pool, and a bad name is always reported as a bad
    // path whatever directory it names.
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(WorktreeError::BadPath {
            path: name.to_string(),
        });
    }
    let repo = worktree::repo_root(base_dir).ok_or(WorktreeError::NotAGitRepo {
        path: base_dir.display().to_string(),
        detail: "no git repository found".to_string(),
    })?;
    let root = pool_root(&repo);
    let path = root.join(name);
    // Defense in depth: the lexically resolved path must stay inside the
    // repository's pool.
    let resolved = normalize_lexical(&path);
    if !resolved.starts_with(&root) {
        return Err(WorktreeError::BadPath {
            path: path.display().to_string(),
        });
    }
    // The pool may not exist yet in a fresh repository; git creates the
    // worktree path only when its parent chain is there.
    let _ = std::fs::create_dir_all(&root);
    exclude_pool_from_status(&repo);
    let branch = if branch.trim().is_empty() {
        worktree::branch_name(name)
    } else {
        branch.trim().to_string()
    };
    let base_ref = if base_ref.trim().is_empty() {
        "HEAD".to_string()
    } else {
        base_ref.trim().to_string()
    };

    let session = WorktreeSession {
        session_id: session_key(session_id),
        repo: repo.clone(),
        branch: branch.clone(),
        path: path.clone(),
        base_dir: base_dir.to_path_buf(),
    };

    if path.exists() {
        // Reuse: the worktree must already belong to this repository. The
        // comparison is on the RESOLVED path, because git reports the real
        // path while the pool may sit behind a symlink (a temp directory on
        // macOS, for one).
        let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
        let list = worktree::list(&repo)?;
        let known = list.iter().any(|info| {
            info.path.canonicalize().unwrap_or_else(|_| info.path.clone()) == resolved
        });
        if !known {
            return Err(WorktreeError::PathExists {
                path: path.display().to_string(),
            });
        }
        remember(session.clone());
        return Ok(session);
    }

    let spec = worktree::WorktreeSpec {
        repo: repo.clone(),
        branch,
        base_ref,
        path: path.clone(),
    };
    worktree::create(&repo, &spec)?;
    remember(session.clone());
    Ok(session)
}

/// Lexically resolve `.` and `..` segments of `path` without touching the
/// filesystem. Pure component surgery: this is what the pool containment
/// check compares on, so a crafted name cannot walk out of the pool.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// What a worktree changed since it was created.
///
/// Used by the exit path so the user learns what happened while the session
/// was away. A worktree that cannot be compared (no merge base) reports
/// zeros rather than an error: the exit must always succeed.
pub fn diff_summary(session: &WorktreeSession) -> worktree::DiffSummary {
    worktree::diff_summary(&session.repo, &session.path).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_key_never_collides_with_a_named_session() {
        assert_eq!(session_key(""), "default");
        assert_eq!(session_key("  "), "default");
        assert_eq!(session_key("abc"), "abc");
    }

    #[test]
    fn a_session_without_a_worktree_uses_its_own_base() {
        let base = PathBuf::from("/tmp/base");
        assert_eq!(effective_cwd("session-never-seen", &base), base);
    }

    #[test]
    fn the_pool_root_lives_in_the_repository() {
        let repo = PathBuf::from("/tmp/example-repo");
        let root = pool_root(&repo);
        assert_eq!(
            root,
            repo.join(".agents").join("worktrees"),
            "the pool must be a workspace path inside the repository"
        );
        // It must NOT sit under the Close data directory: everything there is
        // refused to the tools by the safety classifier and the sandbox.
        let data = crate::journal::data_root();
        assert!(!root.starts_with(&data), "{root:?} lives under {data:?}");
    }

    // v5.3.1: a name carrying `..` or a separator must never create a
    // worktree outside the pool.
    #[test]
    fn a_name_with_dot_dot_cannot_leave_the_pool() {
        let repo = std::env::temp_dir().join(format!(
            "close-sw-escape-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&repo).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo)
            .output();
        let err = enter("escape-test", &repo, "../escape", "", "")
            .err()
            .expect("the escape name must be refused");
        assert!(
            matches!(err, WorktreeError::BadPath { .. }),
            "the refusal must be BadPath, got {err:?}"
        );
        let sibling = repo.parent().unwrap_or(repo.as_path()).join("escape");
        assert!(!sibling.exists(), "nothing may be created outside the pool");
        assert!(
            !pool_root(&repo).join("../escape").exists(),
            "nothing may be created outside the pool"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }
}