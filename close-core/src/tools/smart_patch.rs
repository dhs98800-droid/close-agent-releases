//! `smart_patch` — error-located patch analysis and (optional) real unified diff
//! generation.
//!
//! Contract (CA-005): the tool emits a unified diff ONLY when the caller
//! supplies the intended result (`new_content` or `replacements`). Otherwise it
//! returns an analysis (error location + context + usages), never a fake diff.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
use serde_json::json;
use std::path::Path;

pub struct SmartPatchTool;

impl Tool for SmartPatchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "smart_patch".into(),
            description: "Analyze an error and locate the right code, and — when `new_content` or `replacements` is provided — emit a REAL unified diff (apply it with your normal edit tooling). Without a proposed result it returns analysis only, never a fabricated diff.".into(),
            parameters: json!({
                "type": "object",
                "required": ["error", "files"],
                "properties": {
                    "error": { "type": "string", "description": "Error message, stack trace, or test failure output" },
                    "files": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "File path (relative to cwd)" },
                                "content": { "type": "string", "description": "Current file content (optional, read from disk if omitted)" },
                                "new_content": { "type": "string", "description": "Proposed full replacement content -> emit a unified diff" },
                                "replacements": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "old_text": { "type": "string" },
                                            "new_text": { "type": "string" }
                                        },
                                        "required": ["old_text", "new_text"]
                                    },
                                    "description": "Proposed exact replacements -> emit a unified diff"
                                }
                            },
                            "required": ["path"]
                        },
                        "minItems": 1
                    },
                    "max_changes": { "type": "integer", "default": 3, "description": "Max number of diff hunks to emit (not a file limit)" },
                    "context_lines": { "type": "integer", "default": 3, "description": "Context lines around each hunk" }
                }
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let error = args.get("error").and_then(|v| v.as_str()).unwrap_or("");
        let files = args.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let max_changes = args.get("max_changes").and_then(|v| v.as_u64()).unwrap_or(3).max(1) as usize;
        let context_lines = args.get("context_lines").and_then(|v| v.as_u64()).unwrap_or(3) as usize;

        if error.is_empty() {
            return Err(anyhow::anyhow!("smart_patch: 'error' must not be empty"));
        }
        if files.is_empty() {
            return Err(anyhow::anyhow!("smart_patch: at least one file must be provided"));
        }

        let mut analyses = Vec::new();
        let mut diffs = Vec::new();
        let mut hunks_left = max_changes;

        for file_arg in files {
            let path_str = file_arg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if path_str.is_empty() {
                return Err(anyhow::anyhow!("smart_patch: every file needs a non-empty 'path'"));
            }
            // P2-92: resolve against the SESSION workspace and enforce the
            // path policy exactly like read_file/apply_patch. Raw absolute or
            // `..` paths read anywhere, so a .env analysis could place the
            // file's (deleted) lines verbatim into the emitted diff.
            let full_path = crate::sandbox::tool_path(Path::new(path_str));
            if let Some(kind) = crate::path_policy::refusal(&full_path) {
                return Err(anyhow::anyhow!(
                    "smart_patch: refusing to read {}: it is a {} path",
                    full_path.display(),
                    kind.reason()
                ));
            }
            // v1.0.117 (M4/M5): this tool only READS (it emits a diff for the
            // caller to apply), so no write gate belongs here — a guard_write
            // would refuse to even analyse a file outside the workspace.
            let original = if let Some(c) = file_arg.get("content").and_then(|v| v.as_str()) {
                c.to_string()
            } else {
                // CA-005: a read failure must be surfaced, never treated as "".
                std::fs::read_to_string(&full_path).map_err(|e| {
                    anyhow::anyhow!("smart_patch: cannot read {}: {e}", full_path.display())
                })?
            };
            let target = locate_error_line(error, path_str, &original);
            let proposed = proposed_content(&file_arg, &original)?;

            if let Some(new_content) = proposed {
                if hunks_left == 0 {
                    analyses.push(format!(
                        "{}: diff omitted (max_changes={max_changes} reached)",
                        path_str
                    ));
                    continue;
                }
                let (diff, hunks) = unified_diff(
                    path_str,
                    &original,
                    &new_content,
                    context_lines,
                    hunks_left,
                );
                hunks_left = hunks_left.saturating_sub(hunks);
                if diff.trim().is_empty() {
                    analyses.push(format!("{path_str}: proposed content is identical; no diff"));
                } else {
                    diffs.push(diff);
                }
            } else {
                analyses.push(self.analyze(error, path_str, &original, target, context_lines));
            }
        }

        if !diffs.is_empty() {
            let mut out = String::new();
            out.push_str(&format!("Unified diff ({} file(s), {} hunk(s)):\n", diffs.len(), max_changes - hunks_left));
            for d in diffs {
                out.push_str(&d);
                if !d.ends_with('\n') {
                    out.push('\n');
                }
            }
            if !analyses.is_empty() {
                out.push_str("\nNotes:\n");
                out.push_str(&analyses.join("\n"));
            }
            return Ok(out);
        }

        Ok(format!(
            "Patch analysis for {} file(s) (no proposed result supplied, so no diff was invented):\n\n{}",
            analyses.len(),
            analyses.join("\n\n")
        ))
    }
}

