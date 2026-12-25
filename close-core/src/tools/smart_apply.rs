//! smart_apply.rs — Smart apply/read/grep tool family.
//!
//! Bundles the read-edit-verify cycle (and its read-only / search companions)
//! into one tool call so the agent spends fewer turns and tokens per change.
//! All tool descriptions and error messages are English (P22 i18n contract).

use crate::tool::{Tool, ToolSpec, ToolArgs, ToolOutput};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Refuse edits to system directories and credential files.
///
/// v1.0.70 (audit B-06): this used to be a private heuristic that was WEAKER
/// than `read_file`'s — it missed `C:\Windows`, `/System`, `/Library`, and never
/// resolved symlinks, so the same path could be refused by one tool and
/// accepted by another. Both now delegate to `crate::path_policy`, which is the
/// single source of truth.
fn refusal_reason(path: &Path) -> Option<String> {
    crate::path_policy::refusal(path).map(|r| r.reason().to_string())
}

/// Smart apply: read-edit-verify a file in one shot.
pub struct SmartApplyTool;

impl Tool for SmartApplyTool {
    // The output IS a status envelope ({"ok": ...}); ok:false is a failed call.
    fn reports_status_json(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "smart_apply".to_string(),
            description: "Smart apply: read the file -> compute and apply the edit -> read back to verify -> optionally run a verify command. One call completes the read-edit-verify cycle, drastically reducing token round-trips.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Target file path (relative to cwd)" },
                    "old_text": { "type": "string", "description": "Exact text to replace (must match exactly, include surrounding context)" },
                    "new_text": { "type": "string", "description": "The new replacement text" },
                    "verify_cmd": { "type": "string", "description": "Optional: a verify command to run after applying (e.g. cargo test, python -m pytest)" },
                    "description": { "type": "string", "description": "Brief description of this edit (for logs/audit)" }
                },
                "required": ["path", "old_text", "new_text"]
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let path_str = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let old_text = args.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
        let new_text = args.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
        let verify_cmd = args.get("verify_cmd").and_then(|v| v.as_str()).unwrap_or("");
        let description = args.get("description").and_then(|v| v.as_str()).unwrap_or("");

        if path_str.is_empty() || old_text.is_empty() {
            return Err(anyhow::anyhow!("path and old_text must not be empty"));
        }

        let cwd = crate::sandbox::Policy::current().workspace().to_path_buf();
        let path = crate::sandbox::tool_path(std::path::Path::new(path_str));
        crate::sandbox::guard_write(&path)?;

        // Safety: refuse to touch sensitive files (same policy as read_file).
        if let Some(reason) = refusal_reason(&path) {
            // P1-36: a refusal is a failed call, not an Ok success.
            return Err(anyhow::anyhow!(
                "Refusing to edit {}: it is a {reason}.",
                path.display()
            ));
        }

        // 1. Read the original file
        let original = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => return Err(anyhow::anyhow!("Failed to read the file: {e}")),
        };

        // 2. Exact match, with ONE whitespace-trimmed fallback.
        //    v1.0.70 (audit B-09): the needle used for MATCHING must also be the
        //    needle used for REPLACING. The old code validated `old_text.trim()`
        //    but then replaced `old_text`, so a whitespace-only difference made
        //    the call succeed as a no-op ("Content unchanged").
        let (needle, used_trim_fallback) = if original.contains(old_text) {
            (old_text.to_string(), false)
        } else {
            let trimmed = old_text.trim();
            if trimmed.is_empty() || !original.contains(trimmed) {
                return Err(anyhow::anyhow!(
                    "old_text not found in the file. File length: {}, old_text length: {}. Confirm the original text with read_file and retry.",
                    original.len(),
                    old_text.len()
                ));
            }
            (trimmed.to_string(), true)
        };

        // 3. v3.0.6 tool audit (T-P0-2): the replacement must be UNIQUE.
        //
        // `str::replace` replaces EVERY occurrence, and the tool called it
        // unconditionally and answered `ok: true`. So an `old_text` that
        // happened to appear twice — a `return None;`, an `Ok(())` arm, a
        // repeated log line, which is the normal shape of a refactor target —
        // rewrote BOTH places while the reply described ONE edit with
        // `lines_changed: -1 +1`. The read-back check cannot catch it (it only
        // proves the write landed), and the model has no reason to look again.
        //
        // `edit_file` and `multi_edit` already refuse an ambiguous match; this
        // is the same contract, so smart_apply refuses too instead of silently
        // editing code the model never pointed at. The count is taken of the
        // needle that actually matched (exact, or the trim fallback).
        let occurrences = original.matches(needle.as_str()).count();
        if occurrences > 1 {
            return Err(anyhow::anyhow!(
                "[Edit Ambiguous] old_text matched {occurrences} places in {}. smart_apply edits \
                 exactly one place, so nothing was written. Add the surrounding lines that make \
                 the match unique. (To change every occurrence, use edit_file with \
                 replace_all=true.)",
                path.display()
            ));
        }
        let modified = original.replacen(needle.as_str(), new_text, 1);
        if modified == original {
            return Err(anyhow::anyhow!(
                "Content unchanged after replacement: old_text may have matched multiple places or had no effect"
            ));
        }

        // 4. WRITE-AHEAD journal (v1.0.70, audit B-01).
        //    `file_session` is a read/CAS baseline, NOT an undo record: it never
        //    stored the original bytes. Copy the pre-image into the task's undo
        //    store BEFORE the write, so a crash can only ever leave a spare
        //    backup, never an unbacked change (invariant I2).
        let pre = crate::journal::pre_image(std::slice::from_ref(&path));

        // CAS baseline: same discipline as edit_file / write_file.
        match std::fs::read(&path) {
            Ok(pre_bytes) => {
                super::file_session::mark_read(&path, &pre_bytes);
            }
            Err(e) => tracing::warn!(target: "smart_apply", error = %e, "failed to read pre-edit bytes"),
        }
        super::file_session::record_write(&path, modified.as_bytes());

        // 5. Write the file (v1.0.72, audit P0-5: atomic — a crash between
        // truncate and write would otherwise leave the user's source file
        // half-written while the journal already lists it as undoable).
        let write_res = if crate::util::is_symlink(&path) {
            std::fs::write(&path, &modified)
        } else {
            crate::util::write_atomic(&path, modified.as_bytes())
        };
        if let Err(e) = write_res {
            return Err(anyhow::anyhow!("Failed to write the file: {e}"));
        }

        // 6. Read back to verify the write actually took effect.
        let verify_content = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => return Err(anyhow::anyhow!("Read-back verification failed: {e}")),
        };
        if verify_content != modified {
            return Err(anyhow::anyhow!(
                "Read-back content does not match the expected result; the write may not have taken effect"
            ));
        }

        // 6.5 v1.0.117 (M5): syntax gate. A patch that does not parse is not a
        // patch, it is a corrupted file — roll it back IMMEDIATELY so the next
        // call (a fix, or the repair loop) starts from a valid tree instead of
        // compounding damage.
        if let Err(issue) = crate::verify::check_text(&path, &modified) {
            let restored = if crate::util::is_symlink(&path) {
                std::fs::write(&path, original.as_bytes()).is_ok()
            } else {
                crate::util::write_atomic(&path, original.as_bytes()).is_ok()
            };
            // The CAS baseline was updated BEFORE the gate ran; leaving it on
            // the rejected content makes the next edit_file report a bogus
            // "StaleContentError" against a file this call just restored.
            if restored {
                super::file_session::record_write(&path, original.as_bytes());
            }
            return Ok(json!({
                "ok": false,
                "path": path_str,
                "error": "SYNTAX_INVALID",
                "detail": issue.to_string(),
                "rolled_back": restored,
                "hint": "The file was restored to its previous content. Send a corrected replacement — do not retry the same text."
            })
            .to_string());
        }

        // 7. Optionally run a verify command (cross-platform: cmd on Windows, sh elsewhere).
        let mut verify_output = String::new();
        let mut verify_ok: Option<bool> = None;
        let mut verify_exit_code: Option<i32> = None;
        if !verify_cmd.is_empty() {
            // v1.0.117 (post-review P0): `verify_cmd` is a model-supplied
            // parameter. It used to spawn `sh -c` directly, which let one tool
            // call bypass the whole capability layer (M4). Every child process a
            // tool starts must come from `sandbox::command`.
            let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
            let policy = crate::sandbox::Policy::current();
            let output = crate::sandbox::command(
                &policy,
                shell,
                &[flag.to_string(), verify_cmd.to_string()],
            )
            .and_then(|mut c| Ok(c.current_dir(&cwd).output()?));
            match output {
                Ok(out) => {
                    verify_ok = Some(out.status.success());
                    verify_exit_code = out.status.code();
                    verify_output = String::from_utf8_lossy(&out.stdout).to_string();
                    if !out.status.success() {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        verify_output.push_str("\n[stderr]\n");
                        verify_output.push_str(&stderr);
                    }
                }
                Err(e) => {
                    verify_ok = Some(false);
                    verify_output = format!("verify command failed to launch: {e}");
                }
            }
        }

        // P2-67: a non-zero verify exit used to be reported with ok:true and no
        // exit code, so a model that only read `ok` believed verification
        // passed. `ok` now reflects the verify result when one ran, and the
        // exit code is stated explicitly.
        let verify_passed = verify_ok.unwrap_or(true);
        let mut result = json!({
            "ok": verify_passed,
            "path": path_str,
            "description": description,
            "lines_changed": format!("-{} +{}", old_text.lines().count(), new_text.lines().count()),
            "verify_output": if verify_output.is_empty() && verify_cmd.is_empty() { "skipped" } else { &verify_output }
        });
        if let Some(ok) = verify_ok {
            result["verify_ok"] = json!(ok);
        }
        if let Some(code) = verify_exit_code {
            result["verify_exit_code"] = json!(code);
        }
        if !verify_passed {
            result["error"] = json!("VERIFY_FAILED");
        }
        // Additive keys only — the base contract above is unchanged (invariant
        // I8). They appear only when they carry information, so an existing
        // consumer that ignores them sees exactly the old shape.
        if let Some(w) = pre.warning() {
            result["undo_warning"] = json!(w);
        }
        if used_trim_fallback {
            result["matched"] = json!("whitespace-trimmed fallback");
        }

        Ok(serde_json::to_string(&result).unwrap_or_default())
    }
}

