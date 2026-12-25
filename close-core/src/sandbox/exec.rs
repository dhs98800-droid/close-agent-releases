use super::*;

impl ExecutionReport {
    pub fn line(&self) -> String {
        match (&self.runner, &self.enforcement) {
            (Some(r), Some(e)) => format!(
                "[sandbox] runner={r} enforcement={e} mode={} workspace={}",
                self.mode, self.workspace
            ),
            _ => format!(
                "[sandbox] runner=none enforcement=off mode={} workspace={}",
                self.mode, self.workspace
            ),
        }
    }
}

/// The last execution report produced on this thread (one tool call at a time
/// per thread), for verifiers and tool output.
pub fn last_execution_report() -> Option<ExecutionReport> {
    LAST_REPORT.with(|slot| slot.borrow().clone())
}

/// The runner failure / denial classification of the last confined command on
/// this thread, given its exit code and stderr. None when no confined command
/// was built.
pub fn attribute_last(
    exit_code: Option<i32>,
    stderr: &str,
) -> Option<crate::sandbox_provider::RunAttribution> {
    let info = LAST_CONFINED.with(|slot| slot.borrow().clone())?;
    if let Some(code) = exit_code {
        if code == 0 {
            return Some(crate::sandbox_provider::RunAttribution::Success);
        }
    }
    if let Some(matched) = crate::sandbox_provider::classify_runner_failure(
        exit_code,
        stderr,
        &info.runner_failure_rules,
    ) {
        return Some(crate::sandbox_provider::RunAttribution::RunnerFailure {
            detail: matched.detail,
        });
    }
    if let Some(code) = exit_code {
        let lowered = stderr.to_lowercase();
        if let Some(sig) = info
            .denial_signatures
            .iter()
            .find(|s| !s.trim().is_empty() && lowered.contains(&s.to_lowercase()))
        {
            return Some(crate::sandbox_provider::RunAttribution::Denied {
                signature: sig.clone(),
                detail: format!("stderr matched the {} denial signature", sig),
            });
        }
        return Some(crate::sandbox_provider::RunAttribution::CommandFailed { exit_code: code });
    }
    Some(crate::sandbox_provider::RunAttribution::CommandFailed { exit_code: -1 })
}

/// Confine an argv for one policy without building a Command (used by the SSH
/// helper, tests, and callers that only need the wrapped argv + facts).
#[cfg(any(unix, windows))]
pub fn confine_argv(
    policy: &Policy,
    argv: &[String],
) -> Result<crate::sandbox_provider::ConfinedArgv, crate::sandbox_provider::SandboxError> {
    crate::sandbox_provider::confine_argv(argv, policy)
}

#[cfg(any(unix, windows))]
pub(super) fn store_confined(
    confined: &crate::sandbox_provider::ConfinedArgv,
    policy: &Policy,
) -> ExecutionReport {
    let report = ExecutionReport {
        runner: Some(confined.runner.as_str().to_string()),
        enforcement: Some(confined.enforcement.as_str().to_string()),
        mode: canonical_mode_name(policy.mode()).to_string(),
        workspace: policy.workspace().display().to_string(),
        confined: true,
    };
    LAST_REPORT.with(|slot| *slot.borrow_mut() = Some(report.clone()));
    LAST_CONFINED.with(|slot| {
        *slot.borrow_mut() = Some(ConfinedInfo {
            denial_signatures: confined.denial_signatures.clone(),
            runner_failure_rules: confined.runner_failure_rules.clone(),
        })
    });
    report
}

/// THE choke point: every child process the tools start is built here.
///
/// Returns a Command that is still open for current_dir/env/stdin — those cannot
/// be copied onto a different Command, which is why the policy is applied at
/// construction time instead of after the fact.
///
/// v3.2: after the in-process screen/env/allowlist checks, the argv is wrapped
/// by the host's kernel backend (macOS Seatbelt, Linux bwrap→Landlock, Windows
/// ACL restricted token). When no backend is usable the call FAILS CLOSED —
/// the command never runs unconfined.
pub fn command(policy: &Policy, program: &str, args: &[String]) -> anyhow::Result<Command> {
    command_with_report(policy, program, args).map(|(cmd, _)| cmd)
}

