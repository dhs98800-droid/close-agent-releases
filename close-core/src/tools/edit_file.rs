//! `edit_file` — P20 task 1: precise in-place string replacement.
//!
//! Requires the file to have been read this task (read-before-edit discipline).
//!
//! P25 task 2 robustness:
//! - CRLF/LF normalization: detects the file's line ending, normalizes both the
//!   file content and old/new_text to LF for matching, and restores the original
//!   line ending on write.
//! - UTF-8 BOM: stripped before matching, restored on write.
//! - Compare-and-swap: refuses to edit if the file changed since the model last
//!   read/wrote it (StaleContentError).
//! - Ambiguity guard: if old_text matches multiple times without `replace_all`,
//!   returns a guiding error instead of silently editing the first occurrence.

use std::path::PathBuf;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct EditFileTool;

impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_file".into(),
            description: "Edit a file by exact string replacement. You MUST read the file first \
                (read_file) to understand its content. The old_text must be UNIQUE in the file, or \
                include surrounding context lines to make it unique; alternatively set \
                replace_all=true to replace every occurrence."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path", "old_text", "new_text"],
                serde_json::json!({
                    "path": { "type": "string", "description": "File path" },
                    "old_text": { "type": "string", "description": "Exact text to find (unique, or include context)" },
                    "new_text": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences (default false)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let old_text = args.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
        let new_text = args.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
        let replace_all = args.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);

        if path.is_empty() {
            return Err(anyhow::anyhow!("edit_file: missing 'path'"));
        }
        if crate::manual::is_manual_path(path) {
            return Err(anyhow::anyhow!("edit_file: /manual is the built-in read-only manual; it cannot be written."));
        }
        if old_text.is_empty() {
            return Err(anyhow::anyhow!("edit_file: 'old_text' must be non-empty"));
        }

        let p = crate::sandbox::tool_path(std::path::Path::new(path));
        // v1.0.117 (M4): in-process write gate (the OS sandbox only covers
        // children; this tool runs inside the agent).
        crate::sandbox::guard_write(&p)?;
        let canonical = p.canonicalize()
            .map_err(|_| anyhow::anyhow!("edit_file: path not found: {path}"))?;

        // v3.0.6 tool audit (T-P0-6): a credential file is refused BEFORE it is
        // read, so the diff preview below can never echo a key. `read_file`
        // already refuses to print `.env` / `id_rsa` / `*.pem`; without this
        // check the WRITE side was the way around that promise — one edit call
        // on `.env` returned a diff containing the old lines verbatim.
        if let Some(refusal) = super::credential_refusal(&canonical) {
            return Err(anyhow::anyhow!(refusal));
        }

        // P20 task 1: read-before-edit discipline.
        if !super::file_session::was_read(&canonical) {
            return Err(anyhow::anyhow!(
                "edit_file: read this file first (read_file) to understand the context before editing."
            ));
        }

        // P25 task 2: compare-and-swap — the file must be byte-identical to what
        // the model last saw (read_file / write_file / edit_file this task).
        let current = std::fs::read(&canonical)
            .map_err(|e| anyhow::anyhow!("edit_file: read failed: {e}"))?;
        match super::file_session::known_content(&canonical) {
            Some(baseline) if baseline != current => {
                return Err(anyhow::anyhow!(
                    "StaleContentError: the file was modified externally since the last read. Re-read it with read_file to confirm the current content before editing."
                ));
            }
            Some(_) => {}
            None => {
                // was_read passed but no baseline recorded (defensive): adopt
                // the current bytes as the baseline.
                super::file_session::record_write(&canonical, &current);
            }
        }

        // P25 task 2: BOM + CRLF normalization for matching.
        let has_bom = current.starts_with(&[0xEF, 0xBB, 0xBF]);
        let body: &[u8] = if has_bom { &current[3..] } else { &current[..] };
        // v1.0.70 (audit B-13): REFUSE non-UTF-8 instead of silently rewriting
        // it. `from_utf8_lossy` replaces every undecodable byte with U+FFFD and
        // the file is then written back as UTF-8 — an irreversible corruption of
        // GBK/Big5/Latin-1 text or a binary file that was passed by mistake.
        let content = match std::str::from_utf8(body) {
            Ok(s) => s.to_string(),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "[Edit Refused] {} is not valid UTF-8 (first bad byte at offset {}). \
                     edit_file would have to rewrite the whole file in UTF-8 and would destroy \
                     the original encoding. Nothing was written. Use a text editor for legacy-encoded \
                     files, or convert the file to UTF-8 first.",
                    canonical.display(),
                    e.valid_up_to()
                ));
            }
        };
        let has_crlf = content.contains("\r\n");
        // T-P2-44: `has_crlf` decided the ending for the WHOLE file on write, so
        // a file that used CRLF in one place and LF elsewhere came back uniformly
        // CRLF — every untouched line changed bytes and the diff showed the whole
        // file. A mixed file is refused instead: normalising it is a decision for
        // the user, not a side effect of replacing one string.
        let crlf_lines = content.matches("\r\n").count();
        let lf_lines = content.matches('\n').count().saturating_sub(crlf_lines);
        if crlf_lines > 0 && lf_lines > 0 {
            return Err(anyhow::anyhow!(
                "[Edit Refused] {} mixes CRLF and LF line endings ({crlf_lines} CRLF, {lf_lines} LF). Rewriting it would normalise the entire file and change lines you did not touch. Nothing was written. Every file tool refuses this: a rewrite would have to pick one \
                 ending for the whole file. Normalise the endings first, then edit.",
                canonical.display()
            ));
        }
        let norm = content.replace("\r\n", "\n");
        let old_norm = old_text.replace("\r\n", "\n");
        let new_norm = new_text.replace("\r\n", "\n");

        let occurrences = norm.matches(&old_norm).count();
        if occurrences == 0 {
            return Err(anyhow::anyhow!(
                "[Edit Failed] the specified old_text was not found in the file. Re-read it with read_file to confirm the current content, or use write_file to overwrite."
            ));
        }

        // P25 task 2: ambiguity guard.
        if occurrences > 1 && !replace_all {
            return Err(anyhow::anyhow!(
                "[Edit Ambiguous] old_text matched {occurrences} places. Add more surrounding context to make it unique, or set replace_all=true."
            ));
        }

        let edited_norm = if replace_all {
            norm.replace(&old_norm, &new_norm)
        } else {
            norm.replacen(&old_norm, &new_norm, 1)
        };

        // v1.0.117 (M5): refuse a change that does not parse. Checking BEFORE
        // the write means there is no moment where the tree is broken;
        // `smart_apply` demonstrates the apply→rollback variant.
        if let Err(issue) = crate::verify::check_text(&canonical, &edited_norm) {
            return Err(anyhow::anyhow!(
                "[Edit Syntax Invalid] {issue}. The file was NOT modified."
            ));
        }

        // Restore the file's original line ending.
        let mut out: Vec<u8> = if has_crlf {
            edited_norm.replace('\n', "\r\n").into_bytes()
        } else {
            edited_norm.into_bytes()
        };
        // Restore the UTF-8 BOM.
        if has_bom {
            let mut with_bom = vec![0xEF, 0xBB, 0xBF];
            with_bom.append(&mut out);
            out = with_bom;
        }

        // v1.0.72 (audit P0-5): atomic replace. See `util::write_atomic`; the
        // symlink guard matters because `canonical` is the *resolved* path
        // here, so a link is already followed — but a path could still be a
        // dangling link target at this point on some platforms.
        let write_res = if crate::util::is_symlink(&canonical) {
            std::fs::write(&canonical, &out)
        } else {
            crate::util::write_atomic(&canonical, &out)
        };
        write_res.map_err(|e| anyhow::anyhow!("edit_file: write failed: {e}"))?;

        // P25 task 2: the agent's own edit updates the CAS baseline.
        super::file_session::record_write(&canonical, &out);

        let replaced = if replace_all { occurrences } else { 1 };
        // P25 task 3: three-channel output — success + count + a compact diff
        // preview (<=6 lines) so the model can confirm the change without a
        // re-read.
        let preview = diff_preview(&old_norm, &new_norm, 6);
        Ok(format!(
            "edited: {}\nreplaced: {} occurrence(s)\n--- diff ---\n{preview}",
            canonical.display(),
            replaced
        ))
    }
}