/// Smart read: offset/limit/keyword/regex on-demand reader.
pub struct SmartReadTool;

impl Tool for SmartReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "smart_read".to_string(),
            description: "Smart read: offset/limit/keyword/regex-aware on-demand file reader. Avoids loading whole large files when you only need a slice.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path (relative to cwd)" },
                    "offset": { "type": "integer", "description": "Starting line number (0-indexed)", "default": 0 },
                    "limit": { "type": "integer", "description": "Maximum number of lines to read", "default": 200 },
                    "keyword": { "type": "string", "description": "Return only lines containing this keyword (case-insensitive)" },
                    "pattern": { "type": "string", "description": "Regex pattern; return only matching lines" },
                    "context_lines": { "type": "integer", "description": "Lines of context around each match", "default": 2 }
                },
                "required": ["path"]
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let path_str = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
        let keyword = args.get("keyword").and_then(|v| v.as_str()).map(|s| s.trim()).unwrap_or("");
        let pattern = args.get("pattern").and_then(|v| v.as_str()).map(|s| s.trim()).unwrap_or("");
        let context = args.get("context_lines").and_then(|v| v.as_u64()).unwrap_or(2) as usize;

        if path_str.is_empty() {
            return Err(anyhow::anyhow!("path must not be empty"));
        }

        // P2-66: resolve through the session workspace and enforce the same
        // path policy read_file does. cwd.join() let an absolute path or `..`
        // read anywhere and never refused credential/system files.
        let path = crate::sandbox::tool_path(Path::new(path_str));
        if let Some(kind) = crate::path_policy::refusal(&path) {
            return Err(anyhow::anyhow!(
                "smart_read: refusing to read {}: it is a {} path",
                path.display(),
                kind.reason()
            ));
        }

        let content = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => return Err(anyhow::anyhow!("Failed to read the file: {e}")),
        };

        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        let start = offset.min(total);
        let end = (start + limit).min(total);

        let mut selected: Vec<(usize, &str)> = Vec::new();

        if !pattern.is_empty() {
            let re = match regex::Regex::new(pattern) {
                Ok(r) => r,
                Err(e) => return Err(anyhow::anyhow!("Invalid regex: {e}")),
            };
            for (i, line) in lines.iter().enumerate() {
                if re.is_match(line) {
                    let s = i.saturating_sub(context);
                    let e = (i + context + 1).min(total);
                    for j in s..e {
                        selected.push((j, lines[j]));
                    }
                }
            }
            selected.sort_by_key(|(i, _)| *i);
            selected.dedup_by(|a, b| a.0 == b.0);
        } else if !keyword.is_empty() {
            let kw = keyword.to_lowercase();
            for (i, line) in lines.iter().enumerate() {
                if line.to_lowercase().contains(&kw) {
                    let s = i.saturating_sub(context);
                    let e = (i + context + 1).min(total);
                    for j in s..e {
                        selected.push((j, lines[j]));
                    }
                }
            }
            selected.sort_by_key(|(i, _)| *i);
            selected.dedup_by(|a, b| a.0 == b.0);
        } else {
            for i in start..end {
                selected.push((i, lines[i]));
            }
        }

        if selected.is_empty() {
            return Ok(json!({
                "path": path_str,
                "total_lines": total,
                "content": "(no matches)",
                "range": [offset, offset]
            })
            .to_string());
        }

        let mut out = String::new();
        for (i, line) in &selected {
            out.push_str(&format!("{:4}: {}\n", i + 1, line));
        }

        let first = selected.first().map(|(i, _)| *i).unwrap_or(0) + 1;
        let last = selected.last().map(|(i, _)| *i).unwrap_or(0) + 1;

        Ok(json!({
            "path": path_str,
            "total_lines": total,
            "content": out.trim_end(),
            "range": [first as i64, last as i64]
        })
        .to_string())
    }
}

