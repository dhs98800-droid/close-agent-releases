use super::*;

/// Tools whose file writes count as turn evidence.
///
/// The journal snapshot is the source of truth for WHICH paths changed, but only
/// for the tools that are supposed to write files: python_exec and friends can
/// touch anything, and a script that wrote a log is not a code change.
pub fn is_evidence_file_tool(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "multi_edit" | "smart_apply" | "apply_patch" | "delete_file"
    )
}

/// Whether one journal entry may be counted as this turn's file evidence.
///
/// A declaring tool's entry always counts: it named the path before writing it.
///
/// An exec tool (`run_shell`, `python_exec`, `cargo_exec`) is different, and the
/// blanket exclusion it used to get was wrong in the other direction: a turn
/// whose ONLY edit was `sed -i` really did change the code, yet the ledger
/// called it "no file change" and DOWNGRADED the completion (bench:
/// `shell-edit`). The narrow rule is what the journal can actually vouch for:
/// the change was OBSERVED against a complete baseline (so it happened inside
/// that call) and a pre-image is held (so it can be undone). An unattested hit
/// — a truncated walk, a file whose content predates the window — still counts
/// for nothing, which is what keeps "a script wrote a log somewhere" from
/// turning into a completion claim.
pub(super) fn counts_as_file_evidence(tool: &str, change: &crate::journal::FileChange) -> bool {
    if is_evidence_file_tool(tool) {
        return true;
    }
    let exec_tool = matches!(tool, "run_shell" | "python_exec" | "cargo_exec");
    exec_tool && change.origin == "observed" && change.backup_status == "backed_up"
}

/// v3.0 R14-A: the first line of a tool result, capped.
///
/// A tool result can be a 200 MB read or a whole build log; the evidence record
/// keeps the one line that says what went wrong.
pub(super) fn first_line_of(text: &str, cap: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    if line.chars().count() > cap {
        line.chars().take(cap).collect::<String>() + "…"
    } else {
        line
    }
}

/// v3.0 R14-D: do two path spellings name the same file?
///
/// The journal records the path it actually saw (usually absolute, resolved
/// against the workspace root) while the model's `read_file` argument may be
/// relative to the same cwd. Comparing the trailing components identifies the
/// same file without inventing a normalisation form or touching the disk.
pub fn same_file(a: &str, b: &str) -> bool {
    // v3.1.2 (P2-1): compare WHOLE normalised paths, not the shorter trailing
    // tail. The tail comparison said `src/a.py` and `a.py` were the same file,
    // so reading a different file with the same name satisfied "read back what
    // you wrote".
    fn norm(s: &str) -> (bool, Vec<String>) {
        let s = s.replace('\\', "/");
        let bytes = s.as_bytes();
        let absolute = s.starts_with('/')
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'/');
        let mut out: Vec<String> = Vec::new();
        for comp in s.split('/') {
            match comp {
                "" | "." => {}
                ".." => {
                    out.pop();
                }
                c => out.push(c.to_string()),
            }
        }
        (absolute, out)
    }
    let (a_abs, ac) = norm(a);
    let (b_abs, bc) = norm(b);
    if ac.is_empty() || bc.is_empty() {
        return false;
    }
    if a_abs == b_abs {
        return ac == bc;
    }
    // One absolute, one relative to the workspace root (the unknown prefix of
    // the absolute path). Accept a suffix only when the relative spelling names
    // a directory (`src/a.py` under `/w`), or when the filesystem itself
    // confirms both spellings reach the same existing file.
    let (abs, rel) = if a_abs { (ac, bc) } else { (bc, ac) };
    if rel.len() >= abs.len() {
        return false;
    }
    let n = rel.len();
    if abs[abs.len() - n..] != rel[..] {
        return false;
    }
    if n >= 2 {
        return true;
    }
    match (
        std::fs::canonicalize(&a.replace('\\', "/")),
        std::fs::canonicalize(&b.replace('\\', "/")),
    ) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Tools whose run counts as a command (verification) in the turn's evidence.
pub fn is_evidence_command_tool(name: &str) -> bool {
    matches!(
        name,
        "run_shell" | "exec" | "python_exec" | "cargo_exec" | "smart_test"
    )
}