/// P25 task 3: minimal unified-ish diff preview (removed lines prefixed `-`,
/// added lines prefixed `+`). Common prefix/suffix lines are dropped; output is
/// capped at `cap` lines total.
fn diff_preview(old: &str, new: &str, cap: usize) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    if old_lines.is_empty() && new_lines.is_empty() {
        return "(no change)".to_string();
    }
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let removed: Vec<&str> = old_lines[prefix..old_lines.len().saturating_sub(suffix)].to_vec();
    let added: Vec<&str> = new_lines[prefix..new_lines.len().saturating_sub(suffix)].to_vec();

    let mut out: Vec<String> = Vec::new();
    let max = cap / 2;
    for l in removed.iter().take(max) {
        out.push(format!("- {l}"));
    }
    for l in added.iter().take(max) {
        out.push(format!("+ {l}"));
    }
    if removed.len() > max || added.len() > max {
        out.push(format!("... ({}/{} removed, {}/{} added)",
            removed.len(), removed.len().min(max), added.len(), added.len().min(max)));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_file(tag: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("close_edit_{}_{}", std::process::id(), tag));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.txt");
        std::fs::write(&f, bytes).unwrap();
        (f, dir)
    }

    fn mark(path: &PathBuf, bytes: &[u8]) {
        super::super::file_session::mark_read(path, bytes);
    }

    fn edit(path: &PathBuf, old: &str, new: &str, replace_all: bool) -> anyhow::Result<String> {
        EditFileTool.run(serde_json::json!({
            "path": path.to_string_lossy(),
            "old_text": old,
            "new_text": new,
            "replace_all": replace_all,
        }))
    }

    /// T-P0-6: read_file refuses to print `.env`; the WRITE side used to be the
    /// way around that promise, because the reply echoed the removed lines.
    #[test]
    fn a_credential_file_is_refused_and_no_key_is_echoed() {
        let dir = std::env::temp_dir().join(format!("close_edit_env_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(".env");
        let secret = "OPENAI_API_KEY=sk-live-SENTINEL\n";
        std::fs::write(&f, secret).unwrap();
        let canon = f.canonicalize().unwrap();
        mark(&canon, secret.as_bytes());
        let err = edit(&canon, "sk-live-SENTINEL", "redacted", false)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("Edit Refused"), "{err}");
        assert!(err.contains("credential file"), "{err}");
        assert!(!err.contains("sk-live-SENTINEL"), "the refusal must not echo the key: {err}");
        assert_eq!(std::fs::read_to_string(&canon).unwrap(), secret, "the file must be untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P2-44: a file that mixes CRLF and LF came back uniformly CRLF — every
    /// untouched line changed bytes. It is refused now.
    #[test]
    fn a_mixed_line_ending_file_is_refused() {
        let (f, dir) = temp_file("mixed", b"one\r\ntwo\nthree\n");
        let canon = f.canonicalize().unwrap();
        mark(&canon, b"one\r\ntwo\nthree\n");
        let err = edit(&canon, "two", "TWO", false)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("mixes CRLF and LF"), "{err}");
        assert_eq!(
            std::fs::read(&canon).unwrap(),
            b"one\r\ntwo\nthree\n",
            "nothing may be written"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn requires_read_before_edit() {
        let (f, dir) = temp_file("noread", b"hello\n");
        let canon = f.canonicalize().unwrap();
        let r = edit(&canon, "hello", "bye", false);
        let err = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("read this file first"), "unexpected: {err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn single_match_replaces() {
        let (f, dir) = temp_file("single", b"a\nb\na\n");
        let canon = f.canonicalize().unwrap();
        mark(&canon, b"a\nb\na\n");
        let r = edit(&canon, "b", "X", false).unwrap();
        assert!(r.contains("replaced: 1"), "unexpected: {r}");
        assert_eq!(std::fs::read_to_string(&canon).unwrap(), "a\nX\na\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn crlf_normalization_preserves_line_endings() {
        // File uses CRLF; the model passes LF text. Must match and keep CRLF.
        let (f, dir) = temp_file("crlf", b"line1\r\nline2\r\n");
        let canon = f.canonicalize().unwrap();
        mark(&canon, b"line1\r\nline2\r\n");
        let r = edit(&canon, "line2", "changed", false).unwrap();
        assert!(r.contains("replaced: 1"));
        assert_eq!(std::fs::read(&canon).unwrap(), b"line1\r\nchanged\r\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bom_is_preserved_after_edit() {
        let bom = [0xEF, 0xBB, 0xBF];
        let (f, dir) = temp_file("bom", &[bom[0], bom[1], bom[2], b'h', b'i']);
        let canon = f.canonicalize().unwrap();
        mark(&canon, &[bom[0], bom[1], bom[2], b'h', b'i']);
        edit(&canon, "hi", "yo", false).unwrap();
        let out = std::fs::read(&canon).unwrap();
        assert_eq!(out, vec![0xEF, 0xBB, 0xBF, b'y', b'o']);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stale_content_error_on_external_change() {
        let (f, dir) = temp_file("cas", b"original\n");
        let canon = f.canonicalize().unwrap();
        mark(&canon, b"original\n");
        // External actor modifies the file after the read.
        std::fs::write(&canon, "tampered\n").unwrap();
        let r = edit(&canon, "original", "edited", false);
        let err = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("StaleContentError"), "unexpected: {err}");
        assert_eq!(std::fs::read_to_string(&canon).unwrap(), "tampered\n", "must not write");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ambiguous_match_guides_then_replace_all_works() {
        let (f, dir) = temp_file("amb", b"x\ny\nx\n");
        let canon = f.canonicalize().unwrap();
        mark(&canon, b"x\ny\nx\n");
        // Multiple matches without replace_all → guiding error, no write.
        let r = edit(&canon, "x", "z", false);
        let err = r.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("Edit Ambiguous"), "unexpected: {err}");
        assert!(err.contains("replace_all=true"), "must mention replace_all: {err}");
        // With replace_all → both replaced.
        let r2 = edit(&canon, "x", "z", true).unwrap();
        assert!(r2.contains("replaced: 2"), "unexpected: {r2}");
        assert_eq!(std::fs::read_to_string(&canon).unwrap(), "z\ny\nz\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn own_edit_updates_cas_baseline() {
        // read → edit → edit (chained, no re-read) must NOT false-trigger CAS.
        let (f, dir) = temp_file("chain", b"a\nb\n");
        let canon = f.canonicalize().unwrap();
        mark(&canon, b"a\nb\n");
        edit(&canon, "a", "A", false).unwrap();
        let r = edit(&canon, "b", "B", false);
        assert!(r.is_ok(), "chained edit must not trip CAS: {r:?}");
        assert_eq!(std::fs::read_to_string(&canon).unwrap(), "A\nB\n");
        std::fs::remove_dir_all(&dir).ok();
    }
}