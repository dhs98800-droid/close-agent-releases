//! Compiler supervisor - "compiler foreman"
//!
//! Compiles generated Rust source with rustc, parses diagnostics into
//! structured errors, and drives an auto-fix loop (feed errors back to a
//! fixer until compilation succeeds or attempts run out).

use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};

/// A single diagnostic from the compiler
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompileError {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub code: String,
    pub message: String,
    pub span_snippet: String,
}

impl CompileError {
    /// Format for feeding back to an LLM fixer
    pub fn format_for_llm(&self) -> String {
        format!(
            "[{}] {}:{}:{} - {}\n  {}", self.code, self.file, self.line, self.column, self.message, self.span_snippet
        )
    }
}

/// Result of a compilation attempt
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileResult {
    pub success: bool,
    pub errors: Vec<CompileError>,
    pub artifact: Option<PathBuf>,
}

/// A rustc diagnostic in JSON format (`--error-format=json`)
/// Note: fields are top-level (not nested under a "message" object).
#[derive(Debug, Deserialize)]
struct RustcJson {
    #[serde(default)]
    level: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    code: Option<RustcCode>,
    #[serde(default)]
    spans: Vec<RustcSpan>,
}

#[derive(Debug, Deserialize)]
struct RustcCode {
    #[serde(default)]
    code: String,
}

#[derive(Debug, Deserialize)]
struct RustcSpan {
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    line_start: usize,
    #[serde(default)]
    column_start: usize,
    #[serde(default)]
    text: Vec<RustcText>,
}

#[derive(Debug, Deserialize)]
struct RustcText {
    #[serde(default)]
    text: String,
}

/// Compiler supervisor configuration
#[derive(Debug, Clone)]
pub struct CompilerConfig {
    /// Extra rustc args, e.g. ["-C", "opt-level=3"]
    pub rustc_args: Vec<String>,
    /// Max fix attempts in the auto-fix loop
    pub max_fix_attempts: u32,
}

impl Default for CompilerConfig {
    fn default() -> Self {
        Self {
            rustc_args: vec![],
            max_fix_attempts: 3,
        }
    }
}

/// The compiler supervisor
pub struct CompilerSupervisor {
    config: CompilerConfig,
}

impl CompilerSupervisor {
    pub fn new(config: CompilerConfig) -> Self {
        Self { config }
    }

