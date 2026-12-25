//! v1.0.117 (M5) — a BOUNDED repair loop for failing tests.
//!
//! Why bounded: a model that keeps producing a subtly wrong fix will happily do
//! so forever, and every round costs a full test run. This loop stops on any of
//! three conditions, in this order:
//!   1. the tests pass;
//!   2. the same failure signature appears twice (it is not converging);
//!   3. `max_rounds` rounds have run (hard cap).
//!
//! The loop never decides "fixed" on its own: only the test command does.
//!
//! Model contract: reply with COMPLETE files, one fenced block each:
//!
//! ```rust path=src/lib.rs
//! <the whole file>
//! ```
//!
//! Fragments and diffs are rejected (a diff needs a base that may have moved).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct RepairConfig {
    pub dir: PathBuf,
    /// The command that decides pass/fail, e.g. `cargo test -q`.
    pub test_cmd: String,
    /// The user's request, for context in the prompt.
    pub task: String,
    pub max_rounds: usize,
    pub timeout: Duration,
}

impl RepairConfig {
    pub fn new(dir: impl Into<PathBuf>, test_cmd: impl Into<String>, task: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            test_cmd: test_cmd.into(),
            task: task.into(),
            max_rounds: 3,
            timeout: Duration::from_secs(600),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundLog {
    pub round: usize,
    /// One line: the first thing that failed.
    pub signature: String,
    pub files: Vec<PathBuf>,
    /// `Some` when a proposed file did not parse and was rolled back.
    pub syntax_error: Option<String>,
    /// Non-fatal notes from this round (journal warnings, etc.).
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairOutcome {
    /// The tests passed (possibly without any round, if they already did).
    Fixed { rounds: usize },
    /// Stopped on purpose. `reason` is what the report to the user must say.
    GaveUp { rounds: usize, reason: String, log: Vec<RoundLog> },
}

impl RepairOutcome {
    pub fn is_fixed(&self) -> bool {
        matches!(self, Self::Fixed { .. })
    }

    /// One-line summary for a CLI or a tool result.
    pub fn summary(&self) -> String {
        match self {
            Self::Fixed { rounds } if *rounds == 0 => "tests already passed (no repair needed)".into(),
            Self::Fixed { rounds } => format!("fixed after {rounds} round(s)"),
            Self::GaveUp { rounds, reason, .. } => {
                format!("gave up after {rounds} round(s): {reason}")
            }
        }
    }
}

struct TestRun {
    passed: bool,
    output: String,
}

/// Run the test command inside the sandbox, with a wall-clock cap.
fn run_tests(cfg: &RepairConfig) -> anyhow::Result<TestRun> {
    let mut policy = crate::sandbox::Policy::new(crate::sandbox::mode(), &cfg.dir);
    // The host's redirected cargo target dir is trusted configuration: a
    // confined `cargo test` child must be able to write it. (Generic
    // workspace-write policies do NOT widen for it; only the repair loop,
    // which is about to invoke cargo, opts in.)
    let extra = crate::sandbox::implicit_extra_writable_roots();
    if !extra.is_empty() {
        policy = policy.with_additional_writable_roots(extra);
    }
    let mut cmd = crate::sandbox::command(
        &policy,
        "sh",
        &["-c".to_string(), cfg.test_cmd.clone()],
    )?;
    cmd.current_dir(&cfg.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::util::hide_console(&mut cmd);
    let mut child = cmd.spawn()?;
    // P1-38: drain both pipes on detached readers while polling. The old loop
    // never read stdout/stderr, so any test suite whose output exceeded the OS
    // pipe buffer blocked forever and was timed out and reported as FAILED.
    let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
    let stdout_c = child
        .stdout
        .take()
        .map(|s| crate::tools::child_proc::OutputCollector::spawn(s, 16 * 1024 * 1024, noop.clone()));
    let stderr_c = child
        .stderr
        .take()
        .map(|s| crate::tools::child_proc::OutputCollector::spawn(s, 4 * 1024 * 1024, noop.clone()));
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if started.elapsed() > cfg.timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let grace = Duration::from_millis(500);
    let mut text = stdout_c
        .as_ref()
        .map(|c| c.take_with_truncation_note(grace))
        .unwrap_or_default();
    text.push_str(
        &stderr_c
            .as_ref()
            .map(|c| c.take_with_truncation_note(grace))
            .unwrap_or_default(),
    );
    Ok(TestRun {
        passed: matches!(status, Some(s) if s.success()),
        output: text,
    })
}

/// The part of the output that explains the failure, capped.
fn failure_excerpt(output: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = output.lines().collect();
    // Prefer the first "failures:" section; fall back to the tail.
    if let Some(start) = lines.iter().position(|l| l.trim_start().starts_with("failures:")) {
        let end = (start + max_lines).min(lines.len());
        return lines[start..end].join("\n");
    }
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// A stable fingerprint of a failure: the test name plus the asserting lines,
/// with line numbers removed (they move as the file is edited).
fn signature(output: &str) -> String {
    let mut out = String::new();
    for line in output.lines() {
        let t = line.trim();
        if t.starts_with("---- ") || t.contains("panicked at") || t.starts_with("assertion")
            || t.starts_with("left:") || t.starts_with("right:") || t.contains("error[E")
        {
            // v1.0.117 (post-review P2): only the PANIC LOCATION loses its
            // digits (line/column move on every edit). The assertion VALUES are
            // kept, so a fix that merely changes 6 into 7 is a different
            // failure — collapsing them made the loop give up too eagerly.
            let cleaned: String = if t.contains("panicked at") {
                t.chars()
                    .filter(|c| c.is_alphabetic() || c.is_whitespace())
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                t.to_string()
            };
            out.push_str(&cleaned);
            out.push('|');
            if out.len() > 400 {
                break;
            }
        }
    }
    if out.is_empty() {
        output.chars().take(200).collect()
    } else {
        out
    }
}

/// Files the output points at (`src/lib.rs:12`), resolved and de-duplicated.
fn files_in_output(dir: &Path, output: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for token in output.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',') {
        // "src/lib.rs:3:5:" → strip trailing punctuation FIRST (rustc ends the
        // location with a colon), then every numeric segment: rustc prints line
        // AND column, so a single rsplit would leave "src/lib.rs:3".
        let token = token.trim_end_matches(|c: char| c == ':' || c == ',' || c == ';');
        let mut path = token;
        while let Some((left, right)) = path.rsplit_once(':') {
            if right.parse::<usize>().is_ok() {
                path = left;
            } else {
                break;
            }
        }
        let path = path.trim_start_matches("./");
        if !(path.ends_with(".rs") || path.ends_with(".py") || path.ends_with(".ts") || path.ends_with(".js")) {
            continue;
        }
        let abs = if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            dir.join(path)
        };
        let abs = abs.canonicalize().unwrap_or(abs);
        if !abs.starts_with(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())) {
            continue; // never read outside the project
        }
        if !out.contains(&abs) && out.len() < 3 {
            out.push(abs);
        }
    }
    out
}

fn build_prompt(cfg: &RepairConfig, output: &str, files: &[PathBuf]) -> String {
    let mut p = String::new();
    p.push_str("You are repairing a failing test suite. Reply with ONLY fenced code blocks, one per file, in this exact form:\n\n");
    p.push_str("```rust path=src/lib.rs\n<the COMPLETE corrected file>\n```\n\n");
    p.push_str("Rules:\n- Return the COMPLETE file, never a fragment or a diff.\n- Change only what the failure requires.\n- Do not add tests unless the task asks for it.\n\n");
    p.push_str(&format!("TASK: {}\nTEST COMMAND: {}\n\nTEST OUTPUT (excerpt):\n", cfg.task, cfg.test_cmd));
    p.push_str(&failure_excerpt(output, 80));
    p.push_str("\n\n");
    for f in files {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        let rel = f.strip_prefix(&cfg.dir).unwrap_or(f);
        p.push_str(&format!("### {}\n```\n{}\n```\n\n", rel.display(), text));
    }
    p
}

/// Parse ```` ```lang path=<path> ```` blocks into (path, content) pairs.
pub fn parse_edits(response: &str) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut current: Option<(PathBuf, Vec<&str>)> = None;
    for line in response.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            match current.take() {
                Some((path, body)) => {
                    let mut body = body;
                    while body.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
                        body.pop();
                    }
                    out.push((path, body.join("\n")));
                }
                None => {
                    if let Some(idx) = rest.find("path=") {
                        let p = rest[idx + 5..]
                            .trim()
                            .trim_matches('"')
                            .trim_end_matches('`')
                            .to_string();
                        if !p.is_empty() {
                            current = Some((PathBuf::from(p), Vec::new()));
                        }
                    }
                }
            }
            continue;
        }
        if let Some((_, body)) = current.as_mut() {
            body.push(line);
        }
    }
    out
}