/// Smart grep: returns code blocks (with context), not raw lines.
pub struct SmartGrepTool;

impl Tool for SmartGrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "smart_grep".to_string(),
            description: "Smart grep: returns matched code blocks (with surrounding context), not raw lines. Auto-detects function/struct boundaries; ideal for exploring unfamiliar codebases.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Regex pattern to search for" },
                    "path": { "type": "string", "description": "Root directory to search (relative to cwd)", "default": "." },
                    "include": { "type": "string", "description": "Filename glob (e.g. *.rs)" },
                    "max_results": { "type": "integer", "description": "Maximum matches to return", "default": 10 },
                    "context_lines": { "type": "integer", "description": "Context lines around each match", "default": 5 }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
        let root = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let include = args.get("include").and_then(|v| v.as_str()).unwrap_or("");
        let max_results = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
        let context = args.get("context_lines").and_then(|v| v.as_u64()).unwrap_or(5) as usize;

        if pattern.is_empty() {
            return Err(anyhow::anyhow!("pattern must not be empty"));
        }

        // P2-66: same workspace resolution + path policy for the search root;
        // the walk below no longer follows symlinked directories.
        let root_path = crate::sandbox::tool_path(Path::new(root));
        if let Some(kind) = crate::path_policy::refusal(&root_path) {
            return Err(anyhow::anyhow!(
                "smart_grep: refusing to search {}: it is a {} path",
                root_path.display(),
                kind.reason()
            ));
        }
        if !root_path.exists() {
            return Err(anyhow::anyhow!(
                "smart_grep: search root does not exist: {}",
                root_path.display()
            ));
        }

        let re = match regex::Regex::new(pattern) {
            Ok(r) => r,
            Err(e) => return Err(anyhow::anyhow!("Invalid regex: {e}")),
        };

        let mut results = Vec::new();
        let mut count = 0;

        fn walk(
            dir: &Path,
            re: &regex::Regex,
            include: &str,
            results: &mut Vec<Value>,
            context: usize,
            max: usize,
            count: &mut usize,
        ) {
            if *count >= max {
                return;
            }
            let entries = match std::fs::read_dir(dir) {
                Ok(e) => e,
                Err(_) => return,
            };
            for entry in entries.flatten() {
                if *count >= max {
                    break;
                }
                let path = entry.path();
                // P2-66: DirEntry::file_type does NOT follow symlinks, so a
                // symlinked directory back to an ancestor cannot make the walk
                // loop or report the same file many times.
                let ft = match entry.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if ft.is_dir() {
                    walk(&path, re, include, results, context, max, count);
                } else if ft.is_file() {
                    if crate::path_policy::refusal(&path).is_some() {
                        continue;
                    }
                    let fname = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    if !include.is_empty() && !glob_match(include, fname) {
                        continue;
                    }
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        let lines: Vec<&str> = content.lines().collect();
                        for (i, line) in lines.iter().enumerate() {
                            if *count >= max {
                                break;
                            }
                            if re.is_match(line) {
                                let s = i.saturating_sub(context);
                                let e = (i + context + 1).min(lines.len());
                                let mut snippet = String::new();
                                for j in s..e {
                                    snippet.push_str(&format!("{:4}: {}\n", j + 1, lines[j]));
                                }
                                let display_path = path
                                    .strip_prefix(std::env::current_dir().unwrap_or_default())
                                    .unwrap_or(&path)
                                    .to_string_lossy()
                                    .to_string();
                                results.push(json!({
                                    "file": display_path,
                                    "line": i + 1,
                                    "snippet": snippet.trim_end()
                                }));
                                *count += 1;
                            }
                        }
                    }
                }
            }
        }

        fn glob_match(pattern: &str, name: &str) -> bool {
            let re = pattern.replace("*", ".*").replace("?", ".");
            regex::Regex::new(&format!("^{}$", re))
                .map(|r| r.is_match(name))
                .unwrap_or(false)
        }

        walk(
            &root_path,
            &re,
            include,
            &mut results,
            context,
            max_results,
            &mut count,
        );

        Ok(json!({
            "pattern": pattern,
            "matches": results
        })
        .to_string())
    }
}