/// The exit_code=N line the exec tools print, if this result has one.
pub fn parse_exit_code(result: &str) -> Option<i32> {
    let marker = "exit_code=";
    let start = result.find(marker)? + marker.len();
    let digits: String = result[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    if digits.is_empty() || digits == "-" {
        return None;
    }
    digits.parse::<i32>().ok()
}

/// The command line a tool call ran, for the evidence record.
pub fn command_text(tool: &str, args: &Value) -> Option<String> {
    let raw = match tool {
        "cargo_exec" => args.get("command").and_then(|v| v.as_str()).map(|c| {
            if c.trim_start().starts_with("cargo") {
                c.to_string()
            } else {
                format!("cargo {}", c.trim())
            }
        }),
        "python_exec" => args
            .get("code")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        "smart_test" => args
            .get("command")
            .or_else(|| args.get("cmd"))
            .or_else(|| args.get("target"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        _ => args
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    }?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(200).collect())
}

/// One command run, from a real tool call.
///
/// skipped is for a call that never ran (denied, blocked, cancelled): a skipped
/// command is never verification evidence, whatever the exit code says.
pub fn command_run_for(
    tool: &str,
    args: &Value,
    ok: bool,
    result: &str,
    skipped: bool,
) -> Option<CommandRun> {
    if !is_evidence_command_tool(tool) {
        return None;
    }
    let command = command_text(tool, args)?;
    if skipped {
        return Some(CommandRun {
            command,
            exit_code: -1,
            skipped: true,
        });
    }
    // Prefer the child's real exit status; fall back to the tool's own ok/err
    // signal when the tool does not print one (-1 = unknown).
    let exit_code = parse_exit_code(result).unwrap_or(if ok { 0 } else { -1 });
    Some(CommandRun {
        command,
        exit_code,
        skipped: false,
    })
}

impl TurnEvidence {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the journal diff of a mutating call.
    ///
    /// Line counts are not in the journal snapshot, so added/removed stay 0; the
    /// PATH is the real one the tool touched. turn_outcome::classify collapses a
    /// file edited twice through Evidence::merge_duplicate_files.
    pub fn record_journal(&mut self, tool: &str, changes: &[crate::journal::FileChange]) {
        for change in changes {
            if !counts_as_file_evidence(tool, change) {
                continue;
            }
            self.evidence.files.push(crate::turn_outcome::FileChange {
                path: change.path.to_string_lossy().to_string(),
                added: 0,
                removed: 0,
            });
        }
    }

    pub fn record_command(&mut self, run: Option<CommandRun>) {
        if let Some(run) = run {
            self.evidence.commands.push(run);
        }
    }

    /// v3.0 R14-A (D-01): a tool call that FAILED is evidence too.
    ///
    /// Before this, a refused write left no trace the outcome model could see:
    /// the journal diff was empty (nothing was written) and the call is not an
    /// exec call (so no command was recorded). The turn then looked identical
    /// to a pure answer and was reported `Done` over a green card that said
    /// `status=error` in the same breath.
    pub fn record_tool_failure(&mut self, tool: &str, result: &str) {
        let cause = first_line_of(result, 240);
        let stage = crate::turn_outcome::failure_stage(&cause).to_string();
        self.evidence
            .failures
            .push(crate::turn_outcome::ToolFailure {
                tool: tool.to_string(),
                stage,
                cause,
            });
    }

    /// v3.0 R14-D (D-10): note that a file this turn WROTE was read back.
    ///
    /// Only a read that happens after the write counts, and only for a path
    /// that is already in this turn's file evidence — an ordinary read of an
    /// untouched file is not verification of anything.
    pub fn record_read_back(&mut self, path: &str) {
        if path.trim().is_empty() {
            return;
        }
        if !self.evidence.files.iter().any(|f| same_file(&f.path, path)) {
            return;
        }
        if !self
            .evidence
            .verified_reads
            .iter()
            .any(|p| same_file(p, path))
        {
            self.evidence.verified_reads.push(path.to_string());
        }
    }

    pub fn has_unrecovered_failure(&self) -> bool {
        self.evidence.has_unrecovered_failure()
    }

    pub fn note(&mut self, note: impl Into<String>) {
        self.evidence.notes.push(note.into());
    }

    pub fn has_verification(&self) -> bool {
        self.evidence.has_verification()
    }

    pub fn file_count(&self) -> usize {
        self.evidence.files.len()
    }

    pub fn as_evidence(&self) -> &Evidence {
        &self.evidence
    }

    pub fn finish(self) -> Evidence {
        self.evidence
    }
}
