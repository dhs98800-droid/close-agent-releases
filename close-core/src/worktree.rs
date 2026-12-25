//! Per-sub-agent git worktrees (parallel isolation).
//!
//! Two children editing the same checkout overwrite each other's files and
//! fight over .git/index, so a sub-agent that runs "cargo test" can leave the
//! parent's tree half-built. A git worktree fixes that: one working directory,
//! one branch per child, one shared object store. This module is the only place
//! close-core shells out to "git worktree", and it owns the whole lifecycle --
//! create, list, diff, merge back, remove.
//!
//! Design rules:
//!
//! - **No new dependencies.** Everything is std::process::Command plus
//!   std::fs; the only interaction with git is its documented CLI.
//! - **Porcelain, not pretty.** [list] parses the porcelain form of
//!   "git worktree list", whose keys are stable, instead of the human table
//!   (which pads columns, aligns them per terminal width and elides long paths
//!   with an ellipsis).
//! - **Never destroy unmerged work.** [remove] refuses a dirty worktree unless
//!   forced, and [merge_back] aborts on conflict and hands the conflicting
//!   paths back -- it never picks "ours" or "theirs".
//! - **No prompts.** Every git call sets GIT_TERMINAL_PROMPT=0 and closes
//!   stdin, so a private remote can never park a sub-agent on a password
//!   prompt that nobody is watching.
//!
//! Boundary conditions callers must know about:
//!
//! - **Shallow clones.** "git worktree add" works from a shallow clone, but the
//!   fork point may be absent from the truncated history, so [diff_summary]
//!   cannot see what came before. When no merge base exists it returns
//!   [WorktreeError::NoMergeBase] instead of silently reporting a diff against
//!   the wrong commit; the fix is "git fetch --unshallow".
//! - **Detached HEAD.** A worktree created with --detach (or a repository whose
//!   HEAD is detached) has no branch to merge. [merge_back] returns
//!   [WorktreeError::DetachedWorktree] or [WorktreeError::DetachedHead] instead
//!   of guessing a ref. [create] itself always makes a branch, so a worktree it
//!   created is never detached.
//! - **Bare repositories.** "git worktree add" works from a bare repository and
//!   [list] shows the bare entry (WorktreeInfo::bare), but there is no
//!   checked-out branch to merge into, so [merge_back] returns
//!   [WorktreeError::Bare] there.
//! - **Repository identity.** Paths are compared after canonicalization,
//!   because git reports the real path (on macOS /private/tmp/x for /tmp/x)
//!   while callers usually hold the spelling they were handed.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Prefix carried by every branch this module creates.
///
/// Keeping the prefix means a leftover branch is obviously ours and can be
/// swept with "git branch --list 'close/wt/*'", and it keeps worktree branches
/// out of the user's own "feature/..." namespace.
pub const BRANCH_PREFIX: &str = "close/wt/";

/// Result alias for this module.
pub type Result<T> = std::result::Result<T, WorktreeError>;

/// Everything [create] needs.
#[derive(Debug, Clone)]
pub struct WorktreeSpec {
    /// Repository the worktree should attach to.
    ///
    /// This must be the same directory [create] is handed; a mismatch is
    /// reported as [WorktreeError::RepoMismatch] instead of quietly creating
    /// the worktree somewhere else. It is part of the spec so a spec can be
    /// stored and replayed without a second "which repo was this for" field.
    pub repo: PathBuf,
    /// Requested branch. Whatever is passed is normalised into
    /// "close/wt/<id>" by [branch_name], so "agent 1", "close/wt/agent1" and
    /// "agent-1" all end up on "close/wt/agent-1".
    ///
    /// An empty string means "derive the id from the last component of the
    /// spec's path".
    pub branch: String,
    /// Commit-ish the worktree starts at: a branch, a tag, a full or short sha,
    /// or HEAD. Resolved to a commit before "git worktree add" runs, so a typo
    /// fails fast with [WorktreeError::UnknownBase] instead of a raw git error.
    pub base_ref: String,
    /// Directory for the new working tree.
    ///
    /// It must not exist yet: [create] refuses to reuse an existing path (even
    /// an empty directory) rather than risk writing into something the caller
    /// already had. Only missing parents are created.
    pub path: PathBuf,
}

impl WorktreeSpec {
    /// Build a spec whose branch is "close/wt/<id>".
    ///
    /// "path" is the worktree directory; it must not exist yet (see the path
    /// field's documentation).
    pub fn new(
        repo: impl Into<PathBuf>,
        id: &str,
        base_ref: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            repo: repo.into(),
            branch: branch_name(id),
            base_ref: base_ref.into(),
            path: path.into(),
        }
    }
}

/// A worktree that [create] just made, and the handle later calls need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// Repository the worktree is attached to.
    pub repo: PathBuf,
    /// Branch checked out in the worktree (always "close/wt/<id>").
    pub branch: String,
    /// Working directory of the worktree.
    pub path: PathBuf,
    /// The commit-ish the caller asked for; kept for logging and for
    /// [merge_back] error messages.
    pub base_ref: String,
    /// Commit the worktree sits on after creation.
    pub head: String,
}

impl Worktree {
    /// See [remove].
    pub fn remove(&self, force: bool) -> Result<()> {
        remove(&self.repo, &self.path, force)
    }

    /// See [diff_summary].
    pub fn diff_summary(&self) -> Result<DiffSummary> {
        diff_summary(&self.repo, &self.path)
    }

    /// See [merge_back].
    pub fn merge_back(&self, target: &str) -> Result<MergeOutcome> {
        merge_back(&self.repo, &self.path, target)
    }
}

/// One entry of the porcelain "git worktree list" output.
///
/// The shape follows git's own keys; a field git did not print keeps its
/// "absent" value, so a None branch plus a true detached flag is the normal
/// detached-head pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// Absolute path of the working directory (the main checkout is the first
    /// entry returned by [list]).
    pub path: PathBuf,
    /// Commit checked out there. Empty only if git printed no HEAD line, which
    /// does not happen for a healthy entry.
    pub head: String,
    /// Short branch name, or None for a detached HEAD.
    pub branch: Option<String>,
    /// True when the entry has no branch (git printed "detached").
    pub detached: bool,
    /// True for the bare-repository entry of a bare repo.
    pub bare: bool,
    /// Some(reason) when git printed "locked"; the reason may be empty.
    pub locked: Option<String>,
    /// Some(reason) when the directory is gone and the entry is prunable.
    pub prunable: Option<String>,
}

/// Result of comparing a worktree against the point it forked from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffSummary {
    /// Number of paths that differ, binary files included.
    pub files: u64,
    /// Added lines across text files.
    pub insertions: u64,
    /// Removed lines across text files.
    pub deletions: u64,
    /// Paths git reports as binary (a dash in both numstat columns), which
    /// contribute no line counts.
    pub binary_files: u64,
}

/// What [merge_back] actually did.
///
/// A conflict is *not* a variant here: it aborts the merge and comes back as
/// [WorktreeError::Conflicted] with the unmerged paths, so "merged" can never be
/// mistaken for "merged with conflicts resolved".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The target already contained every commit of the branch; nothing moved.
    AlreadyMerged {
        /// Branch that was asked to receive the merge.
        target: String,
        /// Tip of the worktree branch, which was already reachable.
        head: String,
    },
    /// The target had not moved, so git fast-forwarded it to the branch tip.
    FastForward {
        /// Branch that received the merge.
        target: String,
        /// New tip of the target (equal to the branch tip).
        commit: String,
    },
    /// The target had moved, so git created a merge commit.
    Merged {
        /// Branch that received the merge.
        target: String,
        /// The merge commit.
        commit: String,
    },
}