    /// Compile a source string into a cdylib at `output`.
    /// Returns structured result; never panics on compiler errors.
    /// H3: enforced 120s timeout — a malformed/generated source must not be able
    /// to stall the agent by making rustc hang.
    pub fn compile_to_cdylib(&self, source: &str, output: &Path) -> anyhow::Result<CompileResult> {
        // Write source to a temp file
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("gen.rs");
        std::fs::write(&src, source)?;

        let mut args = vec![
            "--crate-type=cdylib".to_string(),
            "--error-format=json".to_string(),
            "-o".to_string(),
            output.to_string_lossy().to_string(),
        ];
        args.extend(self.config.rustc_args.iter().cloned());
        args.push(src.to_string_lossy().to_string());

        // H3: redirect stdout/stderr to temp files (avoids pipe-buffer deadlock
        // on huge error output) and poll with try_wait so we can enforce a
        // deadline and kill a hung rustc.
        let out_file = dir.path().join("stdout.txt");
        let err_file = dir.path().join("stderr.txt");
        let out_handle = std::fs::File::create(&out_file)?;
        let err_handle = std::fs::File::create(&err_file)?;

        let mut cmd = std::process::Command::new("rustc");
        cmd.args(&args)
            .stdout(std::process::Stdio::from(out_handle))
            .stderr(std::process::Stdio::from(err_handle));
        crate::util::hide_console(&mut cmd);
        let mut child = cmd.spawn()?;

        const COMPILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
        let deadline = std::time::Instant::now() + COMPILE_TIMEOUT;
        let status = loop {
            match child.try_wait()? {
                Some(status) => break status,
                None => {
                    if std::time::Instant::now() >= deadline {
                        tracing::warn!("rustc compile timed out; killing");
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(anyhow::anyhow!(
                            "self_evolve: rustc compile timed out after {}s — generated source was too complex or hung.",
                            COMPILE_TIMEOUT.as_secs()
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        };

        // v3.0.6 (P2): `read_to_string` fails on a single non-UTF-8 byte (a path
        // inside a diagnostic can carry one) and the failure was mapped to an
        // EMPTY string -- the compile was then reported as failed with no
        // diagnostics at all. Decode lossily so the message survives.
        let raw_stderr = std::fs::read(&err_file).unwrap_or_default();
        let stderr = String::from_utf8_lossy(&raw_stderr).into_owned();
        let errors = parse_rustc_json(&stderr);

        if status.success() && errors.is_empty() {
            tracing::info!(artifact = %output.display(), "Compilation succeeded");
            Ok(CompileResult { success: true, errors: vec![], artifact: Some(output.to_path_buf()) })
        } else {
            let mut errors = if errors.is_empty() { parse_rustc_text(&stderr) } else { errors };
            // v3.0.6 (P2): a failure with no parsed diagnostic must still say
            // something. "Compilation failed" with an empty list left the model
            // (and the user) with nothing to act on.
            if errors.is_empty() {
                let tail: String = stderr
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .chars()
                    .take(400)
                    .collect();
                errors.push(CompileError {
                    file: String::new(),
                    line: 0,
                    column: 0,
                    code: String::new(),
                    message: if tail.is_empty() {
                        format!("rustc exited with {status} and printed nothing")
                    } else {
                        tail
                    },
                    span_snippet: String::new(),
                });
            }
            tracing::warn!(errors = errors.len(), "Compilation failed");
            Ok(CompileResult { success: false, errors, artifact: None })
        }
    }

    /// Run the auto-fix loop:
    ///   compile(source) → if fail → fixer(source, errors) → repeat
    ///
    /// The `fixer` closure replaces the LLM call (LongCat in the original
    /// design). Mock it during development.
    pub fn compile_and_fix<F>(
        &self,
        source: &str,
        output: &Path,
        mut fixer: F,
    ) -> anyhow::Result<CompileResult>
    where
        F: FnMut(&str, &[CompileError]) -> anyhow::Result<String>,
    {
        // P2-76: max_fix_attempts = 0 skipped the loop and hit unreachable!().
        // Zero fix rounds still means one compile attempt.
        if self.config.max_fix_attempts == 0 {
            return self.compile_to_cdylib(source, output);
        }
        let mut current = source.to_string();
        for attempt in 1..=self.config.max_fix_attempts {
            tracing::info!(attempt, max = self.config.max_fix_attempts, "Compile attempt");
            let result = self.compile_to_cdylib(&current, output)?;
            if result.success {
                return Ok(result);
            }
            if attempt == self.config.max_fix_attempts {
                return Ok(result);
            }
            current = fixer(&current, &result.errors)?;
        }
        unreachable!()
    }
}

impl Default for CompilerSupervisor {
    fn default() -> Self {
        Self::new(CompilerConfig::default())
    }
}

/// Parse rustc `--error-format=json` output into structured errors
fn parse_rustc_json(stderr: &str) -> Vec<CompileError> {
    let mut errors = Vec::new();
    for line in stderr.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(json) = serde_json::from_str::<RustcJson>(line) {
            if json.level == "error" {
                let span = json.spans.first();
                let snippet = span
                    .and_then(|s| s.text.first())
                    .map(|t| t.text.clone())
                    .unwrap_or_default();
                errors.push(CompileError {
                    file: span.map(|s| s.file_name.clone()).unwrap_or_default(),
                    line: span.map(|s| s.line_start).unwrap_or(0),
                    column: span.map(|s| s.column_start).unwrap_or(0),
                    code: json.code.map(|c| c.code).unwrap_or_default(),
                    message: json.message,
                    span_snippet: snippet,
                });
            }
        }
    }
    errors
}

/// Fallback: parse plain-text rustc output
fn parse_rustc_text(stderr: &str) -> Vec<CompileError> {
    let mut errors = Vec::new();
    let mut current: Option<CompileError> = None;

    for line in stderr.lines() {
        if line.starts_with("error") {
            // P2-77: the summary lines have no diagnostic location and used to
            // become a phantom error with empty file/line.
            if line.starts_with("error: aborting") || line.starts_with("error: could not compile") {
                continue;
            }
            if let Some(e) = current.take() {
                errors.push(e);
            }
            let code = line
                .split(['[', ']']).nth(1)
                .map(|s| s.trim_end_matches(':').to_string())
                .unwrap_or_default();
            let message = line.split_once(':').map(|x| x.1).map(|s| s.trim().to_string()).unwrap_or_default();
            current = Some(CompileError {
                file: String::new(), line: 0, column: 0,
                code, message, span_snippet: String::new(),
            });
        } else if let Some(ref mut e) = current {
            if let Some(pos) = line.find("-->") {
                // P2-77: strip the "-->" arrow and split from the RIGHT so a
                // Windows drive colon stays part of the file name.
                let loc = line[pos + 3..].trim();
                let parts: Vec<&str> = loc.rsplitn(3, ':').collect();
                if parts.len() == 3 {
                    e.file = parts[2].trim().to_string();
                    e.line = parts[1].trim().parse().unwrap_or(0);
                    e.column = parts[0].trim().trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().unwrap_or(0);
                }
            } else if !line.trim().is_empty() && !line.trim_start().starts_with('|') && !line.trim_start().starts_with('^') {
                e.span_snippet.push_str(line.trim());
                e.span_snippet.push('\n');
            }
        }
    }
    if let Some(e) = current {
        errors.push(e);
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_valid_cdylib() {
        let sup = CompilerSupervisor::default();
        let out = std::env::temp_dir().join(format!("close_gen_{}.dll", std::process::id()));
        let source = r#"
            #[no_mangle]
            pub extern "C" fn add(a: i32, b: i32) -> i32 { a + b }
        "#;
        let result = sup.compile_to_cdylib(source, &out).unwrap();
        assert!(result.success, "errors: {:?}", result.errors);
        assert!(result.artifact.is_some());
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn reports_type_error() {
        let sup = CompilerSupervisor::default();
        let out = std::env::temp_dir().join(format!("close_bad_{}.dll", std::process::id()));
        let source = r#"
            #[no_mangle]
            pub extern "C" fn add(a: i32, b: i32) -> i32 { a + b }
            fn bad() { let x: u32 = "str"; }
        "#;
        let result = sup.compile_to_cdylib(source, &out).unwrap();
        assert!(!result.success);
        assert!(!result.errors.is_empty());
        let e = &result.errors[0];
        assert!(e.code.contains("E0308") || e.code.contains("mismatched"), "code: {}", e.code);
    }

    #[test]
    fn compile_and_fix_repairs() {
        let sup = CompilerSupervisor::default();
        let out = std::env::temp_dir().join(format!("close_fix_{}.dll", std::process::id()));
        let broken = r#"
            #[no_mangle]
            pub extern "C" fn add(a: i32, b: i32) -> i32 { a + b }
            fn bad() { let x: u32 = "str"; }
        "#;
        let result = sup.compile_and_fix(broken, &out, |src, errors| {
            // Mock fixer: on first error, replace the offending string
            assert!(!errors.is_empty());
            Ok(src.replace(r#"let x: u32 = "str";"#, r#"let x: u32 = 42;"#))
        }).unwrap();
        assert!(result.success, "errors: {:?}", result.errors);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn parses_rustc_json() {
        let sample = r#"{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"file_name":"gen.rs","line_start":5,"column_start":18,"text":[{"text":"let x: u32 = \"str\";"}]}]}"#;
        let errors = parse_rustc_json(sample);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, "E0308");
        assert_eq!(errors[0].line, 5);
        assert!(errors[0].span_snippet.contains("let x"));
    }

    #[test]
    fn error_format_for_llm() {
        let e = CompileError {
            file: "gen.rs".into(), line: 3, column: 5,
            code: "E0308".into(),
            message: "mismatched types".into(),
            span_snippet: "let x".into(),
        };
        let formatted = e.format_for_llm();
        assert!(formatted.contains("E0308"));
        assert!(formatted.contains("gen.rs:3:5"));
        assert!(formatted.contains("mismatched types"));
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-76: max_fix_attempts = 0 skipped the loop and fell into unreachable!().
    #[test]
    fn p2_76_zero_fix_attempts_compiles_once_without_panicking() {
        let dir = std::env::temp_dir().join(format!("close_p2c_compiler_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("a.dll");
        let mut cfg = CompilerConfig::default();
        cfg.max_fix_attempts = 0;
        let sup = CompilerSupervisor::new(cfg);
        let mut fixer_calls = 0;
        let result = sup
            .compile_and_fix("fn broken( {", &out, |_s, _e| {
                fixer_calls += 1;
                Ok(String::new())
            })
            .expect("zero attempts must compile once, not panic");
        assert!(!result.success);
        assert_eq!(fixer_calls, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-77: the fallback text parser kept the "-->" prefix in the file name,
    /// broke on a Windows drive colon, and invented a phantom error for
    /// "error: aborting".
    #[test]
    fn p2_77_text_diagnostics_parse_arrow_and_skip_aborting_summary() {
        let stderr = r#"error[E0308]: mismatched types
 --> C:\proj\src\main.rs:12:5
  |
12 |     foo
  |     ^^^ expected u32, found &str

error: aborting due to 1 previous error
"#;
        let errs = parse_rustc_text(stderr);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].file, r"C:\proj\src\main.rs");
        assert_eq!(errs[0].line, 12);
        assert_eq!(errs[0].column, 5);

        let posix = "error: bad\n --> src/lib.rs:7:3\n";
        let errs = parse_rustc_text(posix);
        assert_eq!(errs[0].file, "src/lib.rs");
        assert_eq!(errs[0].line, 7);
        assert_eq!(errs[0].column, 3);
    }
}