/// Lexical `..` resolution, used to reject an escaping path BEFORE any
/// directory is created (creating it first would already be a side effect
/// outside the project).
fn normalize_lexically(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve a proposed path inside `root`, or `None` when it escapes.
///
/// Two layers, because each alone is escapable: the lexical check refuses
/// `../../etc/hosts` before anything is created; the canonicalised re-check
/// catches a symlinked directory that still LOOKS inside the project.
fn resolve_inside(root: &Path, rel: &Path) -> Option<PathBuf> {
    let joined = if rel.is_absolute() { rel.to_path_buf() } else { root.join(rel) };
    let norm = normalize_lexically(&joined);
    if !norm.starts_with(root) {
        return None;
    }

    // 1. LEAF first (post-review P0-1 residual). A dangling symlink as the last
    //    component used to slip through: the parent canonicalised inside the
    //    project, so the write went through the link and CREATED a file outside
    //    it. An existing symlink leaf is refused outright, resolved or not.
    if let Ok(meta) = std::fs::symlink_metadata(&norm) {
        if meta.file_type().is_symlink() {
            return None;
        }
        if let Ok(real) = norm.canonicalize() {
            return real.starts_with(root).then_some(real);
        }
    }

    let parent = norm.parent()?;
    // 2. Directories are created ONLY after the deepest existing ancestor has
    //    been proven inside the project: `lnk/x.rs` (lnk -> outside) used to
    //    create `outside/x.rs`'s parent before the refusal.
    if !parent.exists() {
        let mut probe = parent;
        while !probe.exists() {
            probe = probe.parent()?;
        }
        let real = probe.canonicalize().ok()?;
        if !real.starts_with(root) {
            return None;
        }
        std::fs::create_dir_all(parent).ok()?;
    }
    let real_parent = parent.canonicalize().ok()?;
    if !real_parent.starts_with(root) {
        return None;
    }
    Some(real_parent.join(norm.file_name()?))
}

/// Apply one response. Returns the files written; rolls EVERYTHING back when a
/// proposed file does not parse.
///
/// v1.0.117 (post-review P0): the model's fenced `path=` is UNTRUSTED. It used
/// to be written as given — an absolute `/Users/x/.zshrc` or `../../etc/hosts`
/// went straight to disk with no journal record, while the test command in the
/// same loop ran inside the sandbox. The path is now confined to `cfg.dir`, the
/// sandbox policy is asked first, and a pre-image is recorded before the write.
fn apply_edits(
    cfg: &RepairConfig,
    edits: &[(PathBuf, String)],
) -> (Vec<PathBuf>, Option<String>, Option<String>) {
    let root = cfg.dir.canonicalize().unwrap_or_else(|_| cfg.dir.clone());
    let policy = crate::sandbox::Policy::new(crate::sandbox::mode(), &root);
    let mut written: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for (rel, content) in edits {
        let Some(path) = resolve_inside(&root, rel) else {
            return (
                Vec::new(),
                Some(format!(
                    "refused: {:?} escapes the project directory {}",
                    rel.display().to_string(),
                    root.display()
                )),
                None,
            );
        };
        if let Err(denied) = policy.check_write(&path) {
            return (Vec::new(), Some(denied.to_string()), None);
        }
        // Undo record BEFORE the bytes land (invariant I2).
        let pre = crate::journal::pre_image(&[path.clone()]);
        if let Some(w) = pre.warning() {
            warnings.push(w);
        }
        // v3.0.6 (P2): a read error must not become "the file was EMPTY". The
        // rollback below writes `previous` back, so treating "cannot read" as
        // "empty" would truncate a file the repair had not even touched yet.
        // A missing file is empty (that is a new file); anything else is refused.
        let previous = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return (
                    Vec::new(),
                    Some(format!("cannot read {} before writing it: {e}", path.display())),
                    None,
                );
            }
        };
        if let Err(e) = std::fs::write(&path, content) {
            return (Vec::new(), Some(format!("cannot write {}: {e}", path.display())), None);
        }
        written.push((path.clone(), previous));
        if let Err(issue) = crate::verify::check_text(&path, content) {
            // v3.0.6 (P2): a failed restore used to disappear (let _), so the
            // user was told "refused" while a half-written file stayed on disk.
            // Every failure is collected and reported together with the refusal.
            let mut failed_restores: Vec<String> = Vec::new();
            for (p, prev) in &written {
                if let Err(e) = std::fs::write(p, prev) {
                    failed_restores.push(format!("{}: {e}", p.display()));
                }
            }
            let detail = if failed_restores.is_empty() {
                String::new()
            } else {
                format!(
                    " (ROLLBACK FAILED for {} file(s) -- the file may be half written: {})",
                    failed_restores.len(),
                    failed_restores.join("; ")
                )
            };
            return (Vec::new(), Some(format!("{issue}{detail}")), None);
        }
    }
    let note = (!warnings.is_empty()).then(|| warnings.join("; "));
    (written.into_iter().map(|(p, _)| p).collect(), None, note)
}

