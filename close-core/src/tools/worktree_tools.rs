//! `enter_worktree` / `exit_worktree` - the user-visible git worktree.
//!
//! The worktree kernel (crate::worktree) already creates, lists and compares
//! git worktrees; it was only used for the internal isolation of parallel
//! sub-agents. These two tools put it under the user's control:
//!
//! * `enter_worktree` puts THIS SESSION into a worktree. Every tool the
//!   session runs afterwards resolves its paths inside that worktree, so two
//!   experiments can run side by side without the user changing directory.
//! * `exit_worktree` takes the session back to the checkout it came from.
//!
//! Two rules the tools enforce:
//!
//! * **No automatic merge.** Leaving a worktree reports what changed in it
//!   and leaves it in place. Merging is a separate, explicit act.
//! * **The pool is bounded.** A worktree is created under the Close data
//!   directory, never inside the user's repository, and an existing worktree
//!   is reused rather than recreated.

use std::path::PathBuf;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// The conversation this tool call belongs to.
fn session_id() -> String {
    let task = crate::journal::current_task();
    crate::journal::task_session(&task).unwrap_or_default()
}

/// The checkout the session started from.
fn base_dir() -> PathBuf {
    let sid = session_id();
    if let Some(session) = crate::session_worktree::current(&sid) {
        return session.base_dir;
    }
    crate::tools::use_skill::current_workspace()
}

/// The session's worktree, if it is in one.
fn current_session() -> Option<crate::session_worktree::WorktreeSession> {
    crate::session_worktree::current(&session_id())
}

pub struct EnterWorktreeTool;

impl Tool for EnterWorktreeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "enter_worktree".to_string(),
            description: "Create or reuse a git worktree for this session so parallel experiments stay apart. From then on the session's tools work inside that directory; exit_worktree returns to the original checkout. Nothing is ever merged automatically."
                .to_string(),
            parameters: crate::tool::object_schema(
                vec!["name"],
                serde_json::json!({
                    "name": {
                        "type": "string",
                        "description": "Name of the worktree; it becomes the directory name in the local worktree pool and the branch suffix."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Optional branch name for the worktree. The default is close/wt/<name>."
                    },
                    "base_ref": {
                        "type": "string",
                        "description": "Optional commit-ish the worktree starts at. The default is HEAD."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .unwrap_or("");
        if name.is_empty() {
            return Err(anyhow::anyhow!(
                "enter_worktree: missing 'name' (the worktree name, e.g. \"feature-x\")"
            ));
        }
        let branch = args.get("branch").and_then(|v| v.as_str()).unwrap_or("");
        let base_ref = args.get("base_ref").and_then(|v| v.as_str()).unwrap_or("");
        let sid = session_id();
        let base = base_dir();
        let session = crate::session_worktree::enter(&sid, &base, name, branch, base_ref)?;
        let diff = crate::session_worktree::diff_summary(&session);
        Ok(format!(
            "Entered the worktree.\n{}\nWorking directory: {}\nBranch: {}\nChanged files so far: {} ({} insertions, {} deletions).\n\
             The session's tools now resolve paths inside that directory. Call exit_worktree to return; nothing is merged for you.",
            session.summary(),
            session.path.display(),
            session.branch,
            diff.files,
            diff.insertions,
            diff.deletions,
        ))
    }

    /// Creating a worktree writes to disk, so the call is not read-only.
    fn read_only(&self) -> bool {
        false
    }
}

pub struct ExitWorktreeTool;

impl Tool for ExitWorktreeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "exit_worktree".to_string(),
            description: "Leave the worktree this session is in and return to the checkout it came from. Reports what changed inside the worktree; the worktree itself and its branch are kept, and nothing is merged into the original checkout."
                .to_string(),
            parameters: crate::tool::object_schema(
                Vec::<&str>::new(),
                serde_json::json!({}),
            ),
        }
    }

    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let sid = session_id();
        let Some(session) = current_session() else {
            return Ok(
                "This session is not in a worktree; it already works in its own checkout. \
                 Nothing to do."
                    .to_string(),
            );
        };
        let diff = crate::session_worktree::diff_summary(&session);
        crate::session_worktree::leave(&sid);
        Ok(format!(
            "Left the worktree.\n{}\nChanged files: {} ({} insertions, {} deletions).\n\
             Back in: {}\nThe worktree and its branch are kept as they are. Review it and merge it yourself when you are happy with it.",
            session.summary(),
            diff.files,
            diff.insertions,
            diff.deletions,
            session.base_dir.display(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entering_without_a_name_is_refused_with_the_argument_name() {
        let err = EnterWorktreeTool.run(serde_json::json!({})).expect_err("must refuse");
        assert!(err.to_string().contains("name"), "{err}");
    }

    #[test]
    fn exiting_a_session_without_a_worktree_is_a_no_op() {
        let sid = session_id();
        // Make sure this test session is not in a worktree.
        crate::session_worktree::leave(&sid);
        let out = ExitWorktreeTool.run(serde_json::json!({})).expect("no-op");
        assert!(out.contains("not in a worktree"), "{out}");
    }

    #[test]
    fn the_tools_are_not_read_only() {
        assert!(!EnterWorktreeTool.read_only());
        assert!(!ExitWorktreeTool.read_only());
    }
}