/// Everything that can go wrong here.
///
/// The variants are deliberately specific: a caller (or a sub-agent reading a
/// tool result) must be able to tell "the worktree is dirty, commit first" from
/// "git is missing" without parsing prose.
#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    /// The path is not inside a git repository, or does not exist at all.
    #[error("{path} is not a git repository: {detail}")]
    NotAGitRepo {
        /// Directory that was inspected.
        path: String,
        /// Why it was rejected ("no such directory", git's own message, ...).
        detail: String,
    },
    /// A git subcommand exited non-zero and the caller has no better mapping.
    #[error("git {argv} failed (exit {code:?}): {stderr}")]
    Git {
        /// The argv, rendered for a human.
        argv: String,
        /// Exit code, or None when the child was killed by a signal.
        code: Option<i32>,
        /// Trimmed stderr from git.
        stderr: String,
    },
    /// The git binary could not be started at all.
    #[error("cannot run git in {path}: {source}")]
    Io {
        /// Directory git was started in.
        path: String,
        /// The OS error (usually "git is not installed").
        source: std::io::Error,
    },
    /// The requested worktree path is already taken.
    #[error("worktree path {path} already exists; refusing to reuse it")]
    PathExists {
        /// The offending path.
        path: String,
    },
    /// The merge FAILED with conflicts and `git merge --abort` then failed too,
    /// so the target checkout is still half-merged.
    #[error("merge into {path} conflicted AND could not be aborted ({stage}); the checkout is still half-merged. Conflicting paths: {files:?}")]
    MergeAbortFailed {
        /// Repository whose checkout is half-merged.
        path: String,
        /// What git said when the abort failed.
        stage: String,
        /// Paths git reported as unmerged.
        files: Vec<String>,
    },
    /// The branch exists, is not checked out, and carries commits the requested
    /// base does not contain. Recreating the worktree would reset it and make
    /// those commits unreachable.
    #[error("branch {branch} already exists and has commits that are not in the requested base (tip {tip}); recreating the worktree would make them unreachable -- pick another id, or delete the branch yourself")]
    BranchWouldReset {
        /// Branch name.
        branch: String,
        /// Current tip commit of that branch.
        tip: String,
    },
    /// Another worktree already has the requested branch checked out.
    #[error("branch {branch} is already checked out at {path}; refusing a second worktree for it")]
    BranchInUse {
        /// Branch name.
        branch: String,
        /// Existing worktree that holds it.
        path: String,
    },
    /// The requested base ref does not name a commit.
    #[error("{base} does not name a commit in {path}")]
    UnknownBase {
        /// Repository that was searched.
        path: String,
        /// The ref the caller asked for.
        base: String,
    },
    /// The requested target is not a local branch.
    #[error("branch {branch} does not exist in {path}")]
    UnknownBranch {
        /// Repository that was searched.
        path: String,
        /// Branch name.
        branch: String,
    },
    /// The path is neither a registered worktree nor an existing directory.
    #[error("{path} is not a registered worktree of this repository")]
    NotFound {
        /// The path.
        path: String,
    },
    /// git still lists the entry but the directory is gone.
    #[error("{path} is registered as a worktree but its directory is gone; run git worktree prune")]
    StaleRegistration {
        /// The missing directory.
        path: String,
    },
    /// The caller tried to remove the main checkout as a worktree.
    #[error("{path} is the main checkout; git cannot remove it as a worktree (switch branches instead)")]
    MainCheckout {
        /// The main checkout path.
        path: String,
    },
    /// Uncommitted work would be lost.
    #[error("{path} has uncommitted changes: {files:?}; commit or discard them, or pass force to discard")]
    Dirty {
        /// The dirty worktree (or target checkout).
        path: String,
        /// "git status --porcelain" lines, verbatim.
        files: Vec<String>,
    },
    /// The worktree is locked, so non-forced removal is refused.
    #[error("{path} is locked ({reason}); unlock it first with git worktree unlock")]
    Locked {
        /// The locked worktree.
        path: String,
        /// Lock reason git recorded (may be empty).
        reason: String,
    },
    /// A bare repository has no checkout to merge into.
    #[error("{path} is a bare repository: it has no checked-out branch, so nothing can be merged into it")]
    Bare {
        /// The bare repository.
        path: String,
    },
    /// The worktree itself has a detached HEAD.
    #[error("worktree {path} has a detached HEAD; merge_back needs a branch")]
    DetachedWorktree {
        /// The detached worktree.
        path: String,
    },
    /// The target checkout has a detached HEAD.
    #[error("{path} has a detached HEAD; check out the target branch before merging back")]
    DetachedHead {
        /// The repository.
        path: String,
    },
    /// The target branch is not the one checked out in the repository.
    #[error("{path} is on branch {current}, not {target}; check out {target} first")]
    NotOnBranch {
        /// The repository.
        path: String,
        /// Branch currently checked out.
        current: String,
        /// Branch the caller wanted to merge into.
        target: String,
    },
    /// The merge stopped on conflicts; it was aborted and nothing was resolved.
    #[error("merging {branch} into {target} conflicts in {files:?}; the merge was aborted and {path} is unchanged")]
    Conflicted {
        /// The repository (target checkout), left unchanged.
        path: String,
        /// Target branch.
        target: String,
        /// Branch that was being merged.
        branch: String,
        /// Unmerged paths, from "git diff --diff-filter=U".
        files: Vec<String>,
    },
    /// No common ancestor with the repository's HEAD (shallow clone).
    #[error("{path} and HEAD of {repo} share no commit history (shallow clone?); try git fetch --unshallow")]
    NoMergeBase {
        /// The repository.
        repo: String,
        /// The worktree.
        path: String,
    },
    /// The path cannot be passed to git on this platform.
    #[error("{path} cannot be passed to git on this platform (not valid UTF-8)")]
    BadPath {
        /// The path.
        path: String,
    },
    /// The spec names a different repository than create was given.
    #[error("spec repo {spec} and argument repo {given} are different repositories")]
    RepoMismatch {
        /// Repository from the spec.
        spec: String,
        /// Repository passed to create.
        given: String,
    },
}

/// Turn an arbitrary id into the branch this module would create for it.
///
/// Only ASCII alphanumerics, dash, underscore and slash survive; every other
/// character (spaces, the ref-illegal ~ ^ : ? * [ backslash, "..", control
/// characters) collapses into a single dash, and empty path components are
/// dropped. The result always carries BRANCH_PREFIX, so an empty id becomes
/// "close/wt/wt" -- a usable branch even for a caller that had no id at all.
///
/// The output is a valid git ref by construction: no "..", no leading or
/// trailing dot or slash, no ".lock" suffix, no "@{", no NUL and no newline.
pub fn branch_name(id: &str) -> String {
    let mut parts: Vec<String> = id
        .trim()
        .split('/')
        .map(sanitize_component)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        parts.push("wt".to_string());
    }
    format!("{BRANCH_PREFIX}{}", parts.join("/"))
}

/// Collapse one path component of an id into a run of [A-Za-z0-9_-].
fn sanitize_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(ch);
        } else {
            pending_dash = true;
        }
    }
    out
}

/// Normalise whatever branch spelling the spec carried into "close/wt/<id>".
fn normalize_branch(branch: &str, fallback_id: &str) -> String {
    let trimmed = branch.trim();
    let body = trimmed.strip_prefix(BRANCH_PREFIX).unwrap_or(trimmed);
    if body.trim_matches('/').is_empty() {
        return branch_name(fallback_id);
    }
    branch_name(body)
}

