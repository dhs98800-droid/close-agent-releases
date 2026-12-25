//! v1.0.117 (M5) — a syntax gate for edits made by the agent.
//!
//! Why a parser and not `cargo check`: the gate must answer "is this file still
//! syntactically valid?" in milliseconds and WITHOUT name resolution. `syn`
//! gives exactly that — a patch that references a symbol added in another file
//! is valid here, while a dropped brace is not. Anything slower (a real
//! compile) would make every edit pay seconds and would fail for reasons that
//! have nothing to do with the edit.
//!
//! Languages: Rust always (compiled in). JS/TS via `node --check` and Python
//! via `ast.parse` when that interpreter exists; when it does not, the gate
//! stays SILENT (Ok) instead of pretending the file is fine or blocking the
//! edit for lack of a tool.

use std::path::{Path, PathBuf};

/// A refused edit, with the location a human (or the model) needs to fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxIssue {
    pub path: PathBuf,
    /// 1-based; 0 when the parser could not attribute a position.
    pub line: usize,
    /// 1-based; 0 when unknown.
    pub column: usize,
    pub message: String,
}

impl std::fmt::Display for SyntaxIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 {
            write!(
                f,
                "syntax error in {}:{}:{} — {}",
                self.path.display(),
                self.line,
                self.column,
                self.message
            )
        } else {
            write!(f, "syntax error in {} — {}", self.path.display(), self.message)
        }
    }
}

impl std::error::Error for SyntaxIssue {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    JavaScript,
    Python,
    Other,
}

pub fn language_of(path: &Path) -> Lang {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => Lang::Rust,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => Lang::JavaScript,
        "py" => Lang::Python,
        _ => Lang::Other,
    }
}

/// Check `text` as the content of `path`. `Ok(())` means "no syntax damage
/// detected" — including the case where no parser is available for the file.
pub fn check_text(path: &Path, text: &str) -> Result<(), SyntaxIssue> {
    match language_of(path) {
        Lang::Rust => check_rust(path, text),
        Lang::JavaScript => check_javascript(path, text),
        Lang::Python => check_python(path, text),
        Lang::Other => Ok(()),
    }
}

fn check_rust(path: &Path, text: &str) -> Result<(), SyntaxIssue> {
    match syn::parse_file(text) {
        Ok(_) => Ok(()),
        Err(e) => {
            let start = e.span().start();
            Err(SyntaxIssue {
                path: path.to_path_buf(),
                line: start.line,
                column: start.column + 1,
                message: e.to_string(),
            })
        }
    }
}

/// Can `node --check` read this extension at all?
///
/// v3.0.6 (P1): `node --check` parses PLAIN JavaScript. TypeScript and JSX are
/// not JavaScript to node's parser, so every VALID `.ts` / `.tsx` / `.jsx` edit
/// came back as "syntax error in <file>" and was refused -- the check was
/// rejecting code for being written in the language it was written in.
///
/// Those files are left to the project's own compiler (`tsc`, `esbuild`,
/// `vite`), which knows the real grammar. A check that cannot be right must not
/// be able to refuse.
fn node_can_check(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs")
}

fn check_javascript(path: &Path, text: &str) -> Result<(), SyntaxIssue> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("js");
    if !node_can_check(ext) {
        tracing::debug!(ext, "syntax check skipped: node cannot parse this dialect");
        return Ok(());
    }
    if !command_exists("node") {
        return Ok(());
    }
    let tmp = std::env::temp_dir().join(format!(
        "close_syntax_{}.{ext}",
        uuid::Uuid::new_v4()
    ));
    if std::fs::write(&tmp, text).is_err() {
        return Ok(());
    }
    let out = std::process::Command::new("node")
        .arg("--check")
        .arg(&tmp)
        .output();
    let _ = std::fs::remove_file(&tmp);
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).to_string();
            // `node --check` prints "<file>:<line>" then the message.
            let line = stderr
                .split_whitespace()
                .find_map(|w| w.rsplit_once(':').and_then(|(_, n)| n.trim().parse::<usize>().ok()))
                .unwrap_or(0);
            Err(SyntaxIssue {
                path: path.to_path_buf(),
                line,
                column: 0,
                message: first_meaningful(&stderr),
            })
        }
        Err(_) => Ok(()),
    }
}

/// Python's own parser, run out of process so a syntax error cannot take the
/// agent down with it.
const PY_CHECK: &str = r#"
import ast, sys
src = sys.stdin.read()
try:
    ast.parse(src)
except SyntaxError as e:
    print(f"{e.lineno or 0}\t{e.offset or 0}\t{e.msg or 'syntax error'}")
    sys.exit(1)
"#;