/// [command] plus the execution-level report (runner, enforcement full/partial)
/// for the constructed child.
pub fn command_with_report(
    policy: &Policy,
    program: &str,
    args: &[String],
) -> anyhow::Result<(Command, ExecutionReport)> {
    if policy.mode() == SandboxMode::Danger {
        let report = ExecutionReport {
            runner: None,
            enforcement: None,
            mode: canonical_mode_name(policy.mode()).to_string(),
            workspace: policy.workspace().display().to_string(),
            confined: false,
        };
        LAST_REPORT.with(|slot| *slot.borrow_mut() = Some(report.clone()));
        LAST_CONFINED.with(|slot| *slot.borrow_mut() = None);
        return Ok((plain(program, args), report));
    }
    let base = program_basename(program).to_ascii_lowercase();
    if policy.mode() == SandboxMode::ReadOnly {
        anyhow::bail!(
            "sandbox: read-only mode does not start child processes ('{base}'). Switch \
             [tools] sandbox to \"workspace\" if the command must run."
        );
    }
    if FORBIDDEN_PROGRAMS.contains(&base.as_str()) {
        anyhow::bail!(
            "sandbox: '{base}' is not allowed (privilege or system control). Set \
             [tools] sandbox = \"danger\" to opt out explicitly."
        );
    }
    if NETWORK_PROGRAMS.contains(&base.as_str()) {
        anyhow::bail!(
            "sandbox: '{base}' is a network program and is refused. Use the search/fetch tools."
        );
    }
    if !ALLOWED_PROGRAMS.contains(&base.as_str()) {
        anyhow::bail!(
            "sandbox: '{base}' is not in the program allowlist. Set [tools] sandbox = \"danger\" \
             to run anything else."
        );
    }
    if is_shell(&base) {
        if let Some(script) = shell_script_arg(&base, args) {
            screen_shell_script(script, policy).map_err(|r| anyhow::anyhow!("{r}"))?;
        }
    }
    let _pre_image = pre_spawn_snapshot(policy);
    confine_process(policy, program, args)
}

#[cfg(any(unix, windows))]
pub(super) fn confine_process(
    policy: &Policy,
    program: &str,
    args: &[String],
) -> anyhow::Result<(Command, ExecutionReport)> {
    let mut full_argv = Vec::with_capacity(args.len() + 1);
    full_argv.push(program.to_string());
    full_argv.extend(args.iter().cloned());
    let confined = crate::sandbox_provider::confine_argv(&full_argv, policy)
        .map_err(|e| anyhow::anyhow!("sandbox: {e}"))?;
    let report = store_confined(&confined, policy);
    let mut c = Command::new(&confined.argv[0]);
    c.args(&confined.argv[1..]);
    #[cfg(target_os = "linux")]
    if let Some(plan) = &confined.landlock {
        use std::os::unix::process::CommandExt;
        let prepared = crate::sandbox_landlock::PreparedLandlock::compile(plan)
            .map_err(|e| anyhow::anyhow!("sandbox: {e}"))?;
        // SAFETY: apply_or_die only makes async-signal-safe libc calls; on any
        // failure it prints the versioned fatal line and exits 125 before the
        // wrapped command can run (fail closed).
        unsafe {
            c.pre_exec(move || {
                prepared.apply_or_die();
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = &confined.landlock;
    }
    scrub_env(&mut c);
    c.current_dir(policy.workspace());
    Ok((c, report))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn confine_process(
    policy: &Policy,
    program: &str,
    args: &[String],
) -> anyhow::Result<(Command, ExecutionReport)> {
    let _ = (program, args);
    Err(anyhow::anyhow!(
        "sandbox: no kernel sandbox backend is usable on this target; refusing to run the command unconfined ({})",
        policy.mode().as_str()
    ))
}

/// Every regular file under root, skipping VCS/build trees and symlinks.
pub(super) fn collect_workspace_files(root: &Path, cap: usize) -> (Vec<PathBuf>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() {
                if out.len() >= cap {
                    truncated = true;
                    break;
                }
                out.push(path);
            }
        }
        if truncated {
            break;
        }
    }
    (out, truncated)
}

impl SpawnGuard {
    /// A line the tool can show when the snapshot could not cover everything.
    pub fn note(&self) -> Option<String> {
        if self.skipped || self.files_seen == 0 {
            return None;
        }
        if self.truncated {
            return Some(format!(
                "[journal] pre-spawn snapshot stopped at the file cap after {} files ({} copied); \
                 the remaining files were NOT traversed and are NOT restorable from the journal.",
                self.files_seen, self.protected
            ));
        }
        if !self.unprotected.is_empty() {
            return Some(format!(
                "[journal] pre-spawn snapshot covered {} files ({} copied); {} could not be \
                 backed up and would NOT be restorable from the journal.",
                self.files_seen,
                self.protected,
                self.unprotected.len()
            ));
        }
        None
    }
}

pub(super) fn spawn_cache() -> &'static RwLock<Option<(String, SpawnGuard)>> {
    SPAWN_CACHE.get_or_init(|| RwLock::new(None))
}

/// Pre-image the workspace into the task journal, once per task.
///
/// Called before the first child process of a task starts. Doing it once is
/// correct and cheap: the journal keeps the FIRST pre-image of a path for the
/// whole task (see journal::backup_name_for), so re-walking the tree every time
/// would cost work and buy nothing.
pub fn pre_spawn_snapshot(policy: &Policy) -> SpawnGuard {
    if policy.mode() == SandboxMode::Danger {
        return SpawnGuard {
            skipped: true,
            ..Default::default()
        };
    }
    let task = crate::journal::current_task();
    if task.is_empty() {
        return SpawnGuard {
            skipped: true,
            ..Default::default()
        };
    }
    {
        let cache = spawn_cache().read().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_task, guard)) = cache.as_ref() {
            if *cached_task == task {
                return guard.clone();
            }
        }
    }
    let cap = crate::journal::max_snapshot_files();
    let (files, truncated) = collect_workspace_files(policy.workspace(), cap);
    let report =
        crate::journal::backup_paths_report_detailed(&files, &crate::journal::journal_dir(&task));
    let guard = SpawnGuard {
        files_seen: files.len(),
        protected: report.backups.len(),
        unprotected: report.unprotected.into_iter().map(|(p, _)| p).collect(),
        truncated,
        skipped: false,
    };
    crate::journal::append_audit(&format!(
        "pre-spawn snapshot task={task} files={} copied={} unprotected={} truncated={}",
        guard.files_seen,
        guard.protected,
        guard.unprotected.len(),
        guard.truncated
    ));
    *spawn_cache().write().unwrap_or_else(|e| e.into_inner()) = Some((task, guard.clone()));
    guard
}