/// Create a worktree on "close/wt/<id>" and return a handle to it.
///
/// Steps, all of them observable:
///
/// 1. the repository is validated with "git rev-parse --git-dir", so a plain
///    directory fails with [WorktreeError::NotAGitRepo];
/// 2. the spec's repo must be the repository passed in;
/// 3. the path must not exist, and neither the path nor the branch may already
///    belong to a registered worktree -- a duplicate id is an error, never a
///    silent reset of someone else's checkout;
/// 4. the base ref must resolve to a commit;
/// 5. a branch that already exists may only be reset when its tip is an
///    ancestor of the new base (nothing can be lost); otherwise the creation is
///    refused with [WorktreeError::BranchWouldReset] -- v3.0.6 (P1): `-B`
///    silently reset branches left behind by earlier runs, detaching their
///    unmerged commits from every ref;
/// 6. "git worktree add -B <branch> <path> <sha>" runs, which creates (or
///    resets) the branch at that commit and checks it out in the new directory.
///
/// "-B" is deliberate: an id that was removed and is being recreated must start
/// from the requested base, not from whatever an earlier run left behind.
/// Because step 3 rejects a branch that is checked out anywhere, that reset can
/// never destroy a live checkout.
///
/// Errors: [WorktreeError::NotAGitRepo], [WorktreeError::RepoMismatch],
/// [WorktreeError::PathExists], [WorktreeError::BranchInUse],
/// [WorktreeError::UnknownBase], [WorktreeError::Git], [WorktreeError::BadPath].
pub fn create(repo: &Path, spec: &WorktreeSpec) -> Result<Worktree> {
    require_repo(repo)?;
    if !spec.repo.as_os_str().is_empty() && !same_path(&spec.repo, repo) {
        return Err(WorktreeError::RepoMismatch {
            spec: spec.repo.display().to_string(),
            given: repo.display().to_string(),
        });
    }
    if spec.path.as_os_str().is_empty() {
        return Err(WorktreeError::BadPath {
            path: String::new(),
        });
    }
    let branch = normalize_branch(&spec.branch, &id_from_path(&spec.path));
    if spec.path.exists() {
        return Err(WorktreeError::PathExists {
            path: spec.path.display().to_string(),
        });
    }

    for info in list(repo)? {
        if same_path(&info.path, &spec.path) {
            return Err(WorktreeError::PathExists {
                path: spec.path.display().to_string(),
            });
        }
        if info.branch.as_deref() == Some(branch.as_str()) {
            return Err(WorktreeError::BranchInUse {
                branch: branch.clone(),
                path: info.path.display().to_string(),
            });
        }
    }

    let base = resolve_commit(repo, &spec.base_ref)?;
    // v3.0.6 (P1): `worktree add -B` RESETS an existing branch to the base
    // commit. The branch is not checked out anywhere (step 3 refused that), so a
    // branch left behind by an earlier run looked unused -- and every commit it
    // carried that was never merged was silently detached: still in the object
    // database, reachable from no ref at all.
    //
    // The reset is kept for the documented "removed and recreated" case, but only
    // when nothing can be lost: the old tip must already be an ancestor of the
    // new base. Otherwise the creation is refused and the user decides.
    if let Some(tip) = branch_tip(repo, &branch)? {
        if !is_ancestor(repo, &tip, &base)? {
            return Err(WorktreeError::BranchWouldReset {
                branch: branch.clone(),
                tip,
            });
        }
    }
    if let Some(parent) = spec.path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|e| WorktreeError::Io {
                path: parent.display().to_string(),
                source: e,
            })?;
        }
    }

    let args = vec![
        os("worktree"),
        os("add"),
        os("-B"),
        OsString::from(&branch),
        path_arg(&spec.path)?,
        OsString::from(&base),
    ];
    let out = git(repo, &args)?;
    if !out.ok {
        return Err(out.into_error(&args));
    }

    let head = git_ok(&spec.path, &[os("rev-parse"), os("HEAD")])?
        .trim()
        .to_string();
    Ok(Worktree {
        repo: repo.to_path_buf(),
        branch,
        path: spec.path.clone(),
        base_ref: spec.base_ref.clone(),
        head,
    })
}

/// List every worktree of the repository, main checkout first.
///
/// Parses "git worktree list --porcelain". The porcelain form is used because
/// the human table pads columns, aligns them per terminal width and truncates
/// long paths with an ellipsis, which would make the returned paths unusable.
///
/// Errors: [WorktreeError::NotAGitRepo], [WorktreeError::Git].
pub fn list(repo: &Path) -> Result<Vec<WorktreeInfo>> {
    require_repo(repo)?;
    let text = git_ok(repo, &[os("worktree"), os("list"), os("--porcelain")])?;
    Ok(parse_porcelain(&text))
}

/// Root of the git working tree that contains `dir`, or None when `dir` is not
/// inside one.
///
/// This is the adapter a caller needs before it can fork anything: "git
/// worktree add" must run in a repository, and the caller usually holds a
/// directory (the agent's cwd), which may be a repository root, a subdirectory
/// of one, or no repository at all. None covers all three non-answers -- plain
/// directory, missing directory, and bare repository (a bare repo has no working
/// tree to check out into), which is why the probe goes through [require_repo]
/// rather than through "does .git exist".
///
/// The returned path is git's own spelling (`--show-toplevel`, already
/// canonicalised by git), so it can be compared with [list] entries directly.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    // Err = not a repository; true = bare, i.e. no working tree to fork from.
    if require_repo(dir).ok()? {
        return None;
    }
    let top = git_ok(dir, &[os("rev-parse"), os("--show-toplevel")]).ok()?;
    let top = top.trim();
    if top.is_empty() {
        None
    } else {
        Some(PathBuf::from(top))
    }
}

/// Remove a worktree, refusing by default to throw away uncommitted work.
///
/// Without force the call stops with [WorktreeError::Dirty] and names the
/// "git status --porcelain" lines, so the caller can commit, stash or decide.
/// Untracked files count as work too, since a sub-agent's scratch outputs are
/// exactly the things a naive clean would eat. A locked worktree is reported as
/// [WorktreeError::Locked] instead of letting git's message through.
///
/// The main checkout cannot be removed (it is not a linked worktree) and a
/// registration whose directory vanished is reported as
/// [WorktreeError::StaleRegistration] with the "git worktree prune" hint.
///
/// Errors: [WorktreeError::NotAGitRepo], [WorktreeError::NotFound],
/// [WorktreeError::MainCheckout], [WorktreeError::Dirty],
/// [WorktreeError::Locked], [WorktreeError::StaleRegistration],
/// [WorktreeError::Git].
pub fn remove(repo: &Path, path: &Path, force: bool) -> Result<()> {
    require_repo(repo)?;
    let infos = list(repo)?;
    let index = infos
        .iter()
        .position(|info| same_path(&info.path, path))
        .ok_or_else(|| WorktreeError::NotFound {
            path: path.display().to_string(),
        })?;
    if index == 0 {
        return Err(WorktreeError::MainCheckout {
            path: path.display().to_string(),
        });
    }
    let info = &infos[index];
    if !info.path.is_dir() {
        return Err(WorktreeError::StaleRegistration {
            path: info.path.display().to_string(),
        });
    }
    if !force {
        if let Some(reason) = info.locked.clone() {
            return Err(WorktreeError::Locked {
                path: info.path.display().to_string(),
                reason,
            });
        }
        let dirty = dirty_files(&info.path)?;
        if !dirty.is_empty() {
            return Err(WorktreeError::Dirty {
                path: info.path.display().to_string(),
                files: dirty,
            });
        }
    }

    let mut args = vec![os("worktree"), os("remove")];
    if force {
        args.push(os("--force"));
    }
    args.push(path_arg(&info.path)?);
    let out = git(repo, &args)?;
    if !out.ok {
        return Err(out.into_error(&args));
    }
    Ok(())
}