impl SmartPatchTool {
    fn analyze(&self, error: &str, path: &str, content: &str, target: usize, context_lines: usize) -> String {
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        let mut out = String::new();
        out.push_str(&format!("## {path}\n"));
        out.push_str(&format!(
            "target line: {target} (file has {total} lines)\nerror: {}\n\n",
            error.lines().next().unwrap_or("").trim()
        ));
        if total == 0 {
            out.push_str("(file is empty)\n");
            return out;
        }
        let idx = target.saturating_sub(1).min(total - 1);
        let start = idx.saturating_sub(context_lines);
        let end = (idx + context_lines + 1).min(total);
        out.push_str("Current code:\n");
        for (i, line) in lines.iter().enumerate().take(end).skip(start) {
            let mark = if i == idx { ">>>" } else { "   " };
            out.push_str(&format!("{mark} {:>5} | {line}\n", i + 1));
        }
        if let Some(sym) = symbol_at_line(content, target) {
            let usages = crate::tools::grep_files::FindReferencesTool
                .run(json!({ "symbol": sym, "dir": ".", "max_results": 15 }))
                .unwrap_or_else(|e| format!("usage search failed: {e}"));
            out.push_str(&format!("\nUsages of `{sym}`:\n{usages}\n"));
        }
        out.push_str("\nSupply `new_content` or `replacements` to get a real unified diff.\n");
        out
    }
}

/// Apply explicit proposed changes, or return None for analysis-only.
fn proposed_content(file_arg: &serde_json::Value, original: &str) -> anyhow::Result<Option<String>> {
    if let Some(new) = file_arg.get("new_content").and_then(|v| v.as_str()) {
        return Ok(Some(new.to_string()));
    }
    let Some(reps) = file_arg.get("replacements").and_then(|v| v.as_array()) else {
        return Ok(None);
    };
    if reps.is_empty() {
        return Ok(None);
    }
    let mut out = original.to_string();
    for (i, r) in reps.iter().enumerate() {
        let old = r.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
        let new = r.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
        if old.is_empty() {
            return Err(anyhow::anyhow!("smart_patch: replacement {} has empty old_text", i + 1));
        }
        if !out.contains(old) {
            return Err(anyhow::anyhow!(
                "smart_patch: replacement {} old_text not found (file may have changed)",
                i + 1
            ));
        }
        out = out.replacen(old, new, 1);
    }
    Ok(Some(out))
}

/// Locate the first error line that belongs to `file` (supports `file:line:col`,
/// `file.rs:10: error`, `--> file:10:5`, and `at file:line`). Falls back to the
/// first plausible line number in the error text, then line 1.
fn locate_error_line(error: &str, file: &str, content: &str) -> usize {
    let total = content.lines().count().max(1);
    let want = file.replace('\\', "/").to_lowercase();
    let base = Path::new(file)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| want.clone());
    let re = regex::Regex::new(
        r"(?i)(?:^|[\s(\[]|-->\s*)([^\s:()\[\]]+\.(?:rs|py|js|ts|tsx|jsx|go|java|c|cc|cpp|h|hpp|cs|rb|php|swift|kt|scala|sh|ps1)):(\d+)(?::(\d+))?",
    )
    .ok();
    if let Some(re) = re {
        for cap in re.captures_iter(error) {
            let p = cap.get(1).map(|m| m.as_str()).unwrap_or("").replace('\\', "/").to_lowercase();
            if p.ends_with(&want) || p.ends_with(&base) {
                if let Some(line) = cap.get(2).and_then(|m| m.as_str().parse::<usize>().ok()) {
                    return line.clamp(1, total);
                }
            }
        }
    }
    // Fallback: first `:N` number in the error.
    let fallback = regex::Regex::new(r":(\d+)(?::\d+)?\b").ok();
    if let Some(re) = fallback {
        if let Some(n) = re
            .captures(error)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<usize>().ok())
        {
            return n.clamp(1, total);
        }
    }
    1
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