/// Run the loop. `ask` is the model: it receives the prompt and returns text.
pub fn run<F>(cfg: &RepairConfig, mut ask: F) -> anyhow::Result<RepairOutcome>
where
    F: FnMut(&str) -> anyhow::Result<String>,
{
    let max = cfg.max_rounds.max(1);
    let mut log: Vec<RoundLog> = Vec::new();
    let mut last_signature = String::new();

    for round in 1..=max {
        let run = run_tests(cfg)?;
        if run.passed {
            return Ok(RepairOutcome::Fixed { rounds: round - 1 });
        }
        let sig = signature(&run.output);
        if round > 1 && sig == last_signature {
            return Ok(RepairOutcome::GaveUp {
                rounds: round - 1,
                reason: "the same failure repeated — this is not converging".into(),
                log,
            });
        }
        last_signature = sig.clone();

        let files = files_in_output(&cfg.dir, &run.output);
        if files.is_empty() {
            // No file to look at means no honest fix; say so instead of
            // guessing and burning the remaining rounds.
            log.push(RoundLog { round, signature: sig, files, syntax_error: None, notes: None });
            return Ok(RepairOutcome::GaveUp {
                rounds: round,
                reason: "the failure does not point at any source file".into(),
                log,
            });
        }
        let prompt = build_prompt(cfg, &run.output, &files);
        let response = ask(&prompt)?;
        let edits = parse_edits(&response);
        if edits.is_empty() {
            log.push(RoundLog {
                round,
                signature: sig,
                files,
                syntax_error: Some("the model returned no file block".into()),
                notes: None,
            });
            continue;
        }
        let (written, syntax_error, notes) = apply_edits(cfg, &edits);
        log.push(RoundLog { round, signature: sig, files: written, syntax_error, notes });
    }

    // P1-37: the edits written by the LAST allowed round had never been tested,
    // so a fix that landed on the final round was reported as GaveUp. Verify
    // once more before giving up.
    let final_run = run_tests(cfg)?;
    if final_run.passed {
        return Ok(RepairOutcome::Fixed { rounds: max });
    }

    Ok(RepairOutcome::GaveUp {
        rounds: max,
        reason: format!("{max} rounds without a passing test"),
        log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_files_and_ignores_prose() {
        let response = "Here you go:\n\n```rust path=src/a.rs\nfn a() {}\n```\n\nthen\n\n```path=\"src/b.py\"\nx = 1\n```\n";
        let edits = parse_edits(response);
        assert_eq!(edits.len(), 2, "{edits:?}");
        assert_eq!(edits[0].0, PathBuf::from("src/a.rs"));
        assert_eq!(edits[0].1, "fn a() {}");
        assert_eq!(edits[1].0, PathBuf::from("src/b.py"));
    }

    #[test]
    fn signature_drops_line_numbers_and_keeps_the_reason() {
        let a = "---- t stdout ----\nthread 't' panicked at src/lib.rs:10:5\nassertion `left == right` failed\n  left: 1\n right: 2\n";
        let b = "---- t stdout ----\nthread 't' panicked at src/lib.rs:42:5\nassertion `left == right` failed\n  left: 1\n right: 2\n";
        assert_eq!(signature(a), signature(b));
    }

    /// post-review P0: the model's fenced `path=` used to be written verbatim.
    #[test]
    fn apply_edits_refuses_paths_outside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let cfg = RepairConfig::new(dir.path(), "true", "x");

        // Lexical escape.
        let (written, err, _) = apply_edits(&cfg, &[(PathBuf::from("../escape.rs"), "pub fn x() {}".into())]);
        assert!(written.is_empty(), "{written:?}");
        assert!(err.unwrap().contains("escapes"), "must name the reason");
        assert!(!dir.path().parent().unwrap().join("escape.rs").exists());

        // Absolute path outside.
        let abs = std::env::temp_dir().join("close_repair_abs_escape.rs");
        let (written, err, _) = apply_edits(&cfg, &[(abs.clone(), "pub fn x() {}".into())]);
        assert!(written.is_empty());
        assert!(err.unwrap().contains("escapes"));
        assert!(!abs.exists(), "nothing may be created outside the project");

        // …and a normal path still works.
        let (written, err, _) = apply_edits(&cfg, &[(PathBuf::from("src/lib.rs"), "pub fn ok() {}".into())]);
        assert_eq!(written.len(), 1, "{err:?}");
        assert!(dir.path().join("src/lib.rs").exists());
    }


    /// v3.0.6 (P2): "cannot read the file" used to become "the file was EMPTY",
    /// and the rollback would then truncate a file the repair never touched.
    /// An unreadable target is refused instead.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_target_is_refused_instead_of_treated_as_empty() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let target = dir.path().join("src/keep.rs");
        std::fs::write(&target, "pub fn keep() {}\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o000)).unwrap();
        let cfg = RepairConfig::new(dir.path(), "true", "x");
        let (written, err, _) =
            apply_edits(&cfg, &[(PathBuf::from("src/keep.rs"), "pub fn broken() {".into())]);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(written.is_empty(), "nothing may be written: {written:?}");
        let err = err.expect("an unreadable target must be refused");
        assert!(err.contains("cannot read"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "pub fn keep() {}\n",
            "the file must be untouched"
        );
    }
    /// post-review P0-1 residual: a DANGLING symlink leaf looked "inside" after
    /// the parent canonicalised, so the write went through it and created a file
    /// outside the project. The leaf is inspected before anything is created.
    #[cfg(unix)]
    #[test]
    fn apply_edits_refuses_a_dangling_symlink_leaf() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = std::env::temp_dir().join(format!(
            "close_repair_dangling_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&outside);
        symlink(&outside, dir.path().join("notes.txt")).unwrap();

        let cfg = RepairConfig::new(dir.path(), "true", "x");
        let (written, err, _) = apply_edits(
            &cfg,
            &[(PathBuf::from("notes.txt"), "pub fn hacked() {}".into())],
        );
        assert!(written.is_empty(), "{written:?}");
        assert!(err.unwrap().contains("escapes"));
        assert!(!outside.exists(), "the symlink target must not be created");
    }

    /// post-review: `lnk/x.rs` (lnk -> outside) used to create `outside/x.rs`'s
    /// PARENT before refusing the file itself.
    #[cfg(unix)]
    #[test]
    fn apply_edits_does_not_create_directories_through_a_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join("lnk")).unwrap();

        let cfg = RepairConfig::new(dir.path(), "true", "x");
        let (written, err, _) =
            apply_edits(&cfg, &[(PathBuf::from("lnk/newdir/x.rs"), "pub fn x() {}".into())]);
        assert!(written.is_empty());
        assert!(err.is_some());
        assert!(
            !outside.path().join("newdir").exists(),
            "no directory may be created outside the project"
        );
    }

    #[test]
    fn only_files_pointed_at_by_the_output_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "fn a() {}").unwrap();
        let out = "thread 't' panicked at src/lib.rs:3:5\n";
        let files = files_in_output(dir.path(), out);
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("src/lib.rs"));
    }
}


#[cfg(test)]
mod v311_p1_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn p1_38_run_tests_drains_large_output_instead_of_blocking_to_timeout() {
        let dir = tempfile::tempdir().unwrap();
        // ~300 KB of output, well above the OS pipe buffer (16-64 KB).
        std::fs::write(dir.path().join("big.txt"), "A".repeat(300_000)).unwrap();
        let mut cfg = RepairConfig::new(dir.path(), "cat big.txt", "drain");
        cfg.timeout = Duration::from_secs(5);
        let run = run_tests(&cfg).expect("run_tests");
        assert!(
            run.passed,
            "a passing test command that prints 300KB must not block and time out"
        );
        assert!(
            run.output.len() > 250_000,
            "output was not drained: only {} bytes collected",
            run.output.len()
        );
    }
}