/// Summarise what the worktree changed relative to where it forked.
///
/// Runs "git diff --numstat" against the merge base of the worktree HEAD and
/// the repository HEAD, so the count covers both committed and uncommitted work
/// -- the question a parent asks ("what did this child touch?") is about the
/// whole branch, not only the dirty part. Binary paths are counted in
/// [DiffSummary::binary_files] and contribute no line counts, exactly as
/// numstat reports them.
///
/// A repository whose checkout has moved on is fine: the merge base is still
/// the fork point. A shallow clone that no longer contains that commit yields
/// [WorktreeError::NoMergeBase] rather than a diff against an unrelated tree.
///
/// Errors: [WorktreeError::NotAGitRepo], [WorktreeError::NotFound],
/// [WorktreeError::NoMergeBase], [WorktreeError::Git].
pub fn diff_summary(repo: &Path, path: &Path) -> Result<DiffSummary> {
    require_repo(repo)?;
    if !path.is_dir() {
        return Err(WorktreeError::NotFound {
            path: path.display().to_string(),
        });
    }
    let base = divergence_base(repo, path)?;
    let text = git_ok(path, &[os("diff"), os("--numstat"), OsString::from(base)])?;
    let mut summary = parse_numstat(&text);
    // P2-27: "git diff --numstat <base>" only reports TRACKED paths, so a file
    // the child created and never added/committed was missing from the answer
    // to "what did this child touch?". New untracked files are counted the same
    // way numstat counts an added file: one path, its lines as insertions, and
    // a NUL-bearing file as binary with no line counts. Ignored paths stay out
    // (--exclude-standard), matching what git considers the worktree's work.
    let untracked = git_ok(
        path,
        &[os("ls-files"), os("--others"), os("--exclude-standard")],
    )?;
    for rel in untracked.lines().filter(|l| !l.is_empty()) {
        let Ok(bytes) = std::fs::read(path.join(rel)) else {
            continue;
        };
        summary.files += 1;
        if bytes.iter().take(8000).any(|&b| b == 0) {
            summary.binary_files += 1;
        } else {
            summary.insertions += String::from_utf8_lossy(&bytes).lines().count() as u64;
        }
    }
    Ok(summary)
}

/// Merge the worktree's branch into the target branch in the repository's
/// checkout.
///
/// The target must be a local branch **and** the branch currently checked out
/// in the repository, because "git merge" only ever moves HEAD; silently
/// switching branches would discard whatever the parent was looking at. The
/// target checkout must also have no modified tracked files, so the merge result
/// is attributable to the child alone (untracked files are ignored -- a merge
/// cannot clobber a path it does not touch).
///
/// A fast-forward is used when the target has not moved. A conflict is **not**
/// resolved: unmerged paths are collected, "git merge --abort" restores the
/// target exactly as it was, and [WorktreeError::Conflicted] carries the paths.
/// No "ours", no "theirs", no merge strategy: choosing a side is the user's
/// decision, and a wrong automatic pick is exactly the silent data loss
/// worktrees exist to prevent. Retrying is safe: the worktree and its branch are
/// untouched, so a human can resolve the overlap in the target checkout and
/// commit it themselves.
///
/// Errors: [WorktreeError::Bare], [WorktreeError::NotFound],
/// [WorktreeError::DetachedWorktree], [WorktreeError::UnknownBranch],
/// [WorktreeError::DetachedHead], [WorktreeError::NotOnBranch],
/// [WorktreeError::Dirty], [WorktreeError::Conflicted], [WorktreeError::Git].
pub fn merge_back(repo: &Path, path: &Path, target: &str) -> Result<MergeOutcome> {
    if require_repo(repo)? {
        return Err(WorktreeError::Bare {
            path: repo.display().to_string(),
        });
    }
    let target = target.trim().to_string();
    if target.is_empty() {
        return Err(WorktreeError::UnknownBranch {
            path: repo.display().to_string(),
            branch: String::new(),
        });
    }

    let infos = list(repo)?;
    let info = infos
        .iter()
        .find(|info| same_path(&info.path, path))
        .ok_or_else(|| WorktreeError::NotFound {
            path: path.display().to_string(),
        })?;
    let branch = info
        .branch
        .clone()
        .ok_or_else(|| WorktreeError::DetachedWorktree {
            path: info.path.display().to_string(),
        })?;
    resolve_branch(repo, &target)?;

    let head_ref = git(
        repo,
        &[
            os("symbolic-ref"),
            os("--quiet"),
            os("--short"),
            os("HEAD"),
        ],
    )?;
    if !head_ref.ok {
        return Err(WorktreeError::DetachedHead {
            path: repo.display().to_string(),
        });
    }
    let current = head_ref.stdout.trim().to_string();
    if current != target {
        return Err(WorktreeError::NotOnBranch {
            path: repo.display().to_string(),
            current,
            target,
        });
    }

    let dirty: Vec<String> = dirty_files(repo)?
        .into_iter()
        .filter(|line| !line.starts_with("??"))
        .collect();
    if !dirty.is_empty() {
        return Err(WorktreeError::Dirty {
            path: repo.display().to_string(),
            files: dirty,
        });
    }

    let head = resolve_commit(repo, &format!("refs/heads/{branch}"))?;
    let count = git_ok(
        repo,
        &[
            os("rev-list"),
            os("--count"),
            OsString::from(format!("refs/heads/{target}..refs/heads/{branch}")),
        ],
    )?;
    let ahead: u64 = count.trim().parse().map_err(|_| WorktreeError::Git {
        argv: format!("rev-list --count {target}..{branch}"),
        code: None,
        stderr: format!("unexpected rev-list output: {count:?}"),
    })?;
    if ahead == 0 {
        return Ok(MergeOutcome::AlreadyMerged { target, head });
    }

    let ancestor = git(
        repo,
        &[
            os("merge-base"),
            os("--is-ancestor"),
            OsString::from(format!("refs/heads/{target}")),
            OsString::from(format!("refs/heads/{branch}")),
        ],
    )?;
    let fast_forward = ancestor.ok;

    let args = vec![
        os("merge"),
        os("--no-edit"),
        OsString::from(format!("refs/heads/{branch}")),
    ];
    let out = git(repo, &args)?;
    if !out.ok {
        let files = unmerged_files(repo)?;
        if !files.is_empty() {
            // Never leave the parent's checkout half-merged: restore it, then
            // report the paths so a human (or a retrying agent) can decide.
            //
            // v3.0.6 (P2): the abort result was swallowed (`let _`), so the
            // error told the caller the tree was restored even when git had
            // refused to undo the merge -- and the caller then ran its next step
            // on a half-merged checkout, in the middle of a conflict. A failed
            // abort is now part of the error.
            let aborted = git(repo, &[os("merge"), os("--abort")])?;
            if !aborted.ok {
                return Err(WorktreeError::MergeAbortFailed {
                    path: repo.display().to_string(),
                    stage: format!(
                        "git merge --abort exited {}: {}",
                        aborted
                            .code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "signal".into()),
                        aborted.stderr.trim()
                    ),
                    files,
                });
            }
            return Err(WorktreeError::Conflicted {
                path: repo.display().to_string(),
                target,
                branch,
                files,
            });
        }
        return Err(out.into_error(&args));
    }

    let commit = resolve_commit(repo, "HEAD")?;
    if fast_forward {
        Ok(MergeOutcome::FastForward { target, commit })
    } else {
        Ok(MergeOutcome::Merged { target, commit })
    }
}