/// Produce a standard unified diff (line-based LCS) limited to `max_hunks`.
/// Returns (diff, hunk_count).
fn unified_diff(path: &str, old: &str, new: &str, context: usize, max_hunks: usize) -> (String, usize) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return (String::new(), 0);
    }
    // Keep the DP bounded; for very large files use a single whole-file hunk.
    if a.len().saturating_mul(b.len()) > 4_000_000 {
        let mut out = format!("--- a/{path}\n+++ b/{path}\n");
        out.push_str(&format!("@@ -1,{} +1,{} @@\n", a.len(), b.len()));
        for l in &a { out.push_str(&format!("-{l}\n")); }
        for l in &b { out.push_str(&format!("+{l}\n")); }
        return (out, 1);
    }

    // LCS table.
    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut ops: Vec<(Op, Option<&str>, Option<&str>)> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push((Op::Equal, Some(a[i]), Some(b[j])));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push((Op::Delete, Some(a[i]), None));
            i += 1;
        } else {
            ops.push((Op::Insert, None, Some(b[j])));
            j += 1;
        }
    }
    while i < n {
        ops.push((Op::Delete, Some(a[i]), None));
        i += 1;
    }
    while j < m {
        ops.push((Op::Insert, None, Some(b[j])));
        j += 1;
    }

    // Group changed ops into hunks with context.
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (op, _, _))| *op != Op::Equal)
        .map(|(i, _)| i)
        .collect();
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    // T-P2-48: hunks past `max_hunks` used to be dropped in silence, so the
    // diff looked complete while whole changed regions were missing from it.
    //
    // P2-93: count dropped HUNKS, not changed ops. A replaced line is a
    // Delete+Insert pair (two changed ops in one region); counting every op
    // reported "2 more hunk(s)" for a single omitted region. Track the dropped
    // region's end exactly like the kept-hunk merge above.
    let mut dropped_hunks = 0usize;
    let mut dropped_end: Option<usize> = None;
    for &c in &changed {
        let start = c.saturating_sub(context);
        let end = (c + context + 1).min(ops.len());
        if let Some(last) = hunks.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        if hunks.len() < max_hunks {
            hunks.push((start, end));
        } else if let Some(d_end) = dropped_end.as_mut() {
            if start <= *d_end {
                *d_end = (*d_end).max(end);
            } else {
                dropped_hunks += 1;
                *d_end = end;
            }
        } else {
            dropped_hunks += 1;
            dropped_end = Some(end);
        }
    }

    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for (start, end) in &hunks {
        // Compute old/new start/count for the hunk header.
        let old_before: usize = ops[..*start]
            .iter()
            .filter(|(o, _, _)| *o != Op::Insert)
            .count();
        let new_before: usize = ops[..*start]
            .iter()
            .filter(|(o, _, _)| *o != Op::Delete)
            .count();
        let old_count = ops[*start..*end].iter().filter(|(o, _, _)| *o != Op::Insert).count();
        let new_count = ops[*start..*end].iter().filter(|(o, _, _)| *o != Op::Delete).count();
        let old_start = if old_count == 0 { old_before } else { old_before + 1 };
        let new_start = if new_count == 0 { new_before } else { new_before + 1 };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for (op, left, right) in &ops[*start..*end] {
            match op {
                Op::Equal => out.push_str(&format!(" {}\n", left.unwrap_or(""))),
                Op::Delete => out.push_str(&format!("-{}\n", left.unwrap_or(""))),
                Op::Insert => out.push_str(&format!("+{}\n", right.unwrap_or(""))),
            }
        }
    }
    if dropped_hunks > 0 {
        out.push_str(&format!(
            "[... {dropped_hunks} more hunk(s) omitted by max_hunks={max_hunks}: this diff is NOT the complete change. Raise max_hunks to see them.]\n"
        ));
    }
    (out, hunks.len())
}