/// Register all smart tools (called from register_builtins).
pub fn register_smart_tools(registry: &mut crate::tool::ToolRegistry) {
    registry.register(SmartApplyTool);
    registry.register(SmartReadTool);
    registry.register(SmartGrepTool);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-P0-2: `str::replace` rewrote EVERY occurrence while the reply
    /// described one edit with `lines_changed: -1 +1`. The read-back check
    /// cannot catch that (it only proves the write landed), so an `old_text`
    /// that appears twice must be REFUSED, not applied twice.
    #[test]
    fn a_replacement_that_matches_twice_is_refused_and_nothing_is_written() {
        let dir = std::env::temp_dir().join(format!("close_smart_apply_amb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.rs");
        let original = "fn a() { return None; }\nfn b() { return None; }\n";
        std::fs::write(&f, original).unwrap();
        let err = SmartApplyTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "old_text": "return None;",
                "new_text": "return Some(1);"
            }))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("Edit Ambiguous"), "expected an ambiguity refusal: {err}");
        assert!(err.contains("2 places"), "the count must be stated: {err}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), original, "nothing may be written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The unique case still works, and still writes exactly one place.
    #[test]
    fn a_unique_replacement_still_applies_once() {
        let dir = std::env::temp_dir().join(format!("close_smart_apply_one_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.rs");
        std::fs::write(&f, "fn a() { return None; }\nfn b() { return None; }\n").unwrap();
        let out = SmartApplyTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "old_text": "fn a() { return None; }",
                "new_text": "fn a() { return Some(7); }"
            }))
            .expect("a unique edit must apply");
        assert!(out.contains("\"ok\":true"), "{out}");
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "fn a() { return Some(7); }\nfn b() { return None; }\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_needle_is_reported_as_a_failed_call() {
        let dir = std::env::temp_dir().join(format!("close_smart_apply_miss_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.rs");
        let original = "fn a() {}\n";
        std::fs::write(&f, original).unwrap();
        let err = SmartApplyTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "old_text": "fn missing() {}",
                "new_text": "fn a() { return; }"
            }))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("old_text not found"),
            "expected a failure for a missing needle: {err}"
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), original, "nothing may be written");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-66: smart_read joined the raw argument onto the workspace and had no
    /// path-policy refusal, so .env content was returned to the model.
    #[test]
    fn p2_66_smart_read_refuses_credential_files() {
        let dir = std::env::temp_dir().join(format!("close_p2c_sr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(".env");
        std::fs::write(&f, "API_KEY=super-secret-value\n").unwrap();
        let err = SmartReadTool
            .run(serde_json::json!({"path": f.to_string_lossy()}))
            .expect_err("a credential file must be refused")
            .to_string();
        assert!(err.contains("credential") || err.contains("refusing"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-66: a symlinked directory pointing at an ancestor made smart_grep
    /// report the same match over and over.
    #[cfg(unix)]
    #[test]
    fn p2_66_smart_grep_does_not_follow_symlinked_directories() {
        let dir = std::env::temp_dir().join(format!("close_p2c_sg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "needle here\n").unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
        let out = SmartGrepTool
            .run(serde_json::json!({
                "pattern": "needle",
                "path": dir.to_string_lossy(),
                "max_results": 10
            }))
            .expect("grep runs");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let n = v["matches"].as_array().map(|a| a.len()).unwrap_or(0);
        assert_eq!(n, 1, "symlinked directory was followed: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-67: verify_cmd exiting non-zero still answered ok:true and carried no
    /// exit code, so the model believed verification passed.
    #[test]
    fn p2_67_failed_verify_command_is_not_reported_as_ok() {
        let dir = std::env::temp_dir().join(format!("close_p2c_verify_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let out = SmartApplyTool
            .run(serde_json::json!({
                "path": f.to_string_lossy(),
                "old_text": "one",
                "new_text": "two",
                "verify_cmd": "exit 3"
            }))
            .expect("tool returns a result");
        let v: serde_json::Value = serde_json::from_str(&out).expect("json result");
        assert_eq!(v["ok"], false, "{out}");
        assert_eq!(v["verify_ok"], false, "{out}");
        assert_eq!(v["verify_exit_code"], 3, "{out}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "two\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}