/// Run "git <args>" in a directory; never prompts, never inherits stdin.
fn git(dir: &Path, args: &[OsString]) -> Result<GitOutput> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(dir)
        // A private remote or a credential helper without a cache would
        // otherwise block a headless sub-agent forever on a prompt nobody sees.
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::util::hide_console(&mut cmd);
    let out = cmd.output().map_err(|e| WorktreeError::Io {
        path: dir.display().to_string(),
        source: e,
    })?;
    Ok(GitOutput {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Run "git <args>" and return stdout, mapping a non-zero exit to an error.
fn git_ok(dir: &Path, args: &[OsString]) -> Result<String> {
    let out = git(dir, args)?;
    if out.ok {
        Ok(out.stdout)
    } else {
        Err(out.into_error(args))
    }
}

/// Raw result of one git invocation.
struct GitOutput {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl GitOutput {
    /// Turn a failed invocation into [WorktreeError::Git] with argv intact.
    fn into_error(self, args: &[OsString]) -> WorktreeError {
        WorktreeError::Git {
            argv: render_argv(args),
            code: self.code,
            stderr: self.stderr.trim().to_string(),
        }
    }
}

/// Render argv for an error message (lossy: this is prose, not a round-trip).
fn render_argv(args: &[OsString]) -> String {
    args.iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A git CLI argument from a plain string.
fn os(text: impl AsRef<OsStr>) -> OsString {
    text.as_ref().to_os_string()
}

/// A path as a git CLI argument.
///
/// On unix a path is bytes and git accepts any of them, so the OsStr is passed
/// through untouched. Windows hands git a UTF-8 command line, so a non-UTF-8
/// path cannot be represented at all; it is rejected with
/// [WorktreeError::BadPath] instead of being lossily rewritten into a different
/// directory.
#[cfg(unix)]
fn path_arg(path: &Path) -> Result<OsString> {
    Ok(path.as_os_str().to_os_string())
}

/// Windows: git's argv is UTF-8, so a non-UTF-8 path cannot be passed along.
#[cfg(not(unix))]
fn path_arg(path: &Path) -> Result<OsString> {
    match path.to_str() {
        Some(_) => Ok(path.as_os_str().to_os_string()),
        None => Err(WorktreeError::BadPath {
            path: path.display().to_string(),
        }),
    }
}

/// Validate the repository and report whether it is bare.
///
/// "git rev-parse --git-dir" is the cheapest honest probe: it fails outside a
/// repository (including a directory that merely contains a .git file pointing
/// nowhere) and succeeds for both bare and non-bare repositories.
fn require_repo(repo: &Path) -> Result<bool> {
    if !repo.is_dir() {
        return Err(WorktreeError::NotAGitRepo {
            path: repo.display().to_string(),
            detail: "no such directory".to_string(),
        });
    }
    let probe = git(repo, &[os("rev-parse"), os("--git-dir")])?;
    if !probe.ok {
        let detail = probe
            .stderr
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        return Err(WorktreeError::NotAGitRepo {
            path: repo.display().to_string(),
            detail: if detail.is_empty() {
                "no .git found".to_string()
            } else {
                detail
            },
        });
    }
    let bare = git_ok(repo, &[os("rev-parse"), os("--is-bare-repository")])?;
    Ok(bare.trim() == "true")
}

/// The commit a local branch currently points at, or None when it does not
/// exist.
///
/// v3.0.6 (P1): used to decide whether recreating a worktree would reset
/// somebody's commits. `--quiet` plus an explicit exit check keeps "no such
/// branch" distinguishable from a git failure.
fn branch_tip(repo: &Path, branch: &str) -> Result<Option<String>> {
    let out = git(
        repo,
        &[
            os("rev-parse"),
            os("--verify"),
            os("--quiet"),
            OsString::from(format!("refs/heads/{branch}^{{commit}}")),
        ],
    )?;
    if out.ok {
        let tip = out.stdout.trim().to_string();
        return Ok(if tip.is_empty() { None } else { Some(tip) });
    }
    // 1 = "not a valid ref"; anything else is a real error worth reporting.
    if out.code == Some(1) || out.code == Some(128) {
        return Ok(None);
    }
    Err(out.into_error(&[os("rev-parse"), os(branch)]))
}

/// Is `ancestor` already contained in `descendant`?
fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let out = git(
        repo,
        &[
            os("merge-base"),
            os("--is-ancestor"),
            OsString::from(ancestor),
            OsString::from(descendant),
        ],
    )?;
    if out.ok {
        return Ok(true);
    }
    if out.code == Some(1) {
        return Ok(false);
    }
    Err(out.into_error(&[os("merge-base"), os("--is-ancestor")]))
}

/// Resolve any commit-ish to a full sha.
fn resolve_commit(repo: &Path, rev: &str) -> Result<String> {
    let rev = rev.trim();
    if rev.is_empty() {
        return Err(WorktreeError::UnknownBase {
            path: repo.display().to_string(),
            base: "<empty>".to_string(),
        });
    }
    let spec = format!("{rev}^{{commit}}");
    let out = git(
        repo,
        &[
            os("rev-parse"),
            os("--verify"),
            os("--quiet"),
            OsString::from(spec),
        ],
    )?;
    if !out.ok || out.stdout.trim().is_empty() {
        return Err(WorktreeError::UnknownBase {
            path: repo.display().to_string(),
            base: rev.to_string(),
        });
    }
    Ok(out.stdout.trim().to_string())
}

/// Resolve a local branch name to a sha, rejecting tags and remote refs.
fn resolve_branch(repo: &Path, branch: &str) -> Result<String> {
    let spec = format!("refs/heads/{branch}");
    let out = git(
        repo,
        &[
            os("rev-parse"),
            os("--verify"),
            os("--quiet"),
            OsString::from(&spec),
        ],
    )?;
    if !out.ok || out.stdout.trim().is_empty() {
        return Err(WorktreeError::UnknownBranch {
            path: repo.display().to_string(),
            branch: branch.to_string(),
        });
    }
    Ok(out.stdout.trim().to_string())
}

/// "git status --porcelain" lines for a working directory.
fn dirty_files(worktree: &Path) -> Result<Vec<String>> {
    let text = git_ok(
        worktree,
        &[
            os("status"),
            os("--porcelain=v1"),
            os("--untracked-files=normal"),
        ],
    )?;
    Ok(text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// Paths git considers unmerged after a failed merge.
fn unmerged_files(repo: &Path) -> Result<Vec<String>> {
    let text = git_ok(
        repo,
        &[os("diff"), os("--name-only"), os("--diff-filter=U")],
    )?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// The commit a worktree forked from: merge base of its HEAD and the repo HEAD.
fn divergence_base(repo: &Path, path: &Path) -> Result<String> {
    let repo_head = resolve_commit(repo, "HEAD")?;
    let out = git(
        path,
        &[os("merge-base"), os("HEAD"), OsString::from(&repo_head)],
    )?;
    let sha = out.stdout.trim().to_string();
    if out.ok && !sha.is_empty() {
        return Ok(sha);
    }
    Err(WorktreeError::NoMergeBase {
        repo: repo.display().to_string(),
        path: path.display().to_string(),
    })
}

/// Parse the porcelain form of "git worktree list".
///
/// Blocks are separated by a blank line and start with "worktree <path>";
/// "branch", "HEAD", "detached", "bare", "locked [reason]" and
/// "prunable [reason]" follow. Unknown keys are ignored on purpose, so a newer
/// git adding a key does not break listing.
fn parse_porcelain(text: &str) -> Vec<WorktreeInfo> {
    let mut out: Vec<WorktreeInfo> = Vec::new();
    let mut current: Option<WorktreeInfo> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if let Some(info) = current.take() {
                out.push(info);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(info) = current.take() {
                out.push(info);
            }
            current = Some(WorktreeInfo {
                path: PathBuf::from(rest),
                head: String::new(),
                branch: None,
                detached: false,
                bare: false,
                locked: None,
                prunable: None,
            });
            continue;
        }
        let Some(info) = current.as_mut() else {
            continue;
        };
        if let Some(rest) = line.strip_prefix("HEAD ") {
            info.head = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            let name = rest.trim();
            let name = name.strip_prefix("refs/heads/").unwrap_or(name);
            info.branch = Some(name.to_string());
        } else if line == "detached" {
            info.detached = true;
        } else if line == "bare" {
            info.bare = true;
        } else if let Some(rest) = line.strip_prefix("locked") {
            info.locked = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("prunable") {
            info.prunable = Some(rest.trim().to_string());
        }
    }
    if let Some(info) = current {
        out.push(info);
    }
    out
}

/// Parse "git diff --numstat" output into counts.
fn parse_numstat(text: &str) -> DiffSummary {
    let mut summary = DiffSummary::default();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(3, '\t');
        let adds = fields.next().unwrap_or("-");
        let dels = fields.next().unwrap_or("-");
        summary.files += 1;
        match (adds.parse::<u64>(), dels.parse::<u64>()) {
            (Ok(added), Ok(removed)) => {
                summary.insertions += added;
                summary.deletions += removed;
            }
            // A dash pair is git's marker for a binary path.
            _ => summary.binary_files += 1,
        }
    }
    summary
}

/// The last component of a path, used as the id when the branch is empty.
fn id_from_path(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Compare two paths the way git reports them (canonicalized).
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        // v3.0.6 (P2): canonicalize fails when the directory is GONE -- which is
        // exactly the stale-registration case this function is used to detect.
        // Returning false there meant a registration whose directory had been
        // deleted never matched its own path, so it was never cleaned up.
        // Lexical normalisation still compares the two spellings.
        _ => lexical_path(a) == lexical_path(b),
    }
}

/// Absolute, lexically normalised form of a path (no filesystem access).
fn lexical_path(p: &Path) -> PathBuf {
    use std::path::Component;
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let mut out = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real filesystem root for test repositories.
    ///
    /// /tmp on unix (explicitly, so the suite never writes inside the checkout
    /// or into a user's home directory); the OS temp dir elsewhere, because
    /// /tmp does not exist on Windows.
    #[cfg(unix)]
    fn scratch_root() -> PathBuf {
        PathBuf::from("/tmp")
    }

    /// Non-unix scratch root.
    #[cfg(not(unix))]
    fn scratch_root() -> PathBuf {
        std::env::temp_dir()
    }

    /// A throwaway repository plus the directory its worktrees live in.
    struct Fixture {
        _dir: tempfile::TempDir,
        base: PathBuf,
        repo: PathBuf,
    }

    impl Fixture {
        /// Directory a worktree for this id would be created in.
        fn worktree(&self, id: &str) -> PathBuf {
            self.base.join("wts").join(id)
        }

        /// A spec for this id at the standard worktree path.
        fn spec(&self, id: &str) -> WorktreeSpec {
            WorktreeSpec::new(self.repo.as_path(), id, "HEAD", self.worktree(id))
        }
    }

    fn write_file(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(path, text).expect("write test file");
    }

    fn canon(p: &Path) -> PathBuf {
        let c = p.canonicalize().expect("canonical");
        let s = c.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest.to_string());
        }
        c
    }

    /// Run git, assert success, return stdout.
    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// One commit, using the fixture identity configured by [fixture].
    fn commit(dir: &Path, message: &str) {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-m", message]);
    }

    /// A repository on branch "main" with one committed file.
    fn fixture() -> Fixture {
        let dir = tempfile::Builder::new()
            .prefix("close-wt-")
            .tempdir_in(scratch_root())
            .expect("scratch temp dir");
        let base = canon(dir.path());
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).expect("create repo dir");
        run(&repo, &["init", "-b", "main"]);
        run(&repo, &["config", "user.name", "Close Worktree Test"]);
        run(&repo, &["config", "user.email", "worktree@test.invalid"]);
        run(&repo, &["config", "commit.gpgsign", "false"]);
        // Windows checkouts would otherwise convert LF to CRLF and every
        // content assertion below compares exact bytes.
        run(&repo, &["config", "core.autocrlf", "false"]);
        write_file(&repo.join("README.md"), "seed\n");
        commit(&repo, "seed");
        Fixture {
            _dir: dir,
            base,
            repo,
        }
    }

    #[test]
    fn create_puts_worktree_on_prefixed_branch() {
        let fx = fixture();
        let spec = fx.spec("agent-1");
        let wt = create(&fx.repo, &spec).expect("create worktree");
        assert_eq!(wt.branch, "close/wt/agent-1");
        assert!(wt.head.len() >= 40, "full sha from rev-parse HEAD");
        assert!(wt.path.join("README.md").is_file());
        let listed = list(&fx.repo).expect("list worktrees");
        assert_eq!(listed.len(), 2);
        assert!(listed
            .iter()
            .any(|info| info.branch.as_deref() == Some("close/wt/agent-1")));
    }

    #[test]
    fn create_rejects_duplicate_worktree() {
        let fx = fixture();
        let spec = fx.spec("agent-1");
        create(&fx.repo, &spec).expect("first create");
        let err = create(&fx.repo, &spec).expect_err("second create must fail");
        assert!(matches!(err, WorktreeError::PathExists { .. }), "{err:?}");
    }

    #[test]
    fn create_rejects_branch_already_checked_out() {
        let fx = fixture();
        create(&fx.repo, &fx.spec("agent-1")).expect("first create");
        let mut second = fx.spec("agent-1");
        second.path = fx.worktree("somewhere-else");
        let err = create(&fx.repo, &second).expect_err("same branch must fail");
        match err {
            WorktreeError::BranchInUse { branch, .. } => {
                assert_eq!(branch, "close/wt/agent-1");
            }
            other => panic!("expected BranchInUse, got {other:?}"),
        }
    }

    #[test]
    fn create_rejects_existing_path() {
        let fx = fixture();
        let path = fx.worktree("agent-2");
        std::fs::create_dir_all(&path).expect("pre-create dir");
        let spec = WorktreeSpec::new(fx.repo.as_path(), "agent-2", "HEAD", path.clone());
        let err = create(&fx.repo, &spec).expect_err("existing dir must fail");
        assert!(matches!(err, WorktreeError::PathExists { .. }), "{err:?}");
    }

    #[test]
    fn create_rejects_unknown_base_ref() {
        let fx = fixture();
        let spec = WorktreeSpec::new(fx.repo.as_path(), "agent-3", "no-such-ref", fx.worktree("agent-3"));
        let err = create(&fx.repo, &spec).expect_err("unknown base must fail");
        match err {
            WorktreeError::UnknownBase { base, .. } => assert_eq!(base, "no-such-ref"),
            other => panic!("expected UnknownBase, got {other:?}"),
        }
        assert!(!fx.worktree("agent-3").exists(), "nothing may be created");
    }

    #[test]
    fn create_rejects_non_git_directory() {
        let dir = tempfile::Builder::new()
            .prefix("close-wt-plain-")
            .tempdir_in(scratch_root())
            .expect("plain dir");
        let plain = canon(dir.path());
        let spec = WorktreeSpec::new(plain.as_path(), "agent-4", "HEAD", plain.join("wt"));
        let err = create(&plain, &spec).expect_err("non-git must fail");
        assert!(matches!(err, WorktreeError::NotAGitRepo { .. }), "{err:?}");
    }

    #[test]
    fn create_rejects_repo_mismatch() {
        let fx = fixture();
        let mut spec = fx.spec("agent-5");
        spec.repo = fx.base.join("other-repo");
        let err = create(&fx.repo, &spec).expect_err("mismatch must fail");
        assert!(matches!(err, WorktreeError::RepoMismatch { .. }), "{err:?}");
    }

    #[test]
    fn create_derives_branch_from_path_when_empty() {
        let fx = fixture();
        let mut spec = fx.spec("ignored");
        spec.branch = String::new();
        spec.path = fx.worktree("agent-7");
        let wt = create(&fx.repo, &spec).expect("create worktree");
        assert_eq!(wt.branch, "close/wt/agent-7");
    }

    #[test]
    fn create_accepts_explicitly_prefixed_branch() {
        let fx = fixture();
        let mut spec = fx.spec("ignored");
        spec.branch = "close/wt/agent-9".to_string();
        let wt = create(&fx.repo, &spec).expect("create worktree");
        assert_eq!(wt.branch, "close/wt/agent-9");
    }
    // ---- v3.0.6 P1: recreating an id must not reset real work ------------

    /// v3.0.6 (P2): canonicalize fails once the directory is gone, which is
    /// exactly the stale-registration case -- and the old fallback returned
    /// "different", so a registration whose directory vanished never matched.
    #[test]
    fn a_deleted_directory_still_matches_its_own_path() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("wts").join("agent-1");
        assert!(!gone.exists());
        // Same path, two spellings, neither existing.
        let spelled = dir.path().join("wts").join(".").join("agent-1");
        assert!(same_path(&gone, &spelled), "a missing path must still match itself");
        // A genuinely different path stays different.
        let other = dir.path().join("wts").join("agent-2");
        assert!(!same_path(&gone, &other));
    }

    /// The reported bug: remove a worktree whose branch carries an unmerged
    /// commit, recreate the same id, and `worktree add -B` moved the branch back
    /// to the base -- the commit stayed in the object database, reachable from
    /// nothing.
    #[test]
    fn recreating_an_id_never_resets_unmerged_commits() {
        let fx = fixture();
        let spec = fx.spec("agent-1");
        let wt = create(&fx.repo, &spec).expect("create");
        write_file(&wt.path.join("work.txt"), "real work\n");
        commit(&wt.path, "work that was never merged");
        let tip = run(&wt.path, &["rev-parse", "HEAD"]).trim().to_string();
        wt.remove(false).expect("remove the worktree");

        let err = create(&fx.repo, &spec).expect_err("the reset must be refused");
        match err {
            WorktreeError::BranchWouldReset { branch, tip: named } => {
                assert_eq!(branch, "close/wt/agent-1");
                assert_eq!(named, tip, "the error names the commit that would be lost");
            }
            other => panic!("expected BranchWouldReset, got {other:?}"),
        }
        // The work is still there: the branch was not moved.
        let after = run(&fx.repo, &["rev-parse", "close/wt/agent-1"]).trim().to_string();
        assert_eq!(after, tip, "the branch must still point at the unmerged commit");
    }

    /// The documented recreate case still works: a branch with nothing on it.
    #[test]
    fn recreating_an_unused_id_still_works() {
        let fx = fixture();
        let spec = fx.spec("agent-2");
        let wt = create(&fx.repo, &spec).expect("create");
        wt.remove(false).expect("remove the worktree");
        let again = create(&fx.repo, &spec).expect("nothing can be lost, so recreate");
        assert_eq!(again.branch, "close/wt/agent-2");
    }

    #[test]
    fn list_reports_main_and_linked_worktrees() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        let infos = list(&fx.repo).expect("list");
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].path, fx.repo, "main checkout comes first");
        assert_eq!(infos[0].branch.as_deref(), Some("main"));
        assert!(!infos[0].bare);
        assert!(!infos[0].detached);
        assert!(same_path(&infos[1].path, &wt.path));
        assert_eq!(infos[1].head, wt.head);
    }

    #[test]
    fn list_reports_detached_worktree() {
        let fx = fixture();
        let path = fx.worktree("detached");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir wts");
        run(
            &fx.repo,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().expect("utf8 path"),
                "main",
            ],
        );
        let infos = list(&fx.repo).expect("list");
        let entry = infos
            .iter()
            .find(|info| same_path(&info.path, &path))
            .expect("detached entry listed");
        assert!(entry.detached);
        assert!(entry.branch.is_none());
    }

    #[test]
    fn list_rejects_non_git_directory() {
        let dir = tempfile::Builder::new()
            .prefix("close-wt-plain-")
            .tempdir_in(scratch_root())
            .expect("plain dir");
        let err = list(dir.path()).expect_err("non-git must fail");
        assert!(matches!(err, WorktreeError::NotAGitRepo { .. }), "{err:?}");
    }

    #[test]
    fn remove_deletes_clean_worktree() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        remove(&fx.repo, &wt.path, false).expect("remove clean worktree");
        assert!(!wt.path.exists());
        assert_eq!(list(&fx.repo).expect("list").len(), 1);
    }

    #[test]
    fn remove_refuses_modified_file() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("README.md"), "uncommitted\n");
        let err = remove(&fx.repo, &wt.path, false).expect_err("dirty must fail");
        match err {
            WorktreeError::Dirty { files, .. } => {
                assert!(
                    files.iter().any(|line| line.contains("README.md")),
                    "reason must name the file: {files:?}"
                );
            }
            other => panic!("expected Dirty, got {other:?}"),
        }
        assert!(wt.path.exists(), "refused removal leaves the worktree");
        assert_eq!(list(&fx.repo).expect("list").len(), 2);
    }

    #[test]
    fn remove_refuses_untracked_file() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("scratch.txt"), "notes\n");
        let err = remove(&fx.repo, &wt.path, false).expect_err("untracked must fail");
        match err {
            WorktreeError::Dirty { files, .. } => {
                assert!(files.iter().any(|line| line.contains("scratch.txt")));
            }
            other => panic!("expected Dirty, got {other:?}"),
        }
    }

    #[test]
    fn remove_force_discards_changes() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("README.md"), "uncommitted\n");
        write_file(&wt.path.join("scratch.txt"), "notes\n");
        remove(&fx.repo, &wt.path, true).expect("forced removal");
        assert!(!wt.path.exists());
    }

    #[test]
    fn remove_rejects_main_checkout() {
        let fx = fixture();
        let err = remove(&fx.repo, &fx.repo, false).expect_err("main must be refused");
        assert!(matches!(err, WorktreeError::MainCheckout { .. }), "{err:?}");
        assert!(fx.repo.join("README.md").is_file());
    }

    #[test]
    fn remove_rejects_unregistered_path() {
        let fx = fixture();
        let err = remove(&fx.repo, &fx.base.join("not-a-worktree"), false)
            .expect_err("unknown path must fail");
        assert!(matches!(err, WorktreeError::NotFound { .. }), "{err:?}");
    }

    #[test]
    fn remove_reports_stale_registration() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        std::fs::remove_dir_all(&wt.path).expect("delete worktree dir behind git's back");
        let err = remove(&fx.repo, &wt.path, true).expect_err("stale entry must be reported");
        assert!(
            matches!(err, WorktreeError::StaleRegistration { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn diff_summary_counts_committed_changes() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("README.md"), "seed\nextra\n");
        write_file(&wt.path.join("notes.txt"), "one\ntwo\n");
        commit(&wt.path, "child work");
        let summary = diff_summary(&fx.repo, &wt.path).expect("diff summary");
        assert_eq!(
            summary,
            DiffSummary {
                files: 2,
                insertions: 3,
                deletions: 0,
                binary_files: 0,
            }
        );
    }

    #[test]
    fn diff_summary_counts_uncommitted_changes() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("README.md"), "seed\ndirty\n");
        let summary = diff_summary(&fx.repo, &wt.path).expect("diff summary");
        assert_eq!(summary.files, 1);
        assert_eq!(summary.insertions, 1);
        assert_eq!(summary.deletions, 0);
    }

    #[test]
    fn diff_summary_is_empty_for_new_worktree() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        let summary = diff_summary(&fx.repo, &wt.path).expect("diff summary");
        assert_eq!(summary, DiffSummary::default());
    }

    #[test]
    fn diff_summary_counts_binary_paths() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        std::fs::write(wt.path.join("blob.bin"), [0u8, 1, 2, 3]).expect("write binary");
        commit(&wt.path, "binary");
        let summary = diff_summary(&fx.repo, &wt.path).expect("diff summary");
        assert_eq!(summary.files, 1);
        assert_eq!(summary.binary_files, 1);
        assert_eq!(summary.insertions, 0);
        assert_eq!(summary.deletions, 0);
    }

    #[test]
    fn diff_summary_rejects_missing_path() {
        let fx = fixture();
        let err = diff_summary(&fx.repo, &fx.base.join("gone")).expect_err("missing path");
        assert!(matches!(err, WorktreeError::NotFound { .. }), "{err:?}");
    }

    #[test]
    fn merge_back_fast_forwards_target() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("child.txt"), "from child\n");
        commit(&wt.path, "child work");
        let outcome = merge_back(&fx.repo, &wt.path, "main").expect("merge back");
        match outcome {
            MergeOutcome::FastForward { target, commit } => {
                assert_eq!(target, "main");
                assert_eq!(commit, run(&fx.repo, &["rev-parse", "HEAD"]).trim());
            }
            other => panic!("expected FastForward, got {other:?}"),
        }
        assert!(fx.repo.join("child.txt").is_file());
        assert_eq!(run(&fx.repo, &["status", "--porcelain"]).trim(), "");
    }

    #[test]
    fn merge_back_creates_merge_commit_when_target_moved() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("child.txt"), "from child\n");
        commit(&wt.path, "child work");
        write_file(&fx.repo.join("main.txt"), "from main\n");
        commit(&fx.repo, "main moves");
        let outcome = merge_back(&fx.repo, &wt.path, "main").expect("merge back");
        assert!(
            matches!(outcome, MergeOutcome::Merged { .. }),
            "expected a merge commit, got {outcome:?}"
        );
        assert!(fx.repo.join("child.txt").is_file());
        assert!(fx.repo.join("main.txt").is_file());
        let parents = run(&fx.repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(parents.split_whitespace().count(), 3, "two parents");
    }

    #[test]
    fn merge_back_reports_conflicts_without_resolving() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("README.md"), "from child\n");
        commit(&wt.path, "child edits readme");
        write_file(&fx.repo.join("README.md"), "from main\n");
        commit(&fx.repo, "main edits readme");

        let err = merge_back(&fx.repo, &wt.path, "main").expect_err("conflict expected");
        match err {
            WorktreeError::Conflicted { files, .. } => {
                assert!(
                    files.iter().any(|file| file == "README.md"),
                    "conflict list must name the file: {files:?}"
                );
            }
            other => panic!("expected Conflicted, got {other:?}"),
        }
        // No ours/theirs pick, no leftover merge state, no conflict markers.
        assert_eq!(run(&fx.repo, &["status", "--porcelain"]).trim(), "");
        let content = std::fs::read_to_string(fx.repo.join("README.md")).expect("read readme");
        assert_eq!(content, "from main\n");
        assert!(!content.contains("<<<<<<<"));
        let branches = run(&fx.repo, &["branch", "--list", "close/wt/*"]);
        assert!(branches.contains("close/wt/agent-1"));
        assert!(wt.path.join("README.md").is_file(), "worktree is untouched");
    }

    #[test]
    fn merge_back_reports_already_merged() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        let outcome = merge_back(&fx.repo, &wt.path, "main").expect("merge back");
        assert!(
            matches!(outcome, MergeOutcome::AlreadyMerged { .. }),
            "{outcome:?}"
        );
    }

    #[test]
    fn merge_back_rejects_unknown_target_branch() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("child.txt"), "x\n");
        commit(&wt.path, "child work");
        let err = merge_back(&fx.repo, &wt.path, "nope").expect_err("unknown branch");
        match err {
            WorktreeError::UnknownBranch { branch, .. } => assert_eq!(branch, "nope"),
            other => panic!("expected UnknownBranch, got {other:?}"),
        }
    }

    #[test]
    fn merge_back_requires_target_checked_out() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("child.txt"), "x\n");
        commit(&wt.path, "child work");
        run(&fx.repo, &["checkout", "-b", "other"]);
        let err = merge_back(&fx.repo, &wt.path, "main").expect_err("wrong checkout");
        match err {
            WorktreeError::NotOnBranch { current, target, .. } => {
                assert_eq!(current, "other");
                assert_eq!(target, "main");
            }
            other => panic!("expected NotOnBranch, got {other:?}"),
        }
    }

    #[test]
    fn merge_back_refuses_dirty_target() {
        let fx = fixture();
        let wt = create(&fx.repo, &fx.spec("agent-1")).expect("create");
        write_file(&wt.path.join("child.txt"), "x\n");
        commit(&wt.path, "child work");
        write_file(&fx.repo.join("README.md"), "parent edits\n");
        let err = merge_back(&fx.repo, &wt.path, "main").expect_err("dirty target");
        assert!(matches!(err, WorktreeError::Dirty { .. }), "{err:?}");
    }

    #[test]
    fn merge_back_rejects_bare_repository() {
        let dir = tempfile::Builder::new()
            .prefix("close-wt-bare-")
            .tempdir_in(scratch_root())
            .expect("bare dir");
        let bare = canon(dir.path()).join("bare.git");
        run(dir.path(), &["init", "--bare", bare.to_str().expect("utf8 path")]);
        let err = merge_back(&bare, &bare, "main").expect_err("bare must fail");
        assert!(matches!(err, WorktreeError::Bare { .. }), "{err:?}");
    }

    #[test]
    fn branch_name_sanitizes_illegal_characters() {
        let name = branch_name("agent 1:bad*name..x");
        assert_eq!(name, "close/wt/agent-1-bad-name-x");
        assert!(!name.contains(".."));
        assert!(!name.contains(' '));
        assert!(!name.contains(':'));
        let fx = fixture();
        run(&fx.repo, &["check-ref-format", "--branch", name.as_str()]);
    }

    #[test]
    fn branch_name_normalizes_empty_id() {
        assert_eq!(branch_name(""), "close/wt/wt");
        assert_eq!(branch_name("   "), "close/wt/wt");
        assert_eq!(branch_name("a//b"), "close/wt/a/b");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(path, text).expect("write");
    }

    /// Canonical path in the spelling git.exe accepts: Rust's canonicalize
    /// returns the verbatim form (`\\?\C:\...`) on Windows, and git turns that
    /// into `//?/C:/...`, which it cannot mkdir.
    fn canon(p: &Path) -> PathBuf {
        let c = p.canonicalize().expect("canonical");
        let s = c.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest.to_string());
        }
        c
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// P2-27: diff_summary asked git diff --numstat <base>, which never
    /// mentions an untracked file - so a child that created a new file and did
    /// not commit it reported "nothing changed".
    #[test]
    fn p2_27_diff_summary_counts_untracked_files() {
        let scratch = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
        let dir = tempfile::Builder::new()
            .prefix("close-wt-p227-")
            .tempdir_in(scratch)
            .expect("tempdir");
        let base = canon(dir.path());
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "P2 Test"]);
        git(&repo, &["config", "user.email", "p2@test.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        write(&repo.join("README.md"), "seed\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-m", "seed"]);
        let wt_path = base.join("wts").join("child");
        let wt = create(&repo, &WorktreeSpec::new(repo.as_path(), "child", "HEAD", wt_path)).expect("create");
        // Untracked new text file and untracked binary file, nothing committed.
        write(&wt.path.join("new.txt"), "one\ntwo\nthree\n");
        std::fs::write(wt.path.join("bin.dat"), [0u8, 1, 2, 3]).expect("write bin");
        let summary = diff_summary(&repo, &wt.path).expect("diff summary");
        assert_eq!(summary.files, 2, "both untracked files must be counted: {summary:?}");
        assert_eq!(summary.insertions, 3, "new.txt has three lines: {summary:?}");
        assert_eq!(summary.binary_files, 1, "the NUL-bearing file is binary: {summary:?}");
    }
}