/// Extract the symbol declared on/near `line` (1-based).
fn symbol_at_line(content: &str, line: usize) -> Option<String> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() || line == 0 {
        return None;
    }
    let idx = line - 1;
    let start = idx.saturating_sub(2);
    let end = (idx + 3).min(lines.len());
    for l in &lines[start..end] {
        let t = l.trim();
        for kw in ["fn ", "def ", "class ", "struct ", "trait ", "impl ", "function "] {
            if let Some(pos) = t.find(kw) {
                let rest = &t[pos + kw.len()..];
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_real_unified_diff() {
        let old = "fn main() {\n    let x = 1;\n    println!(\"{}\", x);\n}\n";
        let new = "fn main() {\n    let x = 2;\n    println!(\"{}\", x);\n}\n";
        let (d, n) = unified_diff("src/main.rs", old, new, 1, 3);
        assert_eq!(n, 1);
        assert!(d.contains("--- a/src/main.rs"));
        assert!(d.contains("+++ b/src/main.rs"));
        assert!(d.contains("-    let x = 1;"));
        assert!(d.contains("+    let x = 2;"));
    }

    #[test]
    fn max_changes_limits_hunks() {
        let old = (0..20).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let new = old
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "line eighteen\n");
        let (_, n) = unified_diff("f.txt", &old, &new, 0, 1);
        assert_eq!(n, 1);
    }

    #[test]
    fn replacements_must_match() {
        let arg = json!({"path":"a.rs","replacements":[{"old_text":"nope","new_text":"x"}]});
        assert!(proposed_content(&arg, "hello").is_err());
        let ok = json!({"path":"a.rs","replacements":[{"old_text":"hello","new_text":"bye"}]});
        assert_eq!(proposed_content(&ok, "hello").unwrap().unwrap(), "bye");
    }

    #[test]
    fn missing_file_is_an_error() {
        let t = SmartPatchTool;
        let r = t.run(json!({"error": "boom", "files": [{"path": "__definitely_missing__.rs"}]}));
        assert!(r.is_err());
    }

    #[test]
    fn error_line_supports_rust_formats() {
        let content = "a\nb\nc\nd\ne\n";
        assert_eq!(locate_error_line("src/x.rs:4:9: error: bad", "src/x.rs", content), 4);
        assert_eq!(locate_error_line("  --> src/x.rs:3:1", "src/x.rs", content), 3);
        assert_eq!(locate_error_line("at src/x.rs:5", "src/x.rs", content), 5);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-92: smart_patch read raw absolute/`..` paths with no path policy, so
    /// a credential file was read and its lines placed into the analysis/diff.
    #[test]
    fn p2_92_smart_patch_refuses_credential_files() {
        let dir = std::env::temp_dir().join(format!("close_p2c_sp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(".env");
        std::fs::write(&f, "TOKEN=very-secret\n").unwrap();
        let err = SmartPatchTool
            .run(serde_json::json!({
                "error": "boom at line 1",
                "files": [{"path": f.to_string_lossy()}]
            }))
            .expect_err("a credential file must be refused")
            .to_string();
        assert!(err.contains("credential") || err.contains("refusing"), "{err}");
        assert!(!err.contains("very-secret"), "secret leaked into the refusal: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-93: a single omitted hunk (a replaced line = Delete+Insert) was
    /// counted once per changed op, reporting "2 more hunk(s)" for one region.
    #[test]
    fn p2_93_omitted_hunks_are_counted_by_region_not_by_op() {
        let old = (0..20).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let new = old
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "line eighteen\n");
        let (diff, kept) = unified_diff("f.txt", &old, &new, 0, 1);
        assert_eq!(kept, 1);
        assert!(diff.contains("1 more hunk(s) omitted"), "{diff}");
        assert!(!diff.contains("2 more hunk(s) omitted"), "{diff}");
    }
}