/// A one-line explanation for output that looks like a policy refusal.
///
/// v3.2: names the real capability (kernel + runner/enforcement when a backend
/// is active), and appends the reference denial marker + same-turn escalation hint
/// so the model knows the exact sanctioned retry path.
pub fn hint(output: &str) -> Option<String> {
    let lowered = output.to_lowercase();
    let blocked = output.contains("not in the program allowlist")
        || output.contains("cannot screen")
        || output.contains("does not start child processes")
        || output.contains("is not allowed (privilege")
        || output.contains("is a network program")
        || output.contains("redirection to")
        || output.contains("outside the workspace")
        || output.contains("off-limits")
        || output.contains("sandbox: write")
        || output.contains("[sandbox")
        || lowered.contains("operation not permitted")
        || lowered.contains("permission denied")
        || lowered.contains("read-only file system")
        || lowered.contains("access is denied");
    blocked.then(|| {
        let backend = match provider_description() {
            Some(d) => format!(", backend {} ({})", d.runner.as_str(), d.enforcement.as_str()),
            None => String::new(),
        };
        let mode_now = mode();
        format!(
            "[sandbox] capability {} in '{}' mode{backend}: writes are limited to the workspace + temp, \
             only allowlisted programs start, shell strings are screened, child processes are \
             kernel-confined, and the workspace is pre-imaged for undo. {}\n{}\nDo not retry the \
             same command unchanged; use a dedicated tool, or ask the user before switching \
             [tools] sandbox to \"danger\".",
            capability().as_str(),
            mode_now.as_str(),
            crate::sandbox_escalation::sandbox_denial_marker(mode_now),
            crate::sandbox_escalation::escalation_hint_marker("command")
        )
    })
}

/// Resolve a tool-supplied path against the SESSION workspace.
pub fn tool_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Policy::current().workspace().join(p)
    }
}

/// Refuse a tool-supplied working directory outside the session policy.
///
/// The tools used to resolve `dir` and hand it straight to current_dir, which
/// let one argument move every child process out of the workspace while the
/// command string itself looked innocent.
pub fn ensure_tool_dir(dir: impl AsRef<Path>) -> anyhow::Result<()> {
    let policy = Policy::current();
    if policy.mode() == SandboxMode::Danger {
        return Ok(());
    }
    let resolved = resolve(dir.as_ref());
    if outside_policy(&policy, &resolved) {
        anyhow::bail!(
            "sandbox: '{}' is outside the workspace; a tool may not run there. \
             Use the workspace, or set [tools] sandbox = \"danger\" explicitly.",
            resolved.display()
        );
    }
    Ok(())
}

/// Convenience: guard a write, mapped to an anyhow::Error the tools can return.
pub fn guard_write(path: &Path) -> anyhow::Result<()> {
    Policy::current()
        .check_write(path)
        .map_err(|d| anyhow::anyhow!("{d}"))
}