fn check_python(path: &Path, text: &str) -> Result<(), SyntaxIssue> {
    use std::io::Write;
    let Some(python) = crate::ast_scan::find_python() else {
        return Ok(());
    };
    let mut cmd = std::process::Command::new(python);
    cmd.args(["-c", PY_CHECK])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    crate::util::hide_console(&mut cmd);
    let Ok(mut child) = cmd.spawn() else { return Ok(()) };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let Ok(out) = child.wait_with_output() else { return Ok(()) };
    if out.status.success() {
        return Ok(());
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut parts = raw.trim().split('\t');
    let line = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let column = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let message = parts.next().unwrap_or("syntax error").to_string();
    Err(SyntaxIssue { path: path.to_path_buf(), line, column, message })
}

fn command_exists(program: &str) -> bool {
    let mut c = std::process::Command::new(program);
    c.arg("--version");
    crate::util::hide_console(&mut c);
    c.output().map(|o| o.status.success()).unwrap_or(false)
}

fn first_meaningful(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    // P2-78: node --check prints "<file>:<line>", the source line, a caret line
    // and only THEN "SyntaxError: ...". Skipping only '^' and '/' lines picked
    // the source line as the diagnostic message. Prefer the real error line.
    if let Some(err) = lines
        .iter()
        .find(|l| l.contains("Error:") || l.starts_with("SyntaxError"))
    {
        return (*err).to_string();
    }
    lines
        .iter()
        .copied()
        .find(|l| !l.starts_with('^') && !l.starts_with('/'))
        .unwrap_or("syntax error")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_rust_passes() {
        let ok = check_text(Path::new("a.rs"), "pub fn add(a: i32, b: i32) -> i32 { a + b }");
        assert!(ok.is_ok(), "{ok:?}");
    }

    #[test]
    fn a_dropped_brace_is_reported_with_a_line() {
        let broken = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n";
        let err = check_text(Path::new("a.rs"), broken).expect_err("must fail");
        assert!(err.line > 0, "line must be real, got {err:?}");
        assert!(err.to_string().contains("syntax error"), "{err}");
    }

    /// A reference to a symbol that does not exist yet is NOT a syntax error:
    /// the gate must never block a legitimate multi-file edit.
    #[test]
    fn unknown_symbols_are_not_syntax_errors() {
        let ok = check_text(
            Path::new("a.rs"),
            "pub fn f() -> i32 { crate::does_not_exist::g() + 1 }",
        );
        assert!(ok.is_ok(), "{ok:?}");
    }


    // ---- v3.0.6 P1: node cannot parse TypeScript, so it must not judge it ---

    /// The routing rule. `node --check` reads plain JavaScript only.
    #[test]
    fn typescript_and_jsx_are_never_handed_to_node_check() {
        for ext in ["js", "mjs", "cjs", "JS"] {
            assert!(node_can_check(ext), "{ext} is plain JavaScript");
        }
        for ext in ["ts", "tsx", "jsx", "mts", "cts"] {
            assert!(
                !node_can_check(ext),
                "{ext} would be rejected by node --check even when it is valid"
            );
        }
        // And the decision is wired end to end: valid TypeScript/JSX passes.
        assert!(check_text(Path::new("a.ts"), "const a: number = 1;\nexport default a;\n").is_ok());
        assert!(check_text(Path::new("a.tsx"), "export const A = () => <div className=\"x\" />;\n").is_ok());
    }

    /// Non-unix arm: nothing to run, and saying so out loud keeps the pair
    /// honest (a missing twin is how a "temporarily disabled" test disappears).
    #[cfg(not(unix))]
    #[test]
    fn a_rejecting_node_does_not_condemn_typescript() {
        // Windows: the stand-in is a shell script, so the end-to-end proof
        // cannot run. It is covered by the unix arm above.
    }

    /// The end-to-end proof that needs a `node` on PATH: a stand-in that behaves
    /// like the real one (it rejects TypeScript) must be ignored for `.ts`, while
    /// a real syntax error in `.js` is still reported.
    #[cfg(unix)]
    #[test]
    fn a_rejecting_node_does_not_condemn_typescript() {
        // v3.0.6: the stand-in is a shell script, so this test only exists on
        // unix. A runtime `if cfg!(windows) { return }` was NOT enough: the
        // `use std::os::unix::…` below still has to COMPILE on Windows, and
        // `std::os::unix` does not exist there. The attribute is what makes the
        // module neutral (platform-audit.py: cfg(test) is not a platform guard).
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("close_fake_node_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("node");
        std::fs::write(
            &fake,
            "#!/bin/sh\n\
             case \"$1\" in\n\
             --version) echo v20.0.0; exit 0;;\n\
             esac\n\
             echo \"$2:1\" >&2\n\
             echo \"SyntaxError: Unexpected token ':'\" >&2\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Serialize the PATH change: the env is process-global.
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        let _g = crate::util::lock_recover(LOCK.get_or_init(|| std::sync::Mutex::new(())));
        let old = std::env::var_os("PATH").unwrap_or_default();
        let mut pathed = std::ffi::OsString::from(dir.as_os_str());
        pathed.push(":");
        pathed.push(&old);
        std::env::set_var("PATH", &pathed);

        let ts = check_text(Path::new("b.ts"), "const a: number = 1;\n");
        let js = check_text(Path::new("b.js"), "const a = ;\n");

        std::env::set_var("PATH", old);
        std::fs::remove_dir_all(&dir).ok();

        assert!(ts.is_ok(), "valid TypeScript must not be refused: {ts:?}");
        assert!(js.is_err(), "a broken .js is still reported: {js:?}");
    }
    #[test]
    fn other_languages_are_left_alone() {
        assert!(check_text(Path::new("a.txt"), "{{{ unbalanced").is_ok());
        assert!(check_text(Path::new("a.toml"), "x = [").is_ok());
    }

    #[test]
    fn broken_python_is_reported_when_an_interpreter_exists() {
        if crate::ast_scan::find_python().is_none() {
            return;
        }
        let err = check_text(Path::new("a.py"), "def f(:\n    pass\n").expect_err("must fail");
        assert!(err.line > 0, "{err:?}");
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-78: node --check prints the source line before the SyntaxError line;
    /// skipping only '^' and '/' picked the source line as the message.
    #[test]
    fn p2_78_node_error_message_is_the_syntax_error_not_the_source_line() {
        let stderr = "/tmp/x.js:1\nconst a = ;\n      ^\n\nSyntaxError: Unexpected token ';'\n";
        let msg = first_meaningful(stderr);
        assert!(msg.starts_with("SyntaxError"), "{msg}");
        assert!(!msg.contains("const a"), "{msg}");
    }
}
