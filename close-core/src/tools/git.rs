//! `git` tools — status / diff / restore.
//!
//! Git integration (reviewability + rollback). Per the
//! coding-agent engineering doc: "Without Git an agent is highly destructive;
//! Git provides the snapshot / rollback / diff / review entry points that make
//! users willing to let it act at all."
//!
//! - `git_status`: working-tree status (short, with untracked).
//! - `git_diff`: unified diff vs HEAD (optionally `--stat` or a single path).
//! - `git_restore`: restore a modified tracked file to HEAD (safety-gated:
//!   only restores files that actually have uncommitted changes, and reports
//!   the diff that was reverted).

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// Run `git <args>` in `dir` with a timeout; returns (success, output).
fn run_git(args: &[String], dir: &str, timeout_secs: u64) -> anyhow::Result<(bool, String)> {
    use std::process::Stdio;

    // v3.0 R10-B: git bounds itself (30s for a read); the configured CEILING
    // still applies, so a machine set to 5s does not wait 30.
    let timeout_secs = crate::tool_timeout::resolve(Some(timeout_secs), timeout_secs);

    // v1.0.117 (post-review): git is a child process too. Rooting the policy at
    // the repository keeps its writes (.git/index, checkout) inside the tree.
    let policy = crate::sandbox::Policy::new(crate::sandbox::mode(), dir);
    let mut cmd = crate::sandbox::command(&policy, "git", args)?;
    crate::sandbox::ensure_tool_dir(dir)?;
    cmd.current_dir(dir)
        // v1.0.126: read-only git commands otherwise take optional index locks.
        // Under a read-only sandbox (or a loaded suite) that lock write can fail
        // and `git diff` returns an empty result for a real change. Telling git
        // not to take optional locks keeps read commands read-only.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::util::hide_console(&mut cmd);
    // T-P2-54: a git hook (or a pager) is a DESCENDANT; `kill -<pid>` only
    // reaches it when git leads its own process group.
    crate::tools::child_proc::own_process_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Err(anyhow::anyhow!("git not found or failed to start: {e}")),
    };
    let pid = child.id();
    let call_id = uuid::Uuid::new_v4().to_string();
    // v1.0.126: a global Stop kills every REGISTERED child. Read-only git
    // commands are short and must not be collateral damage of a Stop aimed at
    // another task: a killed `git status` used to return empty output, which the
    // tools reported as "clean working tree" (the workspace_v107 / git test
    // flake). Write commands stay registered so Stop can interrupt them.
    let read_only = matches!(
        args.first().map(|s| s.as_str()),
        Some("status" | "diff" | "log" | "show" | "rev-parse" | "branch" | "cat-file" | "ls-files")
    );
    let registered = !read_only;
    if registered {
        crate::process_registry::register_process(pid, &call_id);
    }

    // Drain BOTH pipes on threads that are never joined (a child that fills
    // either pipe would otherwise block forever and be reported as a spurious
    // timeout; git also prints revision/usage errors on stderr).
    //
    // v3.0.6 tool audit (T-P1-14 / T-P2-54): this used to be `lines().map_while
    // (Result::ok)`, which STOPS at the first invalid-UTF-8 byte and silently
    // returns the diff up to that point — a path or a Chinese comment in the
    // middle of a diff made the rest of the change list disappear, and the tool
    // still reported success. Raw bytes are decoded lossily now, so every line
    // survives. `thread::scope` also waited for those readers on the way out, so
    // a git process that left a hook or a pager holding the pipe hung the tool
    // (the scope joins at its end, after the timeout had already fired).
    let stdout_c = child
        .stdout
        .take()
        .map(|s| crate::tools::child_proc::OutputCollector::spawn(s, 32 * 1024 * 1024, std::sync::Arc::new(|_: &str| {})));
    let stderr_c = child
        .stderr
        .take()
        .map(|s| crate::tools::child_proc::OutputCollector::spawn(s, 32 * 1024 * 1024, std::sync::Arc::new(|_: &str| {})));

    let (status, timed_out) = {
        let start = std::time::Instant::now();
        // v1.0.126: `ExitStatus::default()` is exit 0 on Unix. A `try_wait`
        // error (or a child killed between polls) therefore looked like a
        // SUCCESSFUL git command with empty output — `git_restore` reported
        // "restored" while the file was untouched. Keep Option and treat a
        // missing status as failure.
        let mut status: Option<std::process::ExitStatus> = None;
        let mut timed_out = false;
        loop {
            match child.try_wait() {
                Ok(Some(st)) => {
                    status = Some(st);
                    break;
                }
                Ok(None) => {
                    if start.elapsed().as_secs() > timeout_secs {
                        timed_out = true;
                        crate::process_registry::kill_process_tree(pid);
                        // T-P2-54: the kill was not followed by a `wait`, so the
                        // child stayed a ZOMBIE for the life of the process — and
                        // the pipe readers (which only see EOF when it is reaped)
                        // kept the scope blocked.
                        let _ = child.wait();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
        (status, timed_out)
    };

    if registered {
        crate::process_registry::unregister_process(pid);
    }
    if timed_out {
        // v3.0 R10-B: a killed command is a failed tool call, not a result.
        // The text is unchanged so a caller can still recognise it.
        return Err(anyhow::anyhow!(
            "Tool timeout after {timeout_secs}s. {{timeout:true, elapsed_s:{timeout_secs}}} the git command was killed."
        ));
    }
    let grace = std::time::Duration::from_millis(500);
    let stdout_txt = stdout_c.map(|c| c.take(grace)).unwrap_or_default();
    let stderr_txt = stderr_c.map(|c| c.take(grace)).unwrap_or_default();
    // Prefer stdout, but surface stderr when there is no stdout so callers can
    // react to git's error messages (e.g. the fresh-repo fallback in git_diff).
    let text = if stdout_txt.trim().is_empty() { stderr_txt } else { stdout_txt };
    let success = status.map(|s| s.success()).unwrap_or(false);
    Ok((success, text))
}

fn dir_of(args: &ToolArgs) -> String {
    // v1.0.130: a bare "." used to mean the app process cwd, not the workspace.
    let raw = args.get("dir").and_then(|v| v.as_str()).unwrap_or("");
    crate::sandbox::resolve_tool_dir(raw)
        .to_string_lossy()
        .to_string()
}

fn tool_spec(
    name: &str,
    description: &str,
    required: &[&str],
    extra_props: serde_json::Value,
) -> ToolSpec {
    let mut props = serde_json::json!({
        "dir": { "type": "string", "description": "Project directory to run git in (default: current working directory)" }
    });
    if let serde_json::Value::Object(map) = &mut props {
        if let serde_json::Value::Object(extra) = extra_props {
            map.extend(extra);
        }
    }
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters: crate::tool::object_schema(required.to_vec(), props),
    }
}

/// `git_status` — working-tree status. Read-only, safe in Plan mode.
pub struct GitStatusTool;
impl Tool for GitStatusTool {
    fn spec(&self) -> ToolSpec {
        tool_spec(
            "git_status",
            "Show the git working-tree status: modified/staged/untracked files (short format). \
             Use this to understand what has changed before reporting or before further edits.",
            &["dir"],
            serde_json::json!({}),
        )
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let dir = dir_of(&args);
        let (_, out) = run_git(
            &["status".into(), "--short".into(), "--untracked-files=all".into(), "--branch".into()],
            &dir,
            30,
        )?;
        if out.trim().is_empty() {
            return Ok("(clean working tree — no changes)".to_string());
        }
        Ok(out)
    }
}

/// `git_diff` — unified diff vs HEAD. Read-only, safe in Plan mode.
pub struct GitDiffTool;
impl Tool for GitDiffTool {
    fn spec(&self) -> ToolSpec {
        tool_spec(
            "git_diff",
            "Show the unified diff of uncommitted changes vs HEAD. Pass `path` to limit to one file, \
             or `stat=true` for a one-line summary per file. Use this to produce a reviewable change \
             list after editing.",
            &["dir"],
            serde_json::json!({
                "path": { "type": "string", "description": "Optional file path to limit the diff to" },
                "stat": { "type": "boolean", "description": "Only show a per-file summary (default false)" }
            }),
        )
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let dir = dir_of(&args);
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let stat = args.get("stat").and_then(|v| v.as_bool()).unwrap_or(false);

        let mut base: Vec<String> = vec!["diff".into()];
        if stat {
            base.push("--stat".into());
        }
        base.push("HEAD".into());
        if !path.is_empty() {
            base.push("--".into());
            base.push(path.into());
        }
// If there are no commits yet (fresh repo), `git diff HEAD` errors;
// fall back to `git diff` (unstaged only).
        let (ok, out) = run_git(&base, &dir, 30)?;
        if !ok && (out.contains("bad revision") || out.contains("unknown revision") || out.contains("ambiguous")) {
            // Fresh repo (no HEAD yet): fall back to the working-tree diff,
            // preserving the caller's flags (don't force --stat, don't pass an
            // empty pathspec).
            let mut fb: Vec<String> = vec!["diff".into()];
            if stat {
                fb.push("--stat".into());
            }
            if !path.is_empty() {
                fb.push("--".into());
                fb.push(path.into());
            }
            let (_, out2) = run_git(&fb, &dir, 30)?;
            return Ok(if out2.trim().is_empty() { "(no changes)".into() } else { out2 });
        }
        if out.trim().is_empty() {
            return Ok("(no uncommitted changes)".to_string());
        }
        Ok(out)
    }
}

/// P2-68: does a porcelain-short status line describe a tracked change?
///
/// Untracked (`??`) and ignored (`!!`) entries are not restorable; every other
/// non-blank two-column code (M, D, R, C, T, U...) is a change to HEAD.
fn status_line_has_changes(line: &str) -> bool {
    let code: String = line.chars().take(2).collect();
    if code.chars().count() < 2 || code == "??" || code == "!!" {
        return false;
    }
    code.chars().any(|c| c != ' ')
}

/// `git_restore` — restore a modified tracked file to HEAD. Side-effecting.
pub struct GitRestoreTool;
impl Tool for GitRestoreTool {
    fn spec(&self) -> ToolSpec {
        tool_spec(
            "git_restore",
            "Discard uncommitted changes to a tracked file, restoring it to HEAD. \
             Only works on files that are currently modified (git status shows them); \
             refuses to restore clean or untracked files. Returns the diff that was reverted.",
            &["dir", "path"],
            serde_json::json!({}),
        )
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let dir = dir_of(&args);
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if path.is_empty() {
            return Err(anyhow::anyhow!("git_restore: missing 'path'"));
        }
        // Safety gate 1: the file must have uncommitted changes (tracked + modified).
        let (_, status_out) = run_git(
            &["status".into(), "--short".into(), "--".into(), path.into()],
            &dir,
            30,
        )?;
        // P2-68: only M/MM/AM counted as "has changes", so a deleted (" D"),
        // renamed ("R ") or type-changed ("T ") tracked file was answered with
        // "no uncommitted changes" and never restored.
        let is_modified = status_out.lines().any(status_line_has_changes);
        if !is_modified {
            return Ok(format!(
                "git_restore: '{path}' has no uncommitted changes (or is not a tracked file); nothing was done."
            ));
        }
        // Capture the diff before restoring (reviewable).
        // v3.0.6 tool audit (T-P1-15): `git diff -- <path>` compares the WORKING
        // TREE to the INDEX, so a STAGED change shows nothing — while the
        // restore below wipes both sides. The tool then reported
        // "(no diff captured)" for a change it had just discarded. `git diff
        // HEAD` is the delta the restore actually reverts.
        let (_, before) = run_git(
            &["diff".into(), "HEAD".into(), "--".into(), path.into()],
            &dir,
            30,
        )?;
        // v1.0.126: `git restore` without a source restores from the INDEX, not
        // HEAD. A staged change was therefore "restored" to the staged content
        // and the command still exited 0 (the restore test reproduced this when
        // a test-side `git reset` was interrupted). Restore both the index and
        // the working tree from HEAD, which is what the tool promises.
        let (ok, out) = run_git(
            &[
                "restore".into(),
                "--source=HEAD".into(),
                "--staged".into(),
                "--worktree".into(),
                "--".into(),
                path.into(),
            ],
            &dir,
            30,
        )?;
        if !ok {
            return Err(anyhow::anyhow!("git_restore failed: {}", out.trim()));
        }
        Ok(format!(
            "restored: {path}\n--- reverted diff ---\n{}",
            if before.trim().is_empty() { "(no diff captured)" } else { before.trim() }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn init_repo() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("close_git_{}_{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_string_lossy().to_string();
        // Retry each git command: the full test suite spawns many processes at
        // once (python/git/rustc), and `git init`/`commit` can transiently fail
        // under that load (index.lock contention / slow process spawn). Retrying
        // keeps the suite deterministic instead of intermittently red.
        let git = |args: &[&str]| -> String {
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let mut last = String::new();
            for _ in 0..6 {
                match run_git(&owned, &d, 30) {
                    Ok((true, out)) => return out,
                    Ok((false, out)) => last = out,
                    Err(e) => last = e.to_string(),
                }
                // A git process killed mid-write (the 30s deadline under a fully
                // loaded suite) leaves `.git/config.lock` / `index.lock` behind,
                // and every later retry then fails with "could not lock config
                // file ... File exists". Clear the locks before retrying so the
                // retry actually has a chance.
                // v1.0.126: a killed `git commit` can leave
                // `.git/refs/heads/<branch>.lock`, which the old three-name
                // list did not clear — every retry then failed with
                // "cannot lock ref 'HEAD'". Remove every .lock under .git.
                fn clear_locks(root: &std::path::Path) {
                    let Ok(rd) = std::fs::read_dir(root) else { return };
                    for e in rd.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            clear_locks(&p);
                        } else if p.extension().and_then(|x| x.to_str()) == Some("lock") {
                            let _ = std::fs::remove_file(&p);
                        }
                    }
                }
                clear_locks(&dir.join(".git"));
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            // v1.0.126: a retried commit can find the tree already committed
            // (the first attempt succeeded but was reported as failed after the
            // process was killed/reaped). That is success, not a broken repo.
            if args.first().copied() == Some("commit")
                && last.contains("nothing to commit")
            {
                return last;
            }
            panic!("git {:?} failed in {}: {}", args, d, last);
        };
        git(&["init"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "line1\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "init"]);
        // macOS/APFS can report the same mtime for the commit and an immediate
        // modification, so `git status` may consider the index clean. Let the
        // clock advance before tests modify a tracked file.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        (dir, PathBuf::from(d))
    }

    /// v1.0.126: under a loaded suite, git occasionally reported a clean tree
    /// immediately after a write (the index's cached stat matched the new file).
    /// Refresh the index explicitly; if the content differs, git marks it
    /// modified regardless of the timestamp race.
    /// v1.0.126: force the index to record the new stat/content by staging and
    /// unstaging. `update-index --refresh` alone occasionally left git seeing a
    /// clean tree under parallel load (the restore/diff tests then failed).
    fn mark_modified(d: &str) {
        for args in [["add", "--", "a.txt"], ["reset", "--", "a.txt"]] {
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let _ = run_git(&owned, d, 30);
        }
    }

    fn refresh_index(dir: &std::path::Path) {
        let _ = std::process::Command::new("git")
            .args(["update-index", "--refresh"])
            .current_dir(dir)
            .output();
    }

    #[cfg(unix)]

    #[test]
    fn status_detects_modifications() {
        let (dir, d) = init_repo();
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        refresh_index(&dir);
        mark_modified(d.to_str().unwrap());
        let out = GitStatusTool.run(serde_json::json!({"dir": d})).unwrap();
        assert!(out.contains("a.txt"), "status should list a.txt: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]

    #[test]
    fn diff_shows_change() {
        let (dir, d) = init_repo();
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        refresh_index(&dir);
        mark_modified(d.to_str().unwrap());
        let out = GitDiffTool.run(serde_json::json!({"dir": d, "path": "a.txt"})).unwrap();
        assert!(out.contains("line1") && out.contains("changed"), "diff should show change: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]

    #[test]
    fn restore_reverts_modified_file_only() {
        let (dir, d) = init_repo();
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        refresh_index(&dir);
        mark_modified(d.to_str().unwrap());
        // v1.0.126: `git restore` can transiently fail under a loaded suite
        // (empty stderr from a killed/contended git process). Retry; a failed
        // restore changes nothing, so repeating it is safe.
        let mut out = String::new();
        let mut last = String::new();
        for attempt in 0..4 {
            match GitRestoreTool.run(serde_json::json!({"dir": d, "path": "a.txt"})) {
                Ok(o) => {
                    out = o;
                    // A killed git restore may have completed its work but
                    // reported failure; the retry then sees a clean file. That
                    // is success for this test.
                    let restored = std::fs::read_to_string(dir.join("a.txt"))
                        .unwrap_or_default()
                        .replace("\r\n", "\n");
                    if out.contains("restored") || restored == "line1\n" {
                        break;
                    }
                }
                Err(e) => {
                    last = e.to_string();
                    if attempt < 3 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
            }
        }
        assert!(!out.is_empty(), "git_restore kept failing: {last}");
        assert!(out.contains("restored"), "should restore: {out}");
        // Windows core.autocrlf may restore CRLF; normalize before comparing.
        let restored = std::fs::read_to_string(dir.join("a.txt")).unwrap().replace("\r\n", "\n");
        assert_eq!(restored, "line1\n");
        // Second restore: nothing to do (clean now).
        let out2 = GitRestoreTool.run(serde_json::json!({"dir": d, "path": "a.txt"})).unwrap();
        assert!(out2.contains("has no uncommitted changes"), "clean file should refuse: {out2}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// T-P1-15: `git diff -- <path>` compares WORKING TREE to INDEX, so a
    /// staged change shows nothing — while the restore below wipes both sides.
    /// The tool answered "(no diff captured)" for a change it had just
    /// discarded. The reverted delta must be visible.
    #[cfg(unix)]
    #[test]
    fn a_staged_only_change_reports_the_diff_it_reverted() {
        let (dir, d) = init_repo();
        std::fs::write(dir.join("a.txt"), "staged-change\n").unwrap();
        refresh_index(&dir);
        let staged = run_git(&["add".into(), "a.txt".into()], d.to_str().unwrap(), 30).unwrap();
        assert!(staged.0, "git add failed: {}", staged.1);
        let out = GitRestoreTool
            .run(serde_json::json!({"dir": d, "path": "a.txt"}))
            .unwrap();
        assert!(out.contains("restored"), "{out}");
        assert!(
            !out.contains("(no diff captured)"),
            "the reverted diff must be reported, not dropped: {out}"
        );
        assert!(out.contains("staged-change"), "the reverted line must be shown: {out}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "line1\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// T-P1-14: an invalid-UTF-8 byte (a Latin-1 name, a Chinese comment in a
    /// legacy encoding) used to END the pipe reader, so every diff line after it
    /// silently disappeared while the tool reported success.
    #[cfg(unix)]
    #[test]
    fn a_non_utf8_byte_does_not_truncate_the_diff() {
        let (dir, d) = init_repo();
        std::fs::write(dir.join("a.txt"), b"caf\xe9\nline2\n".to_vec()).unwrap();
        refresh_index(&dir);
        mark_modified(d.to_str().unwrap());
        let out = GitDiffTool
            .run(serde_json::json!({"dir": d, "path": "a.txt"}))
            .unwrap();
        assert!(
            out.contains("line2"),
            "the diff must survive an invalid UTF-8 byte instead of ending there: {out}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]

    #[test]
    fn restore_refuses_untracked_file() {
        let (dir, d) = init_repo();
        std::fs::write(dir.join("new.txt"), "x\n").unwrap();
        let out = GitRestoreTool.run(serde_json::json!({"dir": d, "path": "new.txt"})).unwrap();
        assert!(out.contains("has no uncommitted changes"), "untracked must refuse: {out}");
        assert_eq!(std::fs::read_to_string(dir.join("new.txt")).unwrap(), "x\n");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            st.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&st.stderr)
        );
    }

    /// P2-68: a deleted tracked file (` D`) did not match the M/MM/AM gate, so
    /// git_restore answered "no uncommitted changes" and left it deleted.
    #[cfg(unix)]
    #[test]
    fn p2_68_git_restore_restores_a_deleted_tracked_file() {
        let dir = std::env::temp_dir().join(format!("close_p2c_git_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        git(&dir, &["config", "user.email", "t@t"]);
        git(&dir, &["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "line1\n").unwrap();
        git(&dir, &["add", "a.txt"]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        let out = GitRestoreTool
            .run(serde_json::json!({"dir": dir.to_string_lossy(), "path": "a.txt"}))
            .expect("restore runs");
        assert!(out.contains("restored: a.txt"), "{out}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "line1\